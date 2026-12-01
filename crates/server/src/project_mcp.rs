//! MCP servers the hub keeps for projects and groups — a port of `project-mcp.ts`. The
//! definition is the hub's, with the values of its variables and headers encrypted
//! (`secrets.rs`: the server id and the name are the context); servers are attached to projects
//! and groups with a note on what each is for there, like SSH connections. For each turn the
//! hub hands the attached servers to the agent (`Turn::mcp_servers`) and tells it what they are
//! (`turn_mcp`) — nothing is written to the agents' own configs.

use std::path::Path;

use axum::extract::{Path as UrlPath, State};
use axum::http::StatusCode;
use axum::routing::get as route_get;
use axum::{Json, Router};
use hubness_core::{McpTransport, ProjectMcpBinding, ProjectMcpServer};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::AppState;
use crate::db;
use crate::error::{ApiResult, HttpError};
use crate::http::JsonBody;
use crate::mcp::McpServer;
use crate::secrets;
use crate::ssh::Owner;

/// AAD namespace: a value moved to another server or variable won't decrypt.
const NS: &str = "mcp-server";

#[derive(Debug, Clone)]
struct Row {
    id: String,
    name: String,
    transport: String,
    command: String,
    args: String,
    url: String,
    env: String,
    headers: String,
    description: String,
    catalog: String,
    created_at: String,
    updated_at: String,
}

const COLS: &str = "id, name, transport, command, args, url, env, headers, description, catalog, created_at, updated_at";

fn read(r: &rusqlite::Row) -> rusqlite::Result<Row> {
    Ok(Row {
        id: r.get(0)?,
        name: r.get(1)?,
        transport: r.get(2)?,
        command: r.get(3)?,
        args: r.get(4)?,
        url: r.get(5)?,
        env: r.get(6)?,
        headers: r.get(7)?,
        description: r.get(8)?,
        catalog: r.get(9)?,
        created_at: r.get(10)?,
        updated_at: r.get(11)?,
    })
}

fn map_of(text: &str) -> Map<String, Value> {
    serde_json::from_str::<Value>(text).ok().and_then(|v| v.as_object().cloned()).unwrap_or_default()
}

fn args_of(text: &str) -> Vec<String> {
    serde_json::from_str(text).unwrap_or_default()
}

fn transport_of(t: &str) -> McpTransport {
    match t {
        "http" => McpTransport::Http,
        "sse" => McpTransport::Sse,
        _ => McpTransport::Stdio,
    }
}

fn row(db: &Connection, id: &str) -> rusqlite::Result<Option<Row>> {
    db.query_row(&format!("SELECT {COLS} FROM mcp_servers WHERE id = ?"), [id], read).optional()
}

fn to_server(db: &Connection, r: Row) -> rusqlite::Result<ProjectMcpServer> {
    let mut st = db.prepare("SELECT project_id, group_id FROM mcp_bindings WHERE server_id = ?")?;
    let bound: Vec<(Option<String>, Option<String>)> =
        st.query_map([&r.id], |x| Ok((x.get(0)?, x.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
    let mut env: Vec<String> = map_of(&r.env).keys().cloned().collect();
    env.sort();
    let mut headers: Vec<String> = map_of(&r.headers).keys().cloned().collect();
    headers.sort();
    Ok(ProjectMcpServer {
        transport: transport_of(&r.transport),
        args: args_of(&r.args),
        project_ids: bound.iter().filter_map(|b| b.0.clone()).collect(),
        group_ids: bound.iter().filter_map(|b| b.1.clone()).collect(),
        env,
        headers,
        id: r.id,
        name: r.name,
        command: r.command,
        url: r.url,
        description: r.description,
        catalog: r.catalog,
        created_at: r.created_at,
        updated_at: r.updated_at,
    })
}

pub fn list(db: &Connection) -> ApiResult<Vec<ProjectMcpServer>> {
    let mut st = db.prepare(&format!("SELECT {COLS} FROM mcp_servers ORDER BY name COLLATE NOCASE"))?;
    let rows: Vec<Row> = st.query_map([], read)?.collect::<rusqlite::Result<_>>()?;
    Ok(rows.into_iter().map(|r| to_server(db, r)).collect::<rusqlite::Result<_>>()?)
}

pub fn get(db: &Connection, id: &str) -> ApiResult<ProjectMcpServer> {
    let r = row(db, id)?.ok_or_else(|| HttpError::not_found("MCP server not found"))?;
    Ok(to_server(db, r)?)
}

/// By id, else by name (case-insensitive).
pub fn find(db: &Connection, r: &str) -> ApiResult<Option<ProjectMcpServer>> {
    let found = match row(db, r)? {
        Some(x) => Some(x),
        None => db.query_row(&format!("SELECT {COLS} FROM mcp_servers WHERE name = ? COLLATE NOCASE"), [r], read).optional()?,
    };
    Ok(found.map(|x| to_server(db, x)).transpose()?)
}

// ---------- validation ----------

fn line(v: &str) -> bool {
    !v.contains(['\r', '\n', '\0'])
}

fn check_name(v: Option<&str>) -> ApiResult<String> {
    let n = v.unwrap_or_default().trim().to_string();
    let ok = !n.is_empty() && n.chars().count() <= 64 && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if !ok {
        return Err(HttpError::bad_request("Name: 1–64 letters, digits, - or _"));
    }
    if n.eq_ignore_ascii_case("hub") {
        return Err(HttpError::bad_request(format!("Name: {n} is the hub's own server")));
    }
    Ok(n)
}

fn check_transport(v: Option<&str>) -> ApiResult<&'static str> {
    match v {
        None | Some("stdio") => Ok("stdio"),
        Some("http") => Ok("http"),
        Some("sse") => Ok("sse"),
        Some(_) => Err(HttpError::bad_request("transport: stdio, http or sse")),
    }
}

fn check_definition(transport: &str, command: &str, url: &str) -> ApiResult<()> {
    if transport == "stdio" && command.is_empty() {
        return Err(HttpError::bad_request("Command is required for a stdio server"));
    }
    let lower = url.to_ascii_lowercase();
    let scheme = lower.strip_prefix("https://").or_else(|| lower.strip_prefix("http://"));
    if transport != "stdio" && !scheme.is_some_and(|rest| !rest.is_empty() && !rest.chars().any(char::is_whitespace)) {
        return Err(HttpError::bad_request("URL: an http:// or https:// address"));
    }
    Ok(())
}

fn text(v: Option<&str>, field: &str, max: usize) -> ApiResult<String> {
    let s = v.unwrap_or_default().trim().to_string();
    if s.encode_utf16().count() > max {
        return Err(HttpError::bad_request(format!("{field}: at most {max} characters")));
    }
    // a NUL can't be passed to a process (argv, the system prompt): refused here
    if s.contains('\0') {
        return Err(HttpError::bad_request(format!("{field}: a NUL character is not allowed")));
    }
    Ok(s)
}

fn check_args(v: Option<&Value>) -> ApiResult<Vec<String>> {
    let Some(v) = v else { return Ok(vec![]) };
    let bad = || HttpError::bad_request("args: a list of strings");
    let list = v.as_array().ok_or_else(bad)?;
    if list.len() > 100 {
        return Err(bad());
    }
    list.iter()
        .map(|a| a.as_str().filter(|s| s.encode_utf16().count() <= 4096 && !s.contains('\0')).map(str::to_string).ok_or_else(bad))
        .collect()
}

fn var_name_ok(n: &str) -> bool {
    let mut chars = n.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && n.len() <= 128
        && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn header_name_ok(n: &str) -> bool {
    !n.is_empty() && n.len() <= 128 && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// Values merged into the stored (encrypted) map: a string sets, null removes, absent keeps.
fn merge_values(
    data_dir: &Path,
    id: &str,
    kind: &str,
    mut stored: Map<String, Value>,
    given: Option<&Value>,
) -> ApiResult<Map<String, Value>> {
    let Some(given) = given else { return Ok(stored) };
    let what = if kind == "env" { "env" } else { "headers" };
    let given = given.as_object().ok_or_else(|| HttpError::bad_request(format!("{what}: an object of names and values")))?;
    let keys = if given.is_empty() { vec![] } else { secrets::keys(data_dir)? };
    for (name, value) in given {
        let ok = if kind == "env" { var_name_ok(name) } else { header_name_ok(name) };
        if !ok {
            return Err(HttpError::bad_request(format!("{} name {name} is not valid", if kind == "env" { "Variable" } else { "Header" })));
        }
        if value.is_null() {
            stored.remove(name);
            continue;
        }
        let v = value
            .as_str()
            .filter(|v| v.encode_utf16().count() <= 8192 && line(v))
            .ok_or_else(|| HttpError::bad_request(format!("{name}: one line of at most 8192 characters")))?;
        stored.insert(name.clone(), json!(secrets::encrypt(&keys, NS, &format!("{id}/{kind}/{name}"), v)?));
    }
    Ok(stored)
}

/// A field that is a value or absent: `null` is refused, not read as "leave it" (as the TS
/// server's schema does).
fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

/// The same for a field whose shape is checked later (`args`, `env`, `headers`).
fn present_value<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Value>, D::Error> {
    match Value::deserialize(d)? {
        Value::Null => Err(serde::de::Error::custom("Invalid input: expected a value, received null")),
        v => Ok(Some(v)),
    }
}

/// `POST /mcp-servers` and `PATCH /mcp-servers/:id`.
#[derive(Deserialize, Default)]
pub struct Input {
    #[serde(default, deserialize_with = "present")]
    pub name: Option<String>,
    #[serde(default, deserialize_with = "present")]
    pub transport: Option<String>,
    #[serde(default, deserialize_with = "present")]
    pub command: Option<String>,
    #[serde(default, deserialize_with = "present_value")]
    pub args: Option<Value>,
    #[serde(default, deserialize_with = "present")]
    pub url: Option<String>,
    #[serde(default, deserialize_with = "present_value")]
    pub env: Option<Value>,
    #[serde(default, deserialize_with = "present_value")]
    pub headers: Option<Value>,
    #[serde(default, deserialize_with = "present")]
    pub description: Option<String>,
    #[serde(default, deserialize_with = "present")]
    pub catalog: Option<String>,
}

// ---------- changes ----------

pub fn create(db: &Connection, data_dir: &Path, b: Input) -> ApiResult<ProjectMcpServer> {
    let name = check_name(b.name.as_deref())?;
    let transport = check_transport(b.transport.as_deref())?;
    let command = text(b.command.as_deref(), "command", 1000)?;
    let url = text(b.url.as_deref(), "url", 2000)?;
    check_definition(transport, &command, &url)?;
    if find(db, &name)?.is_some() {
        return Err(HttpError::new(409, format!("An MCP server named {name} exists")));
    }
    let id = db::new_id();
    let env = merge_values(data_dir, &id, "env", Map::new(), b.env.as_ref())?;
    let headers = merge_values(data_dir, &id, "header", Map::new(), b.headers.as_ref())?;
    let args = if transport == "stdio" { check_args(b.args.as_ref())? } else { vec![] };
    let description = text(b.description.as_deref(), "description", 4000)?;
    let catalog = text(b.catalog.as_deref(), "catalog", 300)?;
    let t = db::now();
    db.execute(
        "INSERT INTO mcp_servers (id, name, transport, command, args, url, env, headers, description, catalog, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        params![
            id,
            name,
            transport,
            if transport == "stdio" { command.as_str() } else { "" },
            json!(args).to_string(),
            if transport == "stdio" { "" } else { url.as_str() },
            Value::Object(env).to_string(),
            Value::Object(headers).to_string(),
            description,
            catalog,
            t,
            t
        ],
    )?;
    get(db, &id)
}

pub fn update(db: &Connection, data_dir: &Path, id: &str, b: Input) -> ApiResult<ProjectMcpServer> {
    let r = row(db, id)?.ok_or_else(|| HttpError::not_found("MCP server not found"))?;
    let name = match b.name.as_deref() {
        None => r.name.clone(),
        Some(n) => check_name(Some(n))?,
    };
    if !name.eq_ignore_ascii_case(&r.name) && find(db, &name)?.is_some() {
        return Err(HttpError::new(409, format!("An MCP server named {name} exists")));
    }
    let transport = check_transport(Some(b.transport.as_deref().unwrap_or(&r.transport)))?;
    let command = match b.command.as_deref() {
        None => r.command.clone(),
        Some(c) => text(Some(c), "command", 1000)?,
    };
    let url = match b.url.as_deref() {
        None => r.url.clone(),
        Some(u) => text(Some(u), "url", 2000)?,
    };
    check_definition(transport, &command, &url)?;
    let env = merge_values(data_dir, id, "env", map_of(&r.env), b.env.as_ref())?;
    let headers = merge_values(data_dir, id, "header", map_of(&r.headers), b.headers.as_ref())?;
    let args = if transport != "stdio" {
        vec![]
    } else if b.args.is_none() {
        args_of(&r.args)
    } else {
        check_args(b.args.as_ref())?
    };
    let description = match b.description.as_deref() {
        None => r.description.clone(),
        Some(d) => text(Some(d), "description", 4000)?,
    };
    let catalog = match b.catalog.as_deref() {
        None => r.catalog.clone(),
        Some(c) => text(Some(c), "catalog", 300)?,
    };
    db.execute(
        "UPDATE mcp_servers SET name = ?, transport = ?, command = ?, args = ?, url = ?, env = ?, headers = ?, description = ?, catalog = ?, updated_at = ? WHERE id = ?",
        params![
            name,
            transport,
            if transport == "stdio" { command.as_str() } else { "" },
            json!(args).to_string(),
            if transport == "stdio" { "" } else { url.as_str() },
            Value::Object(env).to_string(),
            Value::Object(headers).to_string(),
            description,
            catalog,
            db::now(),
            id
        ],
    )?;
    get(db, id)
}

pub fn delete(db: &Connection, id: &str) -> ApiResult<()> {
    if row(db, id)?.is_none() {
        return Err(HttpError::not_found("MCP server not found"));
    }
    db.execute("DELETE FROM mcp_servers WHERE id = ?", [id])?;
    Ok(())
}

// ---------- bindings ----------

fn column<'a>(o: &Owner<'a>) -> (&'static str, &'a str) {
    match *o {
        Owner::Project(id) => ("project_id", id),
        Owner::Group(id) => ("group_id", id),
    }
}

pub fn bindings(db: &Connection, o: Owner) -> ApiResult<Vec<ProjectMcpBinding>> {
    let (col, id) = column(&o);
    let mut st = db.prepare(&format!("SELECT server_id, note FROM mcp_bindings WHERE {col} = ? ORDER BY position, rowid"))?;
    let rows: Vec<(String, String)> = st.query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
    let mut out = vec![];
    for (server_id, note) in rows {
        if let Some(r) = row(db, &server_id)? {
            out.push(ProjectMcpBinding { server: to_server(db, r)?, note });
        }
    }
    Ok(out)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BindingInput {
    pub server_id: String,
    #[serde(default, deserialize_with = "present")]
    pub note: Option<String>,
}

/// At most this many servers in one `PUT …/mcp-servers`.
const MAX_BINDINGS: usize = 100;

#[derive(Deserialize)]
pub struct BindingsBody {
    bindings: Vec<BindingInput>,
}

impl BindingsBody {
    fn checked(self) -> ApiResult<Vec<BindingInput>> {
        if self.bindings.len() > MAX_BINDINGS {
            return Err(HttpError::bad_request(format!("bindings: at most {MAX_BINDINGS}")));
        }
        Ok(self.bindings)
    }
}

/// Replace the owner's servers (in the order given; a repeated one is ignored).
pub fn set_bindings(db: &Connection, o: Owner, list: Vec<BindingInput>) -> ApiResult<Vec<ProjectMcpBinding>> {
    let (col, id) = column(&o);
    db::tx(db, || {
        db.execute(&format!("DELETE FROM mcp_bindings WHERE {col} = ?"), [id])?;
        let mut seen = std::collections::HashSet::new();
        for (i, b) in list.into_iter().enumerate() {
            if !seen.insert(b.server_id.clone()) {
                continue;
            }
            if row(db, &b.server_id)?.is_none() {
                return Err(HttpError::bad_request(format!("No MCP server {}", b.server_id)));
            }
            let note = text(b.note.as_deref(), "note", 2000)?;
            db.execute(
                &format!("INSERT INTO mcp_bindings (server_id, {col}, note, position) VALUES (?, ?, ?, ?)"),
                params![b.server_id, id, note, i as i64],
            )?;
        }
        Ok::<_, HttpError>(())
    })?;
    bindings(db, o)
}

/// Attach one server (its note replaced when it is attached already).
pub fn bind(db: &Connection, o: Owner, server_id: &str, note: &str) -> ApiResult<()> {
    let mut list: Vec<BindingInput> = bindings(db, o)?
        .into_iter()
        .filter(|b| b.server.id != server_id)
        .map(|b| BindingInput { server_id: b.server.id, note: Some(b.note) })
        .collect();
    list.push(BindingInput { server_id: server_id.into(), note: Some(note.into()) });
    set_bindings(db, o, list).map(|_| ())
}

pub fn unbind(db: &Connection, o: Owner, server_id: &str) -> ApiResult<()> {
    let list: Vec<BindingInput> = bindings(db, o)?
        .into_iter()
        .filter(|b| b.server.id != server_id)
        .map(|b| BindingInput { server_id: b.server.id, note: Some(b.note) })
        .collect();
    set_bindings(db, o, list).map(|_| ())
}

// ---------- a turn ----------

fn one_line(t: &str) -> String {
    t.split('\n').map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" ")
}

/// The agent's context about the servers (the same text as `mcpContext` in project-mcp.ts).
pub fn context(list: &[ProjectMcpBinding]) -> String {
    if list.is_empty() {
        return String::new();
    }
    let mut out = "## MCP servers\nThe hub gives this session these MCP servers (their tools are named mcp__<name>__…). Read what each one reaches before using it; be careful with production.".to_string();
    for b in list {
        out.push_str(&format!("\n- `{}`", b.server.name));
        if !b.server.description.is_empty() {
            out.push_str(&format!(" — {}", one_line(&b.server.description)));
        }
        if !b.note.is_empty() {
            out.push_str(&format!(" In this project: {}", one_line(&b.note)));
        }
    }
    out
}

/// The values of a server, opened. None: one of them can't be opened — the key that wrote it is
/// gone, or there is no usable key at all (`keys` is None); a server without values needs none.
fn decrypted(keys: Option<&[secrets::Key]>, id: &str, kind: &str, stored: &Map<String, Value>) -> Option<Vec<(String, String)>> {
    if stored.is_empty() {
        return Some(vec![]);
    }
    let keys = keys?;
    stored
        .iter()
        .map(|(name, blob)| {
            secrets::decrypt(keys, NS, &format!("{id}/{kind}/{name}"), blob.as_str().unwrap_or_default()).ok().map(|v| (name.clone(), v))
        })
        .collect()
}

/// The attached servers of a turn: the specs for the agent, the context, and the servers that
/// could not be handed over (a value the secret key no longer opens).
#[derive(Default)]
pub struct TurnMcp {
    pub servers: Vec<McpServer>,
    pub context: String,
    pub failed: Vec<String>,
}

pub fn turn_mcp(db: &Connection, data_dir: &Path, owners: &[Owner]) -> ApiResult<TurnMcp> {
    let mut bound: Vec<ProjectMcpBinding> = vec![];
    for o in owners {
        for b in bindings(db, *o)? {
            if !bound.iter().any(|x| x.server.id == b.server.id) {
                bound.push(b);
            }
        }
    }
    let mut out = TurnMcp::default();
    if bound.is_empty() {
        return Ok(out);
    }
    // an unusable secret key (unreadable file, a bad HUBNESS_SECRET_KEY) costs the turn the servers
    // that have values — named in `failed`, so the feed says it — not the turn, and not silently
    let keys = secrets::keys(data_dir).ok();
    let keys = keys.as_deref();
    let mut given = vec![];
    for b in bound {
        let Some(r) = row(db, &b.server.id)? else { continue };
        let (env, headers) = (decrypted(keys, &r.id, "env", &map_of(&r.env)), decrypted(keys, &r.id, "header", &map_of(&r.headers)));
        let (Some(env), Some(headers)) = (env, headers) else {
            out.failed.push(r.name.clone());
            continue;
        };
        out.servers.push(if r.transport == "stdio" {
            McpServer {
                name: r.name.clone(),
                transport: "stdio".into(),
                command: r.command.clone(),
                args: args_of(&r.args),
                env,
                ..Default::default()
            }
        } else {
            McpServer { name: r.name.clone(), transport: r.transport.clone(), url: r.url.clone(), headers, ..Default::default() }
        });
        given.push(b);
    }
    out.context = context(&given);
    Ok(out)
}

// ---------- routes ----------

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/mcp-servers", route_get(list_route).post(create_route))
        .route("/mcp-servers/{id}", axum::routing::patch(update_route).delete(delete_route))
        .route("/projects/{id}/mcp-servers", route_get(project_get).put(project_put))
        .route("/groups/{id}/mcp-servers", route_get(group_get).put(group_put))
}

async fn list_route(State(s): State<AppState>) -> ApiResult<Json<Vec<ProjectMcpServer>>> {
    s.with(|db, _| list(db))
}

async fn create_route(State(s): State<AppState>, JsonBody(b): JsonBody<Input>) -> ApiResult<(StatusCode, Json<ProjectMcpServer>)> {
    let c = s.with(|db, cfg| create(db, &cfg.data_dir, b))?;
    Ok((StatusCode::CREATED, c))
}

async fn update_route(
    State(s): State<AppState>,
    UrlPath(id): UrlPath<String>,
    JsonBody(b): JsonBody<Input>,
) -> ApiResult<Json<ProjectMcpServer>> {
    s.with(|db, cfg| update(db, &cfg.data_dir, &id, b))
}

async fn delete_route(State(s): State<AppState>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Value>> {
    s.with(|db, _| delete(db, &id).map(|_| json!({ "ok": true })))
}

async fn project_get(State(s): State<AppState>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Vec<ProjectMcpBinding>>> {
    s.with(|db, _| {
        crate::catalog::project_or_404(db, &id)?;
        bindings(db, Owner::Project(&id))
    })
}

async fn project_put(
    State(s): State<AppState>,
    UrlPath(id): UrlPath<String>,
    JsonBody(b): JsonBody<BindingsBody>,
) -> ApiResult<Json<Vec<ProjectMcpBinding>>> {
    s.with(|db, _| {
        crate::catalog::project_or_404(db, &id)?;
        set_bindings(db, Owner::Project(&id), b.checked()?)
    })
}

async fn group_get(State(s): State<AppState>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Vec<ProjectMcpBinding>>> {
    s.with(|db, _| {
        crate::catalog::group_or_404(db, &id)?;
        bindings(db, Owner::Group(&id))
    })
}

async fn group_put(
    State(s): State<AppState>,
    UrlPath(id): UrlPath<String>,
    JsonBody(b): JsonBody<BindingsBody>,
) -> ApiResult<Json<Vec<ProjectMcpBinding>>> {
    s.with(|db, _| {
        crate::catalog::group_or_404(db, &id)?;
        set_bindings(db, Owner::Group(&id), b.checked()?)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_urls() {
        assert!(check_name(Some("grafana-prod_1")).is_ok());
        assert!(check_name(Some("has space")).is_err());
        assert!(check_name(Some("HUB")).is_err());
        assert!(check_definition("http", "", "https://x.example/mcp").is_ok());
        assert!(check_definition("http", "", "ftp://x").is_err());
        assert!(check_definition("stdio", "", "").is_err());
        assert!(var_name_ok("GRAFANA_URL") && !var_name_ok("BAD NAME") && !var_name_ok("1X"));
        assert!(header_name_ok("Authorization") && !header_name_ok("A:B"));
    }

    #[test]
    fn a_nul_and_a_null_field_are_refused() {
        assert!(text(Some("what\0it is"), "description", 4000).is_err());
        assert_eq!(text(Some("  fine  "), "description", 4000).expect("text"), "fine");
        assert!(check_args(Some(&json!(["--a", "b\0c"]))).is_err());
        assert_eq!(check_args(Some(&json!(["--a", "b"]))).expect("args"), vec!["--a", "b"]);
        for field in ["name", "transport", "command", "args", "url", "env", "headers", "description", "catalog"] {
            assert!(serde_json::from_value::<Input>(json!({ field: null })).is_err(), "{field}: null");
        }
        let b: Input = serde_json::from_value(json!({ "description": "x", "env": { "A": null } })).expect("input");
        assert_eq!((b.name, b.description.as_deref(), b.args), (None, Some("x"), None), "an absent field is left as it is");
        assert!(serde_json::from_value::<BindingInput>(json!({ "serverId": "s", "note": null })).is_err());
        assert!(serde_json::from_value::<BindingInput>(json!({ "serverId": "s" })).expect("binding").note.is_none());
        let many = BindingsBody { bindings: (0..101).map(|_| BindingInput { server_id: "s".into(), note: None }).collect() };
        assert!(many.checked().is_err());
    }

    #[test]
    fn a_turn_gets_the_servers_of_its_owners_and_names_the_ones_it_cannot_open() {
        let db = Connection::open_in_memory().expect("db");
        crate::db::migrations::migrate(&db, crate::db::migrations::MIGRATIONS).expect("migrate");
        // the owners are only ids here: no project and group rows
        db.execute_batch("PRAGMA foreign_keys = OFF").expect("pragma");
        let dir = tempfile::tempdir().expect("tempdir");
        let input = |v: Value| serde_json::from_value::<Input>(v).expect("input");
        let grafana = create(
            &db,
            dir.path(),
            input(json!({ "name": "grafana", "command": "mcp-grafana", "env": { "TOKEN": "glsa" }, "description": "Grafana" })),
        )
        .expect("grafana");
        let docs = create(
            &db,
            dir.path(),
            input(json!({ "name": "docs", "transport": "http", "url": "https://docs.example/mcp", "headers": { "Authorization": "Bearer t" } })),
        )
        .expect("docs");
        let plain = create(&db, dir.path(), input(json!({ "name": "plain", "command": "mcp-plain" }))).expect("plain");
        let bind = |id: &str, note: &str| BindingInput { server_id: id.into(), note: Some(note.into()) };
        set_bindings(&db, Owner::Group("g"), vec![bind(&grafana.id, "the group note")]).expect("group");
        set_bindings(&db, Owner::Project("a"), vec![bind(&grafana.id, "the project note"), bind(&docs.id, "")]).expect("a");
        set_bindings(&db, Owner::Project("b"), vec![bind(&plain.id, "")]).expect("b");

        // a project session: only what is attached to the project itself
        let own = turn_mcp(&db, dir.path(), &[Owner::Project("b")]).expect("turn");
        assert_eq!(own.servers.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["plain"]);
        // a group session: the group first (its note wins), then its repositories, each server once
        let owners = [Owner::Group("g"), Owner::Project("a"), Owner::Project("b")];
        let turn = turn_mcp(&db, dir.path(), &owners).expect("turn");
        assert_eq!(turn.servers.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["grafana", "docs", "plain"]);
        assert_eq!(turn.servers[0].env, vec![("TOKEN".to_string(), "glsa".to_string())]);
        assert_eq!(turn.servers[1].headers, vec![("Authorization".to_string(), "Bearer t".to_string())]);
        assert!(turn.context.ends_with("- `grafana` — Grafana In this project: the group note\n- `docs`\n- `plain`"), "{}", turn.context);
        assert!(turn.failed.is_empty());

        // the secret key changed: the stored value names a key the hub no longer has
        let stored: String = db.query_row("SELECT env FROM mcp_servers WHERE id = ?", [&grafana.id], |r| r.get(0)).expect("env");
        let blob = map_of(&stored)["TOKEN"].as_str().expect("blob").to_string();
        let mut parts: Vec<&str> = blob.split(':').collect();
        parts[1] = "deadbeef";
        db.execute("UPDATE mcp_servers SET env = ? WHERE id = ?", params![json!({ "TOKEN": parts.join(":") }).to_string(), grafana.id])
            .expect("update");
        let after = turn_mcp(&db, dir.path(), &owners).expect("turn");
        assert_eq!(after.failed, ["grafana"]);
        assert_eq!(
            after.servers.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
            ["docs", "plain"],
            "the others are still handed over"
        );
        assert!(!after.context.contains("grafana"), "the agent is not told about a server it does not get");

        // no usable key at all: the servers with values are named, the one without needs no key
        if std::env::var("HUBNESS_SECRET_KEY").unwrap_or_default().is_empty() {
            let nowhere = dir.path().join("missing");
            let none = turn_mcp(&db, &nowhere, &owners).expect("turn");
            assert_eq!(none.failed, ["grafana", "docs"]);
            assert_eq!(none.servers.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["plain"]);
        }
    }

    #[test]
    fn the_context_says_what_each_server_is() {
        let server = ProjectMcpServer {
            id: "1".into(),
            name: "grafana".into(),
            transport: McpTransport::Stdio,
            command: "x".into(),
            args: vec![],
            url: String::new(),
            env: vec![],
            headers: vec![],
            description: "Production\nGrafana".into(),
            catalog: String::new(),
            project_ids: vec![],
            group_ids: vec![],
            created_at: String::new(),
            updated_at: String::new(),
        };
        let text = context(&[ProjectMcpBinding { server, note: "logs".into() }]);
        assert!(text.ends_with("\n- `grafana` — Production Grafana In this project: logs"), "{text}");
        assert_eq!(context(&[]), "");
    }
}
