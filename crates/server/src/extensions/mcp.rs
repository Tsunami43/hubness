//! MCP servers in the agents' own config files: reading each agent's store, the matrix
//! "server × agent", validation, and adding / connecting / disconnecting / deleting servers
//! in the user configs.

use std::path::{Path, PathBuf};

use hubness_core::{McpAgentInfo, McpAgentScope, McpEntry, McpResponse, McpScope, McpServerInfo, McpTransport};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use toml_edit::{DocumentMut, Item, Table, value};

use crate::agents::{self, AGENTS, Agent};
use crate::error::{ApiResult, HttpError};

use super::*;

// ---------- where an agent keeps its servers ----------

/// The format of an agent's MCP config.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum McpFormat {
    /// `.claude.json` (`mcpServers`), the project's `.mcp.json`, and the CLI's local scope
    /// under `projects[<path>]` of the user file.
    Claude,
    /// `opencode.json` (`mcp`), also in the project folder.
    Opencode,
    /// `config.toml` (`[mcp_servers]`); `headers` names the header table (Codex `http_headers`,
    /// Grok `headers`), `project_file` the config inside a project folder.
    Toml { headers: &'static str, project_file: &'static str },
}

/// An agent's MCP store: the format, the user config file and the transports it supports.
pub(crate) struct McpStore {
    pub(crate) format: McpFormat,
    pub(crate) user_file: PathBuf,
    pub(crate) transports: &'static [McpTransport],
}

// ---------- MCP definitions ----------

/// A server with its secrets (env / header values): never sent to clients as is.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct McpDef {
    pub(super) name: String,
    pub(super) transport: McpTransport,
    pub(super) command: Option<String>,
    pub(super) args: Vec<String>,
    pub(super) env: Vec<(String, String)>,
    pub(super) url: Option<String>,
    pub(super) headers: Vec<(String, String)>,
    pub(super) enabled: bool,
}

pub(super) fn str_of(v: &Value) -> Option<String> {
    v.as_str().map(String::from)
}

pub(super) fn str_list(v: &Value) -> Vec<String> {
    v.as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default()
}

pub(super) fn str_map(v: &Value) -> Vec<(String, String)> {
    v.as_object().map(|m| m.iter().filter_map(|(k, x)| x.as_str().map(|s| (k.clone(), s.to_string()))).collect()).unwrap_or_default()
}

pub(super) fn map_value(m: &[(String, String)]) -> Value {
    Value::Object(m.iter().map(|(k, v)| (k.clone(), json!(v))).collect())
}

/// Claude Code: `{type, command, args, env}` / `{type, url, headers}`.
pub(super) fn claude_def(name: &str, v: &Value) -> McpDef {
    let url = str_of(&v["url"]);
    let transport = match v["type"].as_str() {
        Some("sse") => McpTransport::Sse,
        Some("http") => McpTransport::Http,
        _ if url.is_some() && v.get("command").is_none_or(|c| c.is_null() || c == "") => McpTransport::Http,
        _ => McpTransport::Stdio,
    };
    McpDef {
        name: name.into(),
        transport,
        command: str_of(&v["command"]),
        args: str_list(&v["args"]),
        env: str_map(&v["env"]),
        url,
        headers: str_map(&v["headers"]),
        enabled: true,
    }
}

pub(super) fn claude_value(d: &McpDef) -> Value {
    if d.transport == McpTransport::Stdio {
        return json!({ "type": "stdio", "command": d.command, "args": d.args, "env": map_value(&d.env) });
    }
    let mut m = Map::new();
    m.insert("type".into(), json!(d.transport));
    m.insert("url".into(), json!(d.url));
    if !d.headers.is_empty() {
        m.insert("headers".into(), map_value(&d.headers));
    }
    Value::Object(m)
}

/// OpenCode: `{type: local, command: [...], environment}` / `{type: remote, url, headers}`.
pub(super) fn opencode_def(name: &str, v: &Value) -> McpDef {
    let enabled = v["enabled"] != false;
    if v["type"] == "remote" || (v["url"].is_string() && v["type"] != "local") {
        return McpDef {
            name: name.into(),
            transport: McpTransport::Http,
            command: None,
            args: vec![],
            env: vec![],
            url: str_of(&v["url"]),
            headers: str_map(&v["headers"]),
            enabled,
        };
    }
    let cmd = str_list(&v["command"]);
    McpDef {
        name: name.into(),
        transport: McpTransport::Stdio,
        command: cmd.first().cloned(),
        args: cmd.iter().skip(1).cloned().collect(),
        env: str_map(&v["environment"]),
        url: None,
        headers: vec![],
        enabled,
    }
}

pub(super) fn opencode_value(d: &McpDef) -> Value {
    let mut m = Map::new();
    if d.transport == McpTransport::Stdio {
        m.insert("type".into(), json!("local"));
        let mut cmd = vec![d.command.clone().unwrap_or_default()];
        cmd.extend(d.args.iter().cloned());
        m.insert("command".into(), json!(cmd));
        if !d.env.is_empty() {
            m.insert("environment".into(), map_value(&d.env));
        }
    } else {
        // OpenCode finds out itself whether a remote server speaks streamable HTTP or SSE
        m.insert("type".into(), json!("remote"));
        m.insert("url".into(), json!(d.url));
        if !d.headers.is_empty() {
            m.insert("headers".into(), map_value(&d.headers));
        }
    }
    m.insert("enabled".into(), json!(true));
    Value::Object(m)
}

pub(super) fn json_defs(servers: Option<&Value>, def: fn(&str, &Value) -> McpDef) -> Vec<McpDef> {
    let Some(m) = servers.and_then(Value::as_object) else { return vec![] };
    m.iter().filter(|(_, v)| v.is_object()).map(|(name, v)| def(name, v)).collect()
}

pub(super) fn toml_str(item: Option<&Item>) -> Option<String> {
    item.and_then(|i| i.as_str()).map(String::from)
}

pub(super) fn toml_list(item: Option<&Item>) -> Vec<String> {
    item.and_then(|i| i.as_array()).map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect()).unwrap_or_default()
}

pub(super) fn toml_map(item: Option<&Item>) -> Vec<(String, String)> {
    item.and_then(|i| i.as_table_like())
        .map(|t| t.iter().filter_map(|(k, v)| v.as_str().map(|s| (k.to_string(), s.to_string()))).collect())
        .unwrap_or_default()
}

/// Servers of a TOML config; `headers` is the header table's key.
pub(super) fn toml_defs(doc: &DocumentMut, headers: &str) -> Vec<McpDef> {
    let Some(servers) = doc.get("mcp_servers").and_then(Item::as_table_like) else { return vec![] };
    let disabled = toml_list(doc.get("disabled_mcp_servers"));
    servers
        .iter()
        .filter_map(|(name, item)| {
            let t = item.as_table_like()?;
            let url = toml_str(t.get("url"));
            let transport = if toml_str(t.get("type")).as_deref() == Some("sse") {
                McpTransport::Sse
            } else if url.is_some() && t.get("command").is_none() {
                McpTransport::Http
            } else {
                McpTransport::Stdio
            };
            Some(McpDef {
                name: name.to_string(),
                transport,
                command: toml_str(t.get("command")),
                args: toml_list(t.get("args")),
                env: toml_map(t.get("env")),
                url,
                headers: toml_map(t.get(headers)),
                enabled: t.get("enabled").and_then(Item::as_bool) != Some(false) && !disabled.iter().any(|d| d == name),
            })
        })
        .collect()
}

pub(super) fn toml_table(d: &McpDef, headers: &str) -> Table {
    let inline = |m: &[(String, String)]| {
        let mut t = toml_edit::InlineTable::new();
        for (k, v) in m {
            t.insert(k, v.as_str().into());
        }
        value(t)
    };
    let mut t = Table::new();
    if d.transport == McpTransport::Stdio {
        t["command"] = value(d.command.clone().unwrap_or_default());
        t["args"] = value(d.args.iter().map(String::as_str).collect::<toml_edit::Array>());
        if !d.env.is_empty() {
            t["env"] = inline(&d.env);
        }
    } else {
        if d.transport == McpTransport::Sse {
            t["type"] = value("sse");
        }
        t["url"] = value(d.url.clone().unwrap_or_default());
        if !d.headers.is_empty() {
            t[headers] = inline(&d.headers);
        }
    }
    t
}

pub(super) fn cant_edit(file: &Path) -> HttpError {
    HttpError::new(409, format!("{}: the hub can't change this server without touching the rest of the file — edit it by hand", p(file)))
}

// ---------- one agent's MCP store ----------

/// Servers in the user file; [] when it is missing; a 409 when it doesn't parse.
pub(super) fn read_user(format: McpFormat, file: &Path) -> ApiResult<Vec<McpDef>> {
    match format {
        McpFormat::Toml { headers, .. } => Ok(read_toml_file(file)?.map(|d| toml_defs(&d, headers)).unwrap_or_default()),
        McpFormat::Claude => Ok(read_json_file(file)?.map(|m| json_defs(m.get("mcpServers"), claude_def)).unwrap_or_default()),
        McpFormat::Opencode => Ok(read_json_file(file)?.map(|m| json_defs(m.get("mcp"), opencode_def)).unwrap_or_default()),
    }
}

/// Servers a project adds (shown, never written); unreadable files are skipped.
pub(super) fn read_project(store: &McpStore, dir: &Path) -> Vec<(String, Vec<McpDef>)> {
    let mut out = vec![];
    match store.format {
        McpFormat::Claude => {
            if let Ok(Some(cfg)) = read_json_file(&dir.join(".mcp.json")) {
                out.push((p(&dir.join(".mcp.json")), json_defs(cfg.get("mcpServers"), claude_def)));
            }
            // the CLI's local scope: projects[<path>].mcpServers in .claude.json
            if let Ok(Some(cfg)) = read_json_file(&store.user_file) {
                let servers = cfg.get("projects").and_then(|ps| ps.get(p(dir))).and_then(|x| x.get("mcpServers"));
                out.push((p(&store.user_file), json_defs(servers, claude_def)));
            }
        }
        McpFormat::Opencode => {
            for name in ["opencode.json", "opencode.jsonc"] {
                if let Ok(Some(cfg)) = read_json_file(&dir.join(name)) {
                    out.push((p(&dir.join(name)), json_defs(cfg.get("mcp"), opencode_def)));
                }
            }
        }
        McpFormat::Toml { headers, project_file } => {
            let file = dir.join(project_file);
            if file != store.user_file
                && file.exists()
                && let Ok(Some(doc)) = read_toml_file(&file)
            {
                out.push((p(&file), toml_defs(&doc, headers)));
            }
        }
    }
    out
}

/// Add or replace a server in the user file.
pub(super) fn put_def(format: McpFormat, file: &Path, def: &McpDef) -> ApiResult<()> {
    if let McpFormat::Toml { headers, .. } = format {
        let mut doc = read_toml_file(file)?.unwrap_or_default();
        if doc.get("mcp_servers").is_none() {
            let mut t = Table::new();
            t.set_implicit(true);
            doc.insert("mcp_servers", Item::Table(t));
        }
        let servers = doc.get_mut("mcp_servers").and_then(Item::as_table_mut).ok_or_else(|| cant_edit(file))?;
        servers.remove(&def.name);
        servers.insert(&def.name, Item::Table(toml_table(def, headers)));
        return write_config(file, &doc.to_string(), true);
    }
    let (key, init, v) = if format == McpFormat::Claude {
        ("mcpServers", Map::new(), claude_value(def))
    } else {
        let mut init = Map::new();
        init.insert("$schema".into(), json!("https://opencode.ai/config.json"));
        ("mcp", init, opencode_value(def))
    };
    let mut cfg = read_json_file(file)?.unwrap_or(init);
    if !cfg.get(key).is_some_and(Value::is_object) {
        cfg.insert(key.into(), json!({}));
    }
    cfg[key].as_object_mut().expect("an object").insert(def.name.clone(), v);
    write_json_file(file, &cfg)
}

/// Remove a server from the user file; false when it wasn't there.
pub(super) fn remove_def(format: McpFormat, file: &Path, name: &str) -> ApiResult<bool> {
    if matches!(format, McpFormat::Toml { .. }) {
        let Some(mut doc) = read_toml_file(file)? else { return Ok(false) };
        let Some(servers) = doc.get_mut("mcp_servers").and_then(Item::as_table_like_mut) else { return Ok(false) };
        if servers.remove(name).is_none() {
            return Ok(false);
        }
        write_config(file, &doc.to_string(), true)?;
        return Ok(true);
    }
    let key = if format == McpFormat::Claude { "mcpServers" } else { "mcp" };
    let Some(mut cfg) = read_json_file(file)? else { return Ok(false) };
    let Some(servers) = cfg.get_mut(key).and_then(Value::as_object_mut) else { return Ok(false) };
    if servers.shift_remove(name).is_none() {
        return Ok(false);
    }
    write_json_file(file, &cfg)?;
    Ok(true)
}

// ---------- the matrix ----------

pub(super) struct Found {
    kind: &'static str,
    scope: McpScope,
    source: String,
    def: McpDef,
}

pub(super) fn scan(project: Option<&Path>) -> (Vec<Found>, Vec<McpAgentInfo>) {
    let mut found = vec![];
    let mut agents = vec![];
    for a in AGENTS {
        let kind = a.kind();
        let store = a.mcp_store();
        let user = &store.user_file;
        let mut error = None;
        match read_user(store.format, user) {
            Ok(defs) => found.extend(defs.into_iter().map(|def| Found { kind, scope: McpScope::User, source: p(user), def })),
            Err(e) => error = Some(e.message),
        }
        agents.push(McpAgentInfo {
            kind: kind.to_string(),
            label: a.label().to_string(),
            supported: true,
            config_path: Some(p(user)),
            transports: store.transports.to_vec(),
            error,
        });
        if let Some(dir) = project {
            for (source, defs) in read_project(&store, dir) {
                found.extend(defs.into_iter().map(|def| Found { kind, scope: McpScope::Project, source: source.clone(), def }));
            }
        }
    }
    (found, agents)
}

pub(super) fn builtin_row() -> McpServerInfo {
    McpServerInfo {
        name: BUILTIN_MCP.into(),
        transport: McpTransport::Stdio,
        command: None,
        args: vec![],
        env: vec!["HUB_URL".into(), "HUB_SESSION_ID".into()],
        url: None,
        headers: vec![],
        built_in: true,
        agents: AGENTS.iter().map(|a| (a.kind().to_string(), Some(McpAgentScope::Builtin))).collect(),
        entries: vec![],
    }
}

pub(super) fn matrix(found: &[Found], agents: Vec<McpAgentInfo>) -> McpResponse {
    let mut names: Vec<&str> = found.iter().map(|f| f.def.name.as_str()).filter(|n| *n != BUILTIN_MCP).collect();
    names.sort();
    names.dedup();
    let mut servers = vec![builtin_row()];
    for name in names {
        let all: Vec<&Found> = found.iter().filter(|f| f.def.name == name).collect();
        // the definition shown: the first user-scope one (agents in registry order)
        let main = &all.iter().find(|f| f.scope == McpScope::User).unwrap_or(&all[0]).def;
        let mut entries: Vec<McpEntry> = vec![];
        for kind in AGENTS.iter().map(|a| a.kind()) {
            for scope in [McpScope::User, McpScope::Project] {
                for f in all.iter().filter(|f| f.kind == kind && f.scope == scope) {
                    entries.push(McpEntry { agent: kind.to_string(), scope, source: f.source.clone(), enabled: f.def.enabled });
                }
            }
        }
        let per_agent = AGENTS
            .iter()
            .map(|a| {
                let k = a.kind();
                (k.to_string(), entries.iter().find(|e| e.agent == k).map(|e| McpAgentScope::from(e.scope)))
            })
            .collect();
        servers.push(McpServerInfo {
            name: name.to_string(),
            transport: main.transport,
            command: main.command.clone(),
            args: main.args.clone(),
            env: main.env.iter().map(|(k, _)| k.clone()).collect(),
            url: main.url.clone(),
            headers: main.headers.iter().map(|(k, _)| k.clone()).collect(),
            built_in: false,
            agents: per_agent,
            entries,
        });
    }
    McpResponse { servers, agents }
}

pub(super) fn mcp_matrix(project: Option<&Path>) -> McpResponse {
    let (found, agents) = scan(project);
    matrix(&found, agents)
}

// ---------- validation ----------

pub(super) fn len(s: &str) -> usize {
    s.encode_utf16().count()
}

pub(super) fn name_ok(s: &str) -> bool {
    (1..=64).contains(&s.len()) && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

pub(super) fn check_name(name: &str) -> ApiResult<()> {
    if !name_ok(name) {
        return Err(HttpError::bad_request("name: letters, digits, - and _ only (at most 64)"));
    }
    if name == BUILTIN_MCP {
        return Err(HttpError::bad_request(format!("“{BUILTIN_MCP}” is the hub's built-in server")));
    }
    Ok(())
}

pub(super) fn env_name_ok(k: &str) -> bool {
    let mut cs = k.chars();
    k.len() <= 128 && cs.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_') && cs.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

pub(super) fn header_name_ok(k: &str) -> bool {
    (1..=128).contains(&k.len()) && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

pub(super) fn check_map(m: &[(String, String)], ok: fn(&str) -> bool, what: &str) -> ApiResult<()> {
    if m.len() > 100 {
        return Err(HttpError::bad_request(format!("{what}: at most 100")));
    }
    for (k, v) in m {
        if !ok(k) {
            return Err(HttpError::bad_request(format!("{what}: bad name “{k}”")));
        }
        if len(v) > 4000 || v.contains(['\r', '\n', '\0']) {
            return Err(HttpError::bad_request(format!("{what}: bad value of {k}")));
        }
    }
    Ok(())
}

#[derive(Deserialize)]
pub(super) struct McpBody {
    name: String,
    transport: McpTransport,
    command: Option<String>,
    args: Option<Vec<String>>,
    env: Option<Map<String, Value>>,
    url: Option<String>,
    headers: Option<Map<String, Value>>,
    agents: Vec<String>,
}

pub(super) fn string_map(m: Option<Map<String, Value>>, what: &str) -> ApiResult<Vec<(String, String)>> {
    m.unwrap_or_default()
        .into_iter()
        .map(|(k, v)| match v {
            Value::String(s) => Ok((k, s)),
            _ => Err(HttpError::bad_request(format!("{what}.{k}: Invalid input: expected string"))),
        })
        .collect()
}

/// A definition from the request, checked; values are kept as given.
pub(super) fn def_of(b: McpBody) -> ApiResult<(McpDef, Vec<String>)> {
    if len(&b.name) > 64 {
        return Err(HttpError::bad_request("name: Too big: expected string to have <=64 characters"));
    }
    if b.agents.len() > 20 || b.agents.iter().any(|a| len(a) > 64) {
        return Err(HttpError::bad_request("agents: at most 20"));
    }
    check_name(&b.name)?;
    let env = string_map(b.env, "env")?;
    let headers = string_map(b.headers, "headers")?;
    // `Unknown` is only for reading a newer hub's answers: never a transport to write
    if b.transport == McpTransport::Unknown {
        return Err(HttpError::bad_request("transport: stdio, http or sse"));
    }
    let def = match b.transport {
        McpTransport::Stdio => {
            let command = b.command.as_deref().unwrap_or_default().trim().to_string();
            if command.is_empty() || len(&command) > 1000 || command.contains(['\r', '\n', '\0']) {
                return Err(HttpError::bad_request("command is required for a stdio server"));
            }
            let args = b.args.unwrap_or_default();
            if args.len() > 100 || args.iter().any(|a| len(a) > 2000 || a.contains('\0')) {
                return Err(HttpError::bad_request("args: at most 100, 2000 characters each"));
            }
            check_map(&env, env_name_ok, "env")?;
            McpDef {
                name: b.name,
                transport: McpTransport::Stdio,
                command: Some(command),
                args,
                env,
                url: None,
                headers: vec![],
                enabled: true,
            }
        }
        transport => {
            let url = b.url.as_deref().unwrap_or_default().trim().to_string();
            let rest = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://"));
            if !rest.is_some_and(|r| !r.is_empty() && !r.chars().any(char::is_whitespace)) || len(&url) > 2000 {
                return Err(HttpError::bad_request("url: an http(s) URL is required"));
            }
            check_map(&headers, header_name_ok, "headers")?;
            McpDef { name: b.name, transport, command: None, args: vec![], env: vec![], url: Some(url), headers, enabled: true }
        }
    };
    Ok((def, b.agents))
}

/// The agent `kind` (404 unknown), checked to support `transport`.
pub(super) fn supporting(kind: &str, transport: McpTransport) -> ApiResult<&'static dyn Agent> {
    let a = agents::get(kind)?;
    if !a.mcp_store().transports.contains(&transport) {
        return Err(HttpError::bad_request(format!("{} does not support {} MCP servers", a.label(), transport.as_str().to_uppercase())));
    }
    Ok(a)
}

// ---------- changes (user configs only) ----------

/// Add a server to (or replace it in) each selected agent. All configs are checked before any
/// is written.
pub(super) fn mcp_add(b: McpBody, project: Option<&Path>) -> ApiResult<McpResponse> {
    let (def, kinds) = def_of(b)?;
    if kinds.is_empty() {
        return Err(HttpError::bad_request("agents: pick at least one agent"));
    }
    let mut agents: Vec<&dyn Agent> = vec![];
    for k in &kinds {
        let a = supporting(k, def.transport)?;
        if !agents.iter().any(|t| t.kind() == a.kind()) {
            agents.push(a);
        }
    }
    let targets: Vec<McpStore> = agents.iter().map(|a| a.mcp_store()).collect();
    for t in &targets {
        read_user(t.format, &t.user_file)?;
    }
    for t in &targets {
        put_def(t.format, &t.user_file, &def)?;
    }
    Ok(mcp_matrix(project))
}

/// Connect an existing server to one more agent: its definition is copied from another agent.
pub(super) fn mcp_connect(name: &str, kind: &str, project: Option<&Path>) -> ApiResult<McpResponse> {
    check_name(name)?;
    let (found, agents) = scan(project);
    let target = agents::get(kind)?;
    if found.iter().any(|f| f.kind == target.kind() && f.scope == McpScope::User && f.def.name == name) {
        return Ok(matrix(&found, agents));
    }
    let from = found
        .iter()
        .find(|f| f.def.name == name && f.scope == McpScope::User)
        .or_else(|| found.iter().find(|f| f.def.name == name))
        .ok_or_else(|| HttpError::not_found("MCP server not found"))?;
    supporting(kind, from.def.transport)?;
    let store = target.mcp_store();
    read_user(store.format, &store.user_file)?;
    put_def(store.format, &store.user_file, &McpDef { enabled: true, ..from.def.clone() })?;
    Ok(mcp_matrix(project))
}

/// Remove a server from one agent's user config.
pub(super) fn mcp_disconnect(name: &str, kind: &str, project: Option<&Path>) -> ApiResult<McpResponse> {
    check_name(name)?;
    let agent = agents::get(kind)?;
    let store = agent.mcp_store();
    if !remove_def(store.format, &store.user_file, name)? {
        if let Some(dir) = project {
            let (found, _) = scan(Some(dir));
            if let Some(f) = found.iter().find(|f| f.kind == agent.kind() && f.def.name == name) {
                return Err(HttpError::new(409, format!("It comes from the project config {} — edit that file", f.source)));
            }
        }
        return Err(HttpError::not_found("This agent does not have the server"));
    }
    Ok(mcp_matrix(project))
}

/// Remove a server from every agent's user config (unreadable configs are left alone).
pub(super) fn mcp_delete(name: &str, project: Option<&Path>) -> ApiResult<McpResponse> {
    check_name(name)?;
    let mut removed = false;
    for a in AGENTS {
        let store = a.mcp_store();
        if let Ok(true) = remove_def(store.format, &store.user_file, name) {
            removed = true;
        }
    }
    if !removed {
        return Err(HttpError::not_found("MCP server not found"));
    }
    Ok(mcp_matrix(project))
}
