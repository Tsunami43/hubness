//! The hub's own tools for agents (`hub_*` in the hub MCP) — a port of `hub-tools.ts` and
//! `hub-tools-spec.ts`: read what the hub has (projects, groups, SSH connections, git logins,
//! secrets' names, run commands) and change it on the person's word. `hubness mcp` only
//! forwards: the list (`GET /sessions/:id/hub/tools`) and the calls (`POST /sessions/:id/hub`)
//! are the server's.
//!
//! Every change asks in the session's feed (an approval card with `hub`), whatever the agent's
//! permission mode. The card shows what is written in full (`details`: the text, or its diff) —
//! nothing is approved unseen. "For this session" on the card allows the same kind of change to
//! the same thing (that project, that connection…) without asking until the hub restarts; a
//! card with values to fill in, and a change that gives agents more than they have (`once`),
//! always ask. A change waits for its answer outside the HTTP call: the call returns
//! `{ pending }` and the MCP server polls `GET /sessions/:id/hub/:requestId`; it expires with
//! the turn it was asked in. No tool returns a secret's value or a private key, and what a tool
//! reads about other projects leaves out what may hold one (a server's arguments, the query of
//! an address).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::{LazyLock, Mutex};

use hubness_core::{
    GitLoginSource, HubActionDetail, HubActionField, HubActionInfo, HubToolResult, Project, ProjectGroup, SessionStatus, SshConnection,
};
use rusqlite::Connection;
use serde_json::{Map, Value, json};

use crate::db::{groups, projects, sessions as repo};
use crate::error::{ApiResult, HttpError};
use crate::{AppState, catalog, runtime};

type Args = Map<String, Value>;

/// The rest of the hub: agents and settings, skills, rules, projects and groups.
mod admin;
/// The texts of the cards: summaries, diffs, masked addresses.
mod text;

use text::{cut_note, details_or_none, mask_url, one_line, text_line, utf16_len};

// ---------- the list ----------

fn str_prop(description: &str) -> Value {
    json!({ "type": "string", "description": description })
}

/// `project` and `group` of the tools that work on one.
fn target() -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("project".into(), str_prop("Project: its name or id. Default: the project of this session."));
    m.insert("group".into(), str_prop("Group: its name or id (instead of a project)."));
    m
}

fn props(pairs: Vec<(&str, Value)>, with_target: bool) -> Value {
    let mut m = Map::new();
    for (k, v) in pairs {
        m.insert(k.into(), v);
    }
    if with_target {
        m.extend(target());
    }
    Value::Object(m)
}

/// Every tool, as `tools/list` gives them: these, then the rest of the hub (`admin`).
pub fn tools() -> Value {
    let mut list = match base_tools() {
        Value::Array(l) => l,
        _ => vec![],
    };
    list.extend(admin::tools());
    Value::Array(list)
}

/// The tools of this module (the same text as `hub-tools-spec.ts`).
fn base_tools() -> Value {
    let connection = || str_prop("The connection: its name or id.");
    json!([
        {
            "name": "hub_context",
            "description": "What the hub has for a project or group (default: this session's): its SSH connections with what each server is (prod / dev), git logins per host, secrets' names, run commands, and the SSH connections not attached yet. Read it before working on servers, deploying or looking at logs.",
            "inputSchema": { "type": "object", "properties": Value::Object(target()) }
        },
        {
            "name": "hub_projects",
            "description": "The hub's projects (name, id, folder, remote) and groups with their projects.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "hub_ssh_connections",
            "description": "Every SSH connection the hub holds (System → SSH): name, user@host:port, what the server is, tested or not. The keys stay in the hub.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "hub_ssh_bind",
            "description": "Attach an SSH connection to a project or group, with a note on what it is for there (agents read it: \"production — read logs only\"). Asks the person first. Agent sessions there reach it as `ssh <name>` once it is tested.",
            "inputSchema": {
                "type": "object",
                "properties": props(vec![("connection", connection()), ("note", str_prop("What it is for in this project."))], true),
                "required": ["connection"]
            }
        },
        {
            "name": "hub_ssh_unbind",
            "description": "Detach an SSH connection from a project or group. Asks the person first.",
            "inputSchema": { "type": "object", "properties": props(vec![("connection", connection())], true), "required": ["connection"] }
        },
        {
            "name": "hub_ssh_create",
            "description": "Add an SSH connection to the hub: the hub generates its key and gives back the public key and the command that puts it into the server's authorized_keys (the person runs it on the server). Then hub_ssh_test, then hub_ssh_bind. Asks the person first.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "name": str_prop("Short alias, used as `ssh <name>` (letters, digits, . _ -)."),
                    "host": str_prop("Host name or IP address."),
                    "port": { "type": "number", "description": "SSH port (22 when left out)." },
                    "username": str_prop("User on the server."),
                    "description": str_prop("What the server is: \"production API, Ubuntu, docker compose in /srv/api\".")
                },
                "required": ["name", "host", "username"]
            }
        },
        {
            "name": "hub_ssh_test",
            "description": "Connect to an SSH connection once and trust the server's host key (agents get only tested connections). Asks the person first.",
            "inputSchema": { "type": "object", "properties": { "connection": connection() }, "required": ["connection"] }
        },
        {
            "name": "hub_project_update",
            "description": "Change a project's name, description (what it is) or instructions (how agents should work in it). Asks the person first.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project": str_prop("Project: its name or id. Default: the project of this session."),
                    "name": str_prop("New name."),
                    "description": str_prop("New description."),
                    "instructions": str_prop("New instructions (replace the old ones).")
                }
            }
        },
        {
            "name": "hub_group_update",
            "description": "Change a group's name, description or instructions. Asks the person first.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "group": str_prop("The group: its name or id."),
                    "name": str_prop("New name."),
                    "description": str_prop("New description."),
                    "instructions": str_prop("New instructions.")
                },
                "required": ["group"]
            }
        },
        {
            "name": "hub_run_add",
            "description": "Add a named run command to a project (Run panel): e.g. \"dev\" → \"pnpm dev\" with port 5173 for the preview. Asks the person first.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project": str_prop("Project: its name or id. Default: the project of this session."),
                    "name": str_prop("Name of the command."),
                    "command": str_prop("Shell command."),
                    "port": { "type": "number", "description": "The app port for the preview (detected from the output when left out)." }
                },
                "required": ["name", "command"]
            }
        },
        {
            "name": "hub_mcp_catalog",
            "description": "Search the MCP catalog (the hub's popular list, or the MCP Registry with a query): servers like Grafana, GitHub, Postgres, with how each runs and the values it needs (token, URL). Then hub_mcp_add with its id.",
            "inputSchema": { "type": "object", "properties": { "query": str_prop("What to look for: \"grafana\", \"postgres\". Empty — the popular list.") } }
        },
        {
            "name": "hub_mcp_servers",
            "description": "The MCP servers the hub keeps for projects and groups: what each reaches and where it is attached. (Servers every agent has everywhere are in Harness → MCP.)",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "hub_mcp_add",
            "description": "Add an MCP server to the hub and attach it to a project or group (default: this session's) — from the catalog (catalog: its id) or by hand (command / url). Values it needs (tokens, URLs) are asked from the person on the approval card; pass in env / headers only values the person gave you in this chat. Its tools reach agent sessions there from their next message.",
            "inputSchema": {
                "type": "object",
                "properties": props(vec![
                    ("catalog", str_prop("Catalog id from hub_mcp_catalog (e.g. io.github.grafana/mcp-grafana).")),
                    ("option", json!({ "type": "number", "description": "Which of the catalog entry's ways to run it (index from hub_mcp_catalog; default the first)." })),
                    ("name", str_prop("Short name its tools appear under (letters, digits, - _). Default: the catalog's.")),
                    ("transport", json!({ "type": "string", "enum": ["stdio", "http", "sse"], "description": "By hand: stdio (a command) or http / sse (a URL)." })),
                    ("command", str_prop("By hand, stdio: the command.")),
                    ("args", json!({ "type": "array", "items": { "type": "string" }, "description": "By hand, stdio: its arguments." })),
                    ("url", str_prop("By hand, http / sse: the address.")),
                    ("env", json!({ "type": "object", "additionalProperties": { "type": "string" }, "description": "Variables the person gave in the chat (others are asked on the card)." })),
                    ("headers", json!({ "type": "object", "additionalProperties": { "type": "string" }, "description": "Headers the person gave in the chat." })),
                    ("ask", json!({ "type": "array", "items": { "type": "string" }, "description": "By hand: names of the values to ask the person for on the card — variables of a command, headers (X-API-Key, Authorization) of an http / sse server." })),
                    ("description", str_prop("What it is and what it reaches: \"Grafana of production: metrics, Loki logs of the API\". Agents read it.")),
                    ("note", str_prop("What it is for in this project.")),
                ], true)
            }
        },
        {
            "name": "hub_mcp_bind",
            "description": "Attach an MCP server the hub keeps to a project or group, with a note on what it is for there. Asks the person first.",
            "inputSchema": {
                "type": "object",
                "properties": props(vec![("server", str_prop("The server: its name or id.")), ("note", str_prop("What it is for here."))], true),
                "required": ["server"]
            }
        },
        {
            "name": "hub_mcp_unbind",
            "description": "Detach an MCP server from a project or group. Asks the person first.",
            "inputSchema": { "type": "object", "properties": props(vec![("server", str_prop("The server: its name or id."))], true), "required": ["server"] }
        },
        {
            "name": "hub_mcp_set",
            "description": "Change an MCP server's values (a new token) or description: values are asked from the person on the card unless the person gave them in this chat. Asks the person first.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "server": str_prop("The server: its name or id."),
                    "ask": { "type": "array", "items": { "type": "string" }, "description": "Names of the values to ask the person for: variables of a command, headers of an http / sse server." },
                    "env": { "type": "object", "additionalProperties": { "type": "string" }, "description": "Variables the person gave in the chat." },
                    "headers": { "type": "object", "additionalProperties": { "type": "string" }, "description": "Headers the person gave in the chat (http / sse servers)." },
                    "description": str_prop("New description.")
                },
                "required": ["server"]
            }
        },
        {
            "name": "hub_mcp_remove",
            "description": "Remove an MCP server from the hub (from every project it is attached to). Asks the person first.",
            "inputSchema": { "type": "object", "properties": { "server": str_prop("The server: its name or id.") }, "required": ["server"] }
        }
    ])
}

/// `mcp__<server>__<tool>` names for the agents' allow lists.
pub fn tool_names(server: &str) -> Vec<String> {
    tools().as_array().into_iter().flatten().filter_map(|t| t["name"].as_str()).map(|n| format!("mcp__{server}__{n}")).collect()
}

// ---------- finding things by name or id ----------

fn s(v: Option<&Value>) -> String {
    v.and_then(Value::as_str).map(|x| x.trim().to_string()).unwrap_or_default()
}

trait Named {
    fn id(&self) -> &str;
    fn name(&self) -> &str;
}

impl Named for Project {
    fn id(&self) -> &str {
        &self.id
    }
    fn name(&self) -> &str {
        &self.name
    }
}

impl Named for ProjectGroup {
    fn id(&self) -> &str {
        &self.id
    }
    fn name(&self) -> &str {
        &self.name
    }
}

impl Named for SshConnection {
    fn id(&self) -> &str {
        &self.id
    }
    fn name(&self) -> &str {
        &self.name
    }
}

fn pick<T: Named + Clone>(list: &[T], r: &str, what: &str) -> ApiResult<T> {
    if let Some(x) = list.iter().find(|x| x.id() == r).or_else(|| list.iter().find(|x| x.name() == r)) {
        return Ok(x.clone());
    }
    let lower = r.to_lowercase();
    let loose: Vec<&T> = list.iter().filter(|x| x.name().to_lowercase() == lower).collect();
    if loose.len() == 1 {
        return Ok(loose[0].clone());
    }
    let names = list.iter().map(|x| x.name()).collect::<Vec<_>>().join(", ");
    let names = if names.is_empty() { "none".to_string() } else { names };
    Err(HttpError::not_found(if loose.is_empty() {
        format!("No {what} {r}. There are: {names}")
    } else {
        format!("Several {what}s are called {r}: use the id")
    }))
}

#[derive(Clone)]
enum Owner {
    Project(Project),
    Group(ProjectGroup),
}

impl Owner {
    fn ssh(&self) -> crate::ssh::Owner<'_> {
        match self {
            Owner::Project(p) => crate::ssh::Owner::Project(&p.id),
            Owner::Group(g) => crate::ssh::Owner::Group(&g.id),
        }
    }

    fn git(&self) -> crate::git_auth::Owner<'_> {
        match self {
            Owner::Project(p) => crate::git_auth::Owner::Project(&p.id),
            Owner::Group(g) => crate::git_auth::Owner::Group(&g.id),
        }
    }

    fn name(&self) -> String {
        match self {
            Owner::Project(p) => format!("project {}", p.name),
            Owner::Group(g) => format!("group {}", g.name),
        }
    }

    /// The owner in a "for this session" key.
    fn key(&self) -> String {
        match self {
            Owner::Project(p) => format!("project:{}", p.id),
            Owner::Group(g) => format!("group:{}", g.id),
        }
    }
}

/// The project or group a tool works on: the one named, else the session's.
fn owner(db: &Connection, session_id: &str, a: &Args) -> ApiResult<Owner> {
    let (project, group) = (s(a.get("project")), s(a.get("group")));
    if !project.is_empty() {
        return Ok(Owner::Project(pick(&catalog::list_projects(db)?, &project, "project")?));
    }
    if !group.is_empty() {
        return Ok(Owner::Group(pick(&groups::list(db)?, &group, "group")?));
    }
    let sess = repo::get(db, session_id)?;
    if let Some(p) = sess.as_ref().and_then(|x| x.project_id.as_deref()).map(|id| projects::get(db, id)).transpose()?.flatten() {
        return Ok(Owner::Project(p));
    }
    if let Some(g) = sess.as_ref().and_then(|x| x.group_id.as_deref()).map(|id| groups::get(db, id)).transpose()?.flatten() {
        return Ok(Owner::Group(g));
    }
    Err(HttpError::bad_request("This chat belongs to no project: say which project (or group)"))
}

fn project_of(db: &Connection, session_id: &str, a: &Args) -> ApiResult<Project> {
    let mut only = Map::new();
    if let Some(p) = a.get("project") {
        only.insert("project".into(), p.clone());
    }
    match owner(db, session_id, &only)? {
        Owner::Project(p) => Ok(p),
        Owner::Group(_) => Err(HttpError::bad_request("Say which project")),
    }
}

fn connection(db: &Connection, r: Option<&Value>) -> ApiResult<SshConnection> {
    pick(&crate::ssh::list(db)?, &s(r), "SSH connection")
}

// ---------- reading ----------

fn describe_ssh(c: &SshConnection) -> String {
    let desc = if c.description.is_empty() { String::new() } else { format!(" — {}", one_line(&c.description)) };
    let tested = if c.host_keys.trim().is_empty() { " (not tested yet: agents get it after hub_ssh_test)" } else { "" };
    format!("`{}` — {}@{}:{}{desc}{tested}", c.name, c.username, c.host, c.port)
}

async fn context(state: &AppState, session_id: &str, a: &Args) -> ApiResult<String> {
    let o = {
        let db = state.db()?;
        match owner(&db, session_id, a) {
            Ok(o) => o,
            Err(e) => {
                if !s(a.get("project")).is_empty() || !s(a.get("group")).is_empty() {
                    return Err(e);
                }
                return Ok(format!(
                    "This chat belongs to no project. The hub has {} projects and {} groups (hub_projects lists them); name one to see its servers and logins.",
                    catalog::list_projects(&db)?.len(),
                    groups::list(&db)?.len()
                ));
            }
        }
    };
    let hosts = match &o {
        Owner::Project(p) => crate::git::remote_hosts(std::path::Path::new(&p.path)).await,
        Owner::Group(_) => vec![],
    };
    let db = state.db()?;
    let mut out: Vec<String> = vec![];
    match &o {
        Owner::Project(p) => {
            out.push(format!("# Project {}", p.name));
            out.push(format!(
                "id {} · folder {}{}",
                p.id,
                p.path,
                p.repo_url.as_ref().map(|r| format!(" · remote {}", mask_url(r))).unwrap_or_default()
            ));
            let in_groups: Vec<String> = groups::list(&db)?.into_iter().filter(|g| g.project_ids.contains(&p.id)).map(|g| g.name).collect();
            if !in_groups.is_empty() {
                out.push(format!("groups: {}", in_groups.join(", ")));
            }
            if !p.description.is_empty() {
                out.push(format!("description: {}", one_line(&p.description)));
            }
        }
        Owner::Group(g) => {
            let names: Vec<String> = catalog::group_projects(&db, g)?.into_iter().map(|p| p.name).collect();
            out.push(format!("# Group {}", g.name));
            out.push(format!("id {} · projects: {}", g.id, if names.is_empty() { "none".into() } else { names.join(", ") }));
            if !g.description.is_empty() {
                out.push(format!("description: {}", one_line(&g.description)));
            }
        }
    }
    let bound = crate::ssh::bindings(&db, o.ssh())?;
    out.push(String::new());
    out.push("## SSH connections".into());
    if bound.is_empty() {
        out.push("- none attached".into());
    }
    for b in &bound {
        let note = if b.note.is_empty() { String::new() } else { format!(" — here: {}", one_line(&b.note)) };
        out.push(format!("- {}{note}", describe_ssh(&b.connection)));
    }
    let free: Vec<String> =
        crate::ssh::list(&db)?.into_iter().filter(|c| !bound.iter().any(|b| b.connection.id == c.id)).map(|c| c.name).collect();
    if !free.is_empty() {
        out.push(format!("Not attached here (hub_ssh_bind): {}", free.join(", ")));
    }

    let mcp = crate::project_mcp::bindings(&db, o.ssh())?;
    out.push(String::new());
    out.push("## MCP servers".into());
    if mcp.is_empty() {
        out.push("- none attached".into());
    }
    for b in &mcp {
        let desc = if b.server.description.is_empty() { String::new() } else { format!(" — {}", one_line(&b.server.description)) };
        let note = if b.note.is_empty() { String::new() } else { format!(" — here: {}", one_line(&b.note)) };
        out.push(format!("- `{}`{desc}{note}", b.server.name));
    }
    let free_mcp: Vec<String> =
        crate::project_mcp::list(&db)?.into_iter().filter(|x| !mcp.iter().any(|b| b.server.id == x.id)).map(|x| x.name).collect();
    if !free_mcp.is_empty() {
        out.push(format!("Not attached here (hub_mcp_bind): {}", free_mcp.join(", ")));
    }

    let logins = crate::git_auth::list(&db)?;
    let of = crate::git_auth::logins_of(&db, o.git(), &hosts)?;
    out.push(String::new());
    out.push("## Git logins (HTTPS)".into());
    if of.effective.is_empty() {
        out.push("- no remotes or logins".into());
    }
    for c in &of.effective {
        let l = c.login_id.as_ref().and_then(|id| logins.iter().find(|x| &x.id == id));
        let from = match c.source {
            GitLoginSource::Project => "its own",
            GitLoginSource::Group => "the group's",
            GitLoginSource::Default => "the host's default",
            GitLoginSource::None => "",
        };
        out.push(match l {
            Some(l) => {
                let label = [&l.name, &l.account, &l.username].into_iter().find(|x| !x.is_empty()).cloned().unwrap_or_default();
                let who = if l.account.is_empty() { &l.username } else { &l.account };
                format!("- {} — {label} ({who}), {from}{}", c.host, if c.agents { "; agents may push with it" } else { "" })
            }
            None => format!("- {} — no login", c.host),
        });
    }

    if let Owner::Project(p) = &o {
        let sec = crate::secrets::list(&db, &p.id)?;
        out.push(String::new());
        out.push("## Secrets".into());
        if sec.is_empty() {
            out.push("- none".into());
        } else {
            let shared = crate::environments::runtime_of(&db, p)?.share_secrets_with_agents;
            out.push(format!(
                "{} — {} (values are never shown)",
                sec.iter().map(|x| x.name.as_str()).collect::<Vec<_>>().join(", "),
                if shared { "in the environment of agent sessions here" } else { "not shared with agents" }
            ));
        }
        let runs = crate::runs::list_runs(&db, p)?;
        out.push(String::new());
        out.push("## Run commands".into());
        if runs.is_empty() {
            out.push("- none".into());
        }
        for r in runs {
            let r = r.config;
            out.push(format!(
                "- {}: `{}`{}{}",
                r.name,
                r.command,
                r.port.map(|p| format!(" (port {p})")).unwrap_or_default(),
                if r.primary { " — primary" } else { "" }
            ));
        }
    }
    Ok(out.join("\n"))
}

fn projects_text(db: &Connection) -> ApiResult<String> {
    let mut out = vec!["# Projects".to_string()];
    for p in catalog::list_projects(db)? {
        out.push(format!(
            "- {} — id {} — {}{}",
            p.name,
            p.id,
            p.path,
            p.repo_url.map(|r| format!(" — {}", mask_url(&r))).unwrap_or_default()
        ));
    }
    let gs = groups::list(db)?;
    if !gs.is_empty() {
        out.push(String::new());
        out.push("# Groups".into());
        for g in gs {
            let names: Vec<String> = catalog::group_projects(db, &g)?.into_iter().map(|p| p.name).collect();
            out.push(format!("- {} — id {} — {}", g.name, g.id, if names.is_empty() { "no projects".into() } else { names.join(", ") }));
        }
    }
    Ok(out.join("\n"))
}

fn ssh_text(db: &Connection) -> ApiResult<String> {
    let list = crate::ssh::list(db)?;
    if list.is_empty() {
        return Ok("The hub holds no SSH connections yet (hub_ssh_create adds one).".into());
    }
    let mut out = vec!["# SSH connections".to_string()];
    out.extend(list.iter().map(|c| format!("- {}", describe_ssh(c))));
    Ok(out.join("\n"))
}

// ---------- MCP servers ----------

fn mcp_server(db: &Connection, r: Option<&Value>) -> ApiResult<hubness_core::ProjectMcpServer> {
    let name = s(r);
    match crate::project_mcp::find(db, &name)? {
        Some(x) => Ok(x),
        None => {
            let names = crate::project_mcp::list(db)?.into_iter().map(|m| m.name).collect::<Vec<_>>().join(", ");
            Err(HttpError::not_found(format!("No MCP server {name}. There are: {}", if names.is_empty() { "none".into() } else { names })))
        }
    }
}

/// The string values of an object argument, in its order.
fn strings(v: Option<&Value>) -> Vec<(String, String)> {
    v.and_then(Value::as_object)
        .map(|m| m.iter().filter_map(|(k, x)| x.as_str().map(|x| (k.clone(), x.to_string()))).collect())
        .unwrap_or_default()
}

fn string_list(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array).map(|l| l.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default()
}

/// How a server runs, in full: for the card of a new one (the person allows that very command)
/// and the public catalog.
fn how_run(transport: &str, command: &str, args: &[String], url: &str) -> String {
    if transport == "stdio" {
        let parts: Vec<&str> = std::iter::once(command).chain(args.iter().map(String::as_str)).filter(|x| !x.is_empty()).collect();
        format!("stdio: {}", parts.join(" "))
    } else {
        format!("{transport}: {}", mask_url(url))
    }
}

/// How a server the hub keeps runs, without what may hold a secret: the command alone (no
/// arguments), the address without its query.
fn how_run_brief(x: &hubness_core::ProjectMcpServer) -> String {
    if x.transport.as_str() == "stdio" {
        format!("stdio: {}", x.command)
    } else {
        format!("{}: {}", x.transport.as_str(), mask_url(&x.url))
    }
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

/// The names and the values given for a server's variables or headers, as `project_mcp.rs`
/// takes them: checked before the person is asked.
fn check_mcp_values(kind: &str, names: &[String], given: &[(String, String)]) -> ApiResult<()> {
    for n in names.iter().chain(given.iter().map(|(k, _)| k)) {
        let ok = if kind == "env" { var_name_ok(n) } else { header_name_ok(n) };
        if !ok {
            return Err(HttpError::bad_request(format!("{} name {n} is not valid", if kind == "env" { "Variable" } else { "Header" })));
        }
    }
    for (n, v) in given {
        if utf16_len(v) > 8192 || v.contains(['\r', '\n', '\0']) {
            return Err(HttpError::bad_request(format!("{n}: one line of at most 8192 characters")));
        }
    }
    Ok(())
}

/// The names asked for, each once, in their order.
fn unique(names: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for n in names {
        if !out.contains(&n) {
            out.push(n);
        }
    }
    out
}

fn catalog_text(entries: &[hubness_core::McpCatalogEntry]) -> String {
    if entries.is_empty() {
        return "Nothing found in the catalog.".into();
    }
    let mut out = vec![];
    for e in entries {
        out.push(format!("- {} — id {} — {}", e.title, e.id, one_line(&e.description)));
        for (i, o) in e.options.iter().enumerate() {
            let vars: Vec<String> = o
                .env
                .iter()
                .chain(o.headers.iter())
                .map(|v| format!("{}{}{}", v.name, if v.required { "" } else { "?" }, if v.secret { " (secret)" } else { "" }))
                .collect();
            let how =
                how_run(o.transport.as_str(), o.command.as_deref().unwrap_or_default(), &o.args, o.url.as_deref().unwrap_or_default());
            let needs = if vars.is_empty() { String::new() } else { format!(" — needs {}", vars.join(", ")) };
            out.push(format!("  option {i}: {how}{needs}"));
        }
    }
    out.join("\n")
}

/// A catalog var as a card field (its value given in the chat: not a field).
fn field(v: &hubness_core::McpCatalogVar, kind: &str) -> HubActionField {
    HubActionField {
        name: v.name.clone(),
        description: v.description.clone(),
        secret: v.secret,
        required: v.required,
        value: v.value.clone().filter(|x| !x.is_empty() && !v.secret),
        kind: Some(kind.into()),
    }
}

/// Lines for values given in the chat: a secret masked.
fn given_lines(vals: &[(String, String)], secret: impl Fn(&str) -> bool) -> Vec<String> {
    vals.iter().map(|(k, v)| format!("{k}: {}", if secret(k) { "•••• (given in the chat)" } else { v })).collect()
}

type Pairs = Vec<(String, String)>;

/// The card's values for its fields, split into variables and headers; a required one left
/// empty fails the change.
fn filled(fields: &[HubActionField], values: &Values) -> ApiResult<(Pairs, Pairs)> {
    let (mut env, mut headers) = (vec![], vec![]);
    for f in fields {
        let v = values.get(&f.name).map(|x| x.trim().to_string()).unwrap_or_default();
        if v.is_empty() {
            if f.required {
                return Err(HttpError::bad_request(format!("{} is required", f.name)));
            }
            continue;
        }
        if f.kind.as_deref() == Some("header") { &mut headers } else { &mut env }.push((f.name.clone(), v));
    }
    Ok((env, headers))
}

/// `{ name: value }` of the pairs, later ones winning.
fn object(pairs: impl IntoIterator<Item = (String, String)>) -> Value {
    let mut m = Map::new();
    for (k, v) in pairs {
        m.insert(k, json!(v));
    }
    Value::Object(m)
}

fn fields_or_none(fields: Vec<HubActionField>) -> Option<Vec<HubActionField>> {
    if fields.is_empty() { None } else { Some(fields) }
}

// ---------- changes, on the person's word ----------

type Work = Pin<Box<dyn Future<Output = Result<String, String>> + Send>>;
/// The values typed on the card, by field name.
type Values = BTreeMap<String, String>;
/// The change itself, run once allowed (with the card's values).
type Run = Box<dyn FnOnce(AppState, Values) -> Work + Send>;
/// Called when a change is declined or expires: what was prepared for it is dropped.
type Dropper = Box<dyn FnOnce() + Send>;

/// What a change is asked with, besides its card.
#[derive(Default)]
struct AskOptions {
    /// What the change is made to (a project, a connection, a file): "for this session" allows
    /// the same kind of change to it alone.
    target: String,
    drop: Option<Dropper>,
}

fn to(target: impl Into<String>) -> AskOptions {
    AskOptions { target: target.into(), drop: None }
}

#[derive(PartialEq)]
enum State {
    /// For the person.
    Waiting,
    /// Allowed: the change is being made.
    Running,
    /// `result` holds the outcome.
    Done,
}

struct Pending {
    session_id: String,
    action: String,
    /// The "for this session" key (the kind of change and its target); `None` — never remembered.
    key: Option<String>,
    run: Option<Run>,
    drop: Option<Dropper>,
    state: State,
    result: Option<HubToolResult>,
    /// Asked during a turn: when that turn is gone before the answer, the change expires.
    in_turn: bool,
    /// The hub it was asked in: its feed gets the card's last word when the turn ends.
    app: AppState,
}

#[derive(Default)]
struct Hub {
    pending: HashMap<String, Pending>,
    /// Changes allowed "for this session" (`<action> <target>`), per session (until the hub restarts).
    remembered: HashMap<String, HashSet<String>>,
}

static HUB: LazyLock<Mutex<Hub>> = LazyLock::new(Mutex::default);

fn hub() -> std::sync::MutexGuard<'static, Hub> {
    HUB.lock().unwrap_or_else(|e| e.into_inner())
}

async fn perform(state: AppState, run: Run, values: Values) -> HubToolResult {
    match run(state, values).await {
        Ok(t) => HubToolResult::text(t),
        Err(e) => HubToolResult::error(e),
    }
}

fn approval_event(id: &str, info: &HubActionInfo, status: &str) -> Value {
    json!({ "kind": "approval", "requestId": id, "toolName": format!("hub_{}", info.action), "input": {}, "status": status, "hub": info })
}

/// How many changes of this kind a session has waiting for the person.
fn waiting_of(session_id: &str, action: &str) -> usize {
    hub().pending.values().filter(|p| p.session_id == session_id && p.action == action && p.state == State::Waiting).count()
}

/// Ask the person (or not, when this change is remembered); the change runs once allowed.
async fn ask(state: &AppState, session_id: &str, info: HubActionInfo, run: Run, opts: AskOptions) -> HubToolResult {
    let id = format!("hub:{}", uuid_v4());
    let in_turn = state.runtime.is_active(session_id);
    // a card with values to fill in, and a change marked `once`, always ask: nothing is remembered for them
    let has_fields = info.fields.as_ref().is_some_and(|f| !f.is_empty());
    let key = (!has_fields && info.once != Some(true)).then(|| format!("{} {}", info.action, opts.target));
    let remembered = key.as_ref().is_some_and(|k| hub().remembered.get(session_id).is_some_and(|set| set.contains(k)));
    if remembered {
        let info = HubActionInfo { remembered: Some(true), ..info };
        runtime::feed_put(state, session_id, &format!("ap:{id}"), approval_event(&id, &info, "allowed"));
        return perform(state.clone(), run, Values::new()).await;
    }
    hub().pending.insert(
        id.clone(),
        Pending {
            session_id: session_id.into(),
            action: info.action.clone(),
            key,
            run: Some(run),
            drop: opts.drop,
            state: State::Waiting,
            result: None,
            in_turn,
            app: state.clone(),
        },
    );
    runtime::feed_put(state, session_id, &format!("ap:{id}"), approval_event(&id, &info, "pending"));
    runtime::feed_set_status(state, session_id, SessionStatus::Waiting);
    HubToolResult::pending(id)
}

fn uuid_v4() -> String {
    crate::db::new_id()
}

/// Is another request of the session (a hub change, or a permission the agent asked) still
/// waiting for the person?
fn still_waiting(state: &AppState, session_id: &str) -> bool {
    let Ok(db) = state.db() else { return false };
    repo::events(&db, session_id).is_ok_and(|all| all.iter().any(|e| e["kind"] == "approval" && e["status"] == "pending"))
}

/// The person's answer to a hub change (`POST /sessions/:id/approvals/hub:…`); false — nothing
/// waits under that id.
pub async fn respond(state: &AppState, session_id: &str, request_id: &str, d: &crate::agents::ApprovalDecision) -> bool {
    let allow = d.decision == crate::agents::Decision::Allow;
    // its session is gone (deleted with its project or group): nothing is changed for it
    let exists = state.db().ok().and_then(|db| repo::get(&db, session_id).ok().flatten()).is_some();
    let (run, dropped) = {
        let mut h = hub();
        let Some(p) = h.pending.get_mut(request_id) else { return false };
        if p.session_id != session_id || p.state != State::Waiting {
            return false;
        }
        if !exists {
            drop(h);
            forget(session_id);
            return false;
        }
        if allow {
            p.state = State::Running;
            let run = p.run.take();
            let key = p.key.clone();
            if d.remember == Some(true)
                && let Some(key) = key
            {
                h.remembered.entry(session_id.to_string()).or_default().insert(key);
            }
            (run, None)
        } else {
            let reason = d.reason.as_deref().map(str::trim).filter(|r| !r.is_empty());
            p.result = Some(HubToolResult::error(format!(
                "The person declined this change{}.",
                reason.map(|r| format!(": {r}")).unwrap_or_default()
            )));
            p.state = State::Done;
            p.run = None;
            (None, p.drop.take())
        }
    };
    if let Some(dropped) = dropped {
        dropped();
    }
    let uid = format!("ap:{request_id}");
    if allow {
        runtime::feed_patch(state, session_id, &uid, json!({ "status": "allowed" }));
        let result = match run {
            Some(run) => perform(state.clone(), run, d.values.clone().unwrap_or_default()).await,
            None => HubToolResult::error("Nothing to do"),
        };
        if let Some(p) = hub().pending.get_mut(request_id) {
            p.result = Some(result);
            p.state = State::Done;
        }
    } else {
        let reason = d.reason.as_deref().map(str::trim).filter(|r| !r.is_empty());
        let mut patch = json!({ "status": "denied" });
        if let Some(r) = reason {
            patch["reason"] = json!(r);
        }
        runtime::feed_patch(state, session_id, &uid, patch);
    }
    // the session goes on only when nothing else waits for the person (another card, the agent's own request)
    if !still_waiting(state, session_id) {
        runtime::feed_set_status(state, session_id, SessionStatus::Running);
    }
    true
}

const EXPIRED: &str = "The session stopped before the person answered.";

/// Take the waiting changes `which` picks out of the game: their outcome (for a poll still to
/// come) is the refusal, what was prepared for them is dropped, and their cards say "expired".
fn expire(which: impl Fn(&str, &Pending) -> bool) {
    let gone: Vec<(String, String, AppState, Option<Dropper>)> = {
        let mut h = hub();
        h.pending
            .iter_mut()
            .filter(|(id, p)| p.state == State::Waiting && which(id, p))
            .map(|(id, p)| {
                p.state = State::Done;
                p.result = Some(HubToolResult::error(EXPIRED));
                p.run = None;
                (id.clone(), p.session_id.clone(), p.app.clone(), p.drop.take())
            })
            .collect()
    };
    for (id, session_id, app, dropped) in gone {
        if let Some(dropped) = dropped {
            dropped();
        }
        runtime::feed_patch(&app, &session_id, &format!("ap:{id}"), json!({ "status": "expired" }));
    }
}

/// The session's turn is over (answered, stopped, its process gone): the changes it still
/// waited for expire.
pub fn end_turn(session_id: &str) {
    expire(|_, p| p.session_id == session_id);
}

/// `GET /sessions/:id/hub/:requestId`: the change's outcome, or still waiting (asked in a turn
/// that is gone: it expires).
pub fn poll(state: &AppState, session_id: &str, request_id: &str) -> ApiResult<HubToolResult> {
    let stale = {
        let h = hub();
        let Some(p) = h.pending.get(request_id).filter(|p| p.session_id == session_id) else {
            return Err(HttpError::not_found("No such hub request"));
        };
        p.state == State::Waiting && p.in_turn
    };
    if stale && !state.runtime.is_active(session_id) {
        expire(|id, _| id == request_id);
    }
    let mut h = hub();
    if h.pending.get(request_id).is_some_and(|p| p.state == State::Done && p.result.is_some()) {
        return Ok(h.pending.remove(request_id).and_then(|p| p.result).unwrap_or_default());
    }
    Ok(HubToolResult::pending(request_id))
}

/// Forget a session's "for this session" choices and its waiting changes (the session is deleted).
pub fn forget(session_id: &str) {
    let dropped: Vec<Dropper> = {
        let mut h = hub();
        h.remembered.remove(session_id);
        let ids: Vec<String> = h.pending.iter().filter(|(_, p)| p.session_id == session_id).map(|(id, _)| id.clone()).collect();
        ids.iter().filter_map(|id| h.pending.remove(id)).filter(|p| p.state == State::Waiting).filter_map(|p| p.drop).collect()
    };
    for d in dropped {
        d();
    }
}

// ---------- the call ----------

pub async fn call(state: &AppState, session_id: &str, tool: &str, a: &Args) -> ApiResult<HubToolResult> {
    {
        let db = state.db()?;
        if repo::get(&db, session_id)?.is_none() {
            return Err(HttpError::not_found("Session not found"));
        }
    }
    Ok(match dispatch(state, session_id, tool, a).await {
        Ok(r) => r,
        Err(e) => HubToolResult::error(e.message),
    })
}

/// A change that only touches the database, as a `Run`.
fn db_work(f: impl FnOnce(&Connection, &crate::Config) -> ApiResult<String> + Send + 'static) -> Run {
    db_work_v(move |db, cfg, _| f(db, cfg))
}

/// A database change that takes the card's values.
fn db_work_v(f: impl FnOnce(&Connection, &crate::Config, Values) -> ApiResult<String> + Send + 'static) -> Run {
    Box::new(move |state: AppState, values: Values| {
        Box::pin(async move {
            let db = state.db().map_err(|e| e.message)?;
            f(&db, state.config(), values).map_err(|e| e.message)
        }) as Work
    })
}

/// The given name / description / instructions of a project or group, in the order the TS
/// server lists them, checked as `catalog.rs` takes them.
fn text_patch(a: &Args) -> ApiResult<Vec<(&'static str, String)>> {
    let mut patch = vec![];
    for (k, max) in [("name", 120), ("description", 4000), ("instructions", 20_000)] {
        let Some(v) = a.get(k).and_then(Value::as_str) else { continue };
        if utf16_len(v) > max {
            return Err(HttpError::bad_request(format!("{k} is too long (max {max})")));
        }
        patch.push((k, v.to_string()));
    }
    if patch.iter().any(|(k, v)| *k == "name" && v.trim().is_empty()) {
        return Err(HttpError::bad_request("Name is required"));
    }
    Ok(patch)
}

/// A port given by the agent: 1–65535, or none.
fn port_of(v: Option<&Value>) -> ApiResult<Option<u16>> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_f64()
            .filter(|p| p.fract() == 0.0 && (1.0..=65535.0).contains(p))
            .map(|p| Some(p as u16))
            .ok_or_else(|| HttpError::bad_request("port: 1-65535")),
    }
}

fn check_note(note: &str) -> ApiResult<()> {
    if utf16_len(note) > 2000 { Err(HttpError::bad_request("note: at most 2000 characters")) } else { Ok(()) }
}

fn card(action: &str, title: String, lines: Vec<String>, details: Vec<HubActionDetail>) -> HubActionInfo {
    HubActionInfo { action: action.into(), title, lines, details: details_or_none(details), ..Default::default() }
}

async fn dispatch(state: &AppState, session_id: &str, tool: &str, a: &Args) -> ApiResult<HubToolResult> {
    match tool {
        "hub_context" => Ok(HubToolResult::text(context(state, session_id, a).await?)),
        "hub_projects" => Ok(HubToolResult::text(projects_text(&*state.db()?)?)),
        "hub_ssh_connections" => Ok(HubToolResult::text(ssh_text(&*state.db()?)?)),
        "hub_ssh_bind" => {
            let (o, c) = {
                let db = state.db()?;
                (owner(&db, session_id, a)?, connection(&db, a.get("connection"))?)
            };
            let note = s(a.get("note"));
            check_note(&note)?;
            let mut details = vec![];
            let desc = if c.description.is_empty() { String::new() } else { format!(" — {}", cut_note(&c.description, text::LINE_MAX)) };
            let mut lines = vec![format!("{}@{}:{}{desc}", c.username, c.host, c.port)];
            if !note.is_empty() {
                lines.push(text_line("Note", &note, &mut details));
            }
            let tested = !c.host_keys.trim().is_empty();
            if !tested {
                lines.push("Not tested yet: agents get it after a test.".into());
            }
            let info = card("ssh.bind", format!("Attach SSH {} to {}", c.name, o.name()), lines, details);
            let target = format!("{} {}", o.key(), c.id);
            let run = db_work(move |db, _| {
                let mut list: Vec<Value> = crate::ssh::bindings(db, o.ssh())?
                    .into_iter()
                    .filter(|b| b.connection.id != c.id)
                    .map(|b| json!({ "connectionId": b.connection.id, "note": b.note }))
                    .collect();
                list.push(json!({ "connectionId": c.id, "note": note }));
                crate::ssh::set_bindings(db, o.ssh(), bindings_input(list)?)?;
                Ok(format!(
                    "Attached {} to {}.{}",
                    c.name,
                    o.name(),
                    if tested {
                        format!(" Agent sessions there reach it as `ssh {}` from their next message.", c.name)
                    } else {
                        " It is not tested yet: hub_ssh_test, then agents get it.".to_string()
                    }
                ))
            });
            Ok(ask(state, session_id, info, run, to(target)).await)
        }
        "hub_ssh_unbind" => {
            let (o, c, attached) = {
                let db = state.db()?;
                let o = owner(&db, session_id, a)?;
                let c = connection(&db, a.get("connection"))?;
                let attached = crate::ssh::bindings(&db, o.ssh())?.iter().any(|b| b.connection.id == c.id);
                (o, c, attached)
            };
            if !attached {
                return Ok(HubToolResult::text(format!("{} is not attached to {}.", c.name, o.name())));
            }
            let info = card("ssh.unbind", format!("Detach SSH {} from {}", c.name, o.name()), vec![], vec![]);
            let target = format!("{} {}", o.key(), c.id);
            let run = db_work(move |db, _| {
                let list: Vec<Value> = crate::ssh::bindings(db, o.ssh())?
                    .into_iter()
                    .filter(|b| b.connection.id != c.id)
                    .map(|b| json!({ "connectionId": b.connection.id, "note": b.note }))
                    .collect();
                crate::ssh::set_bindings(db, o.ssh(), bindings_input(list)?)?;
                Ok(format!("Detached {} from {}.", c.name, o.name()))
            });
            Ok(ask(state, session_id, info, run, to(target)).await)
        }
        "hub_ssh_create" => {
            let port = port_of(a.get("port"))?;
            let username = s(a.get("username"));
            let user_ok = !username.is_empty()
                && username.len() <= 64
                && !username.starts_with('-')
                && username.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
            if !user_ok {
                return Err(HttpError::bad_request("username: latin letters, digits, dots, dashes and underscores"));
            }
            let name = crate::ssh::check_name(&s(a.get("name")))?;
            let host = crate::ssh::check_host(&s(a.get("host")))?;
            let description = s(a.get("description"));
            if utf16_len(&description) > 4000 {
                return Err(HttpError::bad_request("description: at most 4000 characters"));
            }
            if crate::ssh::list(&*state.db()?)?.iter().any(|c| c.name.to_lowercase() == name.to_lowercase()) {
                return Err(HttpError::bad_request(format!("An SSH connection named {name} exists")));
            }
            let shown_port = port.unwrap_or(22);
            let mut details = vec![];
            let mut lines = vec![format!("{username}@{host}:{shown_port}")];
            if !description.is_empty() {
                lines.push(text_line("Description", &description, &mut details));
            }
            lines.push("The hub generates a new key for it.".into());
            let info = card("ssh.create", format!("Add SSH connection {name}"), lines, details);
            let target = format!("{name} {username}@{host}:{shown_port}");
            let body = json!({ "name": name, "host": host, "port": port, "username": username, "description": description });
            let run = db_work(move |db, cfg| {
                let input: crate::ssh::Input = serde_json::from_value(body).map_err(|e| HttpError::bad_request(e.to_string()))?;
                let c = crate::ssh::create(db, cfg, input)?;
                let key = c.public_key.trim();
                let line = format!(
                    "mkdir -p ~/.ssh && chmod 700 ~/.ssh && echo '{key}' >> ~/.ssh/authorized_keys && chmod 600 ~/.ssh/authorized_keys"
                );
                Ok(format!(
                    "Added {}. Its public key:\n{key}\n\nOn the server, as {}, the person runs:\n{line}\n\nThen hub_ssh_test {}.",
                    c.name, c.username, c.name
                ))
            });
            Ok(ask(state, session_id, info, run, to(target)).await)
        }
        "hub_ssh_test" => {
            let c = connection(&*state.db()?, a.get("connection"))?;
            let info = card(
                "ssh.test",
                format!("Connect to {} and trust its host key", c.name),
                vec![format!("{}@{}:{}", c.username, c.host, c.port)],
                vec![],
            );
            let target = c.id.clone();
            let run: Run = Box::new(move |state: AppState, _: Values| {
                Box::pin(async move {
                    let r = crate::ssh::test(&state, &c.id).await.map_err(|e| e.message)?;
                    if !r.ok {
                        return Err(format!("Can't connect to {}: {}", c.name, r.output));
                    }
                    Ok(format!(
                        "Connected to {}; its host key is trusted now. Agents of the projects it is attached to get it from their next message.",
                        c.name
                    ))
                }) as Work
            });
            Ok(ask(state, session_id, info, run, to(target)).await)
        }
        "hub_project_update" => {
            let p = project_of(&*state.db()?, session_id, a)?;
            let patch = text_patch(a)?;
            if patch.is_empty() {
                return Ok(HubToolResult::error("Nothing to change: give name, description or instructions."));
            }
            let mut details = vec![];
            let lines = patch.iter().map(|(k, v)| text_line(k, v, &mut details)).collect();
            let info = card("project.update", format!("Change project {}", p.name), lines, details);
            let target = p.id.clone();
            let run = db_work(move |db, _| {
                let get = |k: &str| patch.iter().find(|(x, _)| *x == k).map(|(_, v)| v.clone());
                let keys = patch.iter().map(|(k, _)| *k).collect::<Vec<_>>().join(", ");
                let r = catalog::update_project(
                    db,
                    &p.id,
                    catalog::ProjectPatch { name: get("name"), description: get("description"), instructions: get("instructions") },
                )?;
                Ok(format!("Project {} changed ({keys}).", r.name))
            });
            Ok(ask(state, session_id, info, run, to(target)).await)
        }
        "hub_group_update" => {
            let g = pick(&groups::list(&*state.db()?)?, &s(a.get("group")), "group")?;
            let patch = text_patch(a)?;
            if patch.is_empty() {
                return Ok(HubToolResult::error("Nothing to change: give name, description or instructions."));
            }
            let mut details = vec![];
            let lines = patch.iter().map(|(k, v)| text_line(k, v, &mut details)).collect();
            let info = card("group.update", format!("Change group {}", g.name), lines, details);
            let target = g.id.clone();
            let run = db_work(move |db, cfg| {
                let get = |k: &str| patch.iter().find(|(x, _)| *x == k).map(|(_, v)| v.clone());
                let keys = patch.iter().map(|(k, _)| *k).collect::<Vec<_>>().join(", ");
                let r = catalog::update_group(
                    db,
                    cfg,
                    &g.id,
                    catalog::GroupFields {
                        name: get("name"),
                        description: get("description"),
                        instructions: get("instructions"),
                        ..Default::default()
                    },
                )?;
                Ok(format!("Group {} changed ({keys}).", r.group.name))
            });
            Ok(ask(state, session_id, info, run, to(target)).await)
        }
        "hub_run_add" => {
            let p = project_of(&*state.db()?, session_id, a)?;
            let (name, command) = (s(a.get("name")), s(a.get("command")));
            let port = port_of(a.get("port"))?;
            if name.is_empty() || utf16_len(&name) > 60 {
                return Err(HttpError::bad_request("Name is required (max 60)"));
            }
            if command.is_empty() || utf16_len(&command) > 2000 {
                return Err(HttpError::bad_request("Command is required"));
            }
            // the command in full: it is what the person allows
            let line = format!("{name}: {}{}", one_line(&command), port.map(|p| format!(" (port {p})")).unwrap_or_default());
            let details = if command.contains('\n') {
                vec![HubActionDetail { label: "Command".into(), text: command.clone(), diff: None }]
            } else {
                vec![]
            };
            let info = card("run.add", format!("Add a run command to {}", p.name), vec![line], details);
            let target = p.id.clone();
            let body = json!({ "name": name, "command": command, "port": port });
            let run = db_work(move |db, _| {
                let fields: crate::runs::RunFields = serde_json::from_value(body).map_err(|e| HttpError::bad_request(e.to_string()))?;
                let p = projects::get(db, &p.id)?.unwrap_or(p);
                let r = crate::runs::create_run(db, &p, &fields)?;
                Ok(format!("Added the run command {} to {}.", r.config.name, p.name))
            });
            Ok(ask(state, session_id, info, run, to(target)).await)
        }
        "hub_mcp_catalog" => {
            let q = s(a.get("query"));
            let r = crate::extensions::mcp_catalog(if q.is_empty() { None } else { Some(&q) }, None).await?;
            Ok(HubToolResult::text(catalog_text(&r.entries)))
        }
        "hub_mcp_servers" => {
            let db = state.db()?;
            let list = crate::project_mcp::list(&db)?;
            if list.is_empty() {
                return Ok(HubToolResult::text("The hub keeps no MCP servers for projects yet (hub_mcp_add adds one)."));
            }
            let (projects_all, groups_all) = (catalog::list_projects(&db)?, groups::list(&db)?);
            let mut out = vec!["# MCP servers for projects".to_string()];
            for x in &list {
                let mut where_: Vec<String> = x
                    .project_ids
                    .iter()
                    .map(|id| format!("project {}", projects_all.iter().find(|p| &p.id == id).map(|p| p.name.as_str()).unwrap_or(id)))
                    .collect();
                where_.extend(
                    x.group_ids
                        .iter()
                        .map(|id| format!("group {}", groups_all.iter().find(|g| &g.id == id).map(|g| g.name.as_str()).unwrap_or(id))),
                );
                let desc = if x.description.is_empty() { String::new() } else { format!(" — {}", one_line(&x.description)) };
                let mut vars = vec![];
                if !x.env.is_empty() {
                    vars.push(format!("variables: {}", x.env.join(", ")));
                }
                if !x.headers.is_empty() {
                    vars.push(format!("headers: {}", x.headers.join(", ")));
                }
                let vars = if vars.is_empty() { String::new() } else { format!(" — {}", vars.join("; ")) };
                out.push(format!(
                    "- `{}` — {}{desc}{vars} — attached to: {}",
                    x.name,
                    how_run_brief(x),
                    if where_.is_empty() { "nothing".to_string() } else { where_.join(", ") }
                ));
            }
            Ok(HubToolResult::text(out.join("\n")))
        }
        "hub_mcp_add" => {
            let target = {
                let db = state.db()?;
                let sess = repo::get(&db, session_id)?;
                let has = !s(a.get("project")).is_empty()
                    || !s(a.get("group")).is_empty()
                    || sess.as_ref().is_some_and(|x| x.project_id.is_some() || x.group_id.is_some());
                if has { Some(owner(&db, session_id, a)?) } else { None }
            };
            let given_env = strings(a.get("env"));
            let given_headers = strings(a.get("headers"));
            let mut fields: Vec<HubActionField> = vec![];
            let mut secret_vars: Option<Vec<(String, bool)>> = None;
            let (transport, command, args, url, name, description, catalog_id);
            let catalog_ref = s(a.get("catalog"));
            if !catalog_ref.is_empty() {
                let Some(found) = crate::extensions::catalog_lookup(&catalog_ref).await? else {
                    return Ok(HubToolResult::error(format!("No catalog entry {catalog_ref}: look it up with hub_mcp_catalog.")));
                };
                if found.options.is_empty() {
                    return Ok(HubToolResult::error(format!(
                        "{} has no way to run it the hub knows: add it by hand (command or url).",
                        found.title
                    )));
                }
                let idx = a.get("option").and_then(Value::as_f64);
                let o = match idx {
                    Some(i) if i >= 0.0 && i.fract() == 0.0 => found.options.get(i as usize),
                    Some(_) => None,
                    None => found.options.first(),
                };
                let Some(o) = o else {
                    let shown = a.get("option").map(|v| v.to_string()).unwrap_or_default();
                    return Ok(HubToolResult::error(format!(
                        "{} has no option {shown}: options 0…{}.",
                        found.title,
                        found.options.len() as i64 - 1
                    )));
                };
                for v in &o.env {
                    if !given_env.iter().any(|(k, _)| k == &v.name) {
                        fields.push(field(v, "env"));
                    }
                }
                for v in &o.headers {
                    if !given_headers.iter().any(|(k, _)| k == &v.name) {
                        fields.push(field(v, "header"));
                    }
                }
                secret_vars = Some(o.env.iter().chain(o.headers.iter()).map(|v| (v.name.clone(), v.secret)).collect());
                transport = o.transport.as_str().to_string();
                command = o.command.clone().unwrap_or_default();
                args = o.args.clone();
                url = o.url.clone().unwrap_or_default();
                let n = s(a.get("name"));
                name = if n.is_empty() { found.suggested_name.clone() } else { n };
                let d = s(a.get("description"));
                description = if d.is_empty() { found.description.clone() } else { d };
                catalog_id = found.id.clone();
            } else {
                let t = s(a.get("transport"));
                transport = if !t.is_empty() {
                    t
                } else if !s(a.get("url")).is_empty() {
                    "http".into()
                } else {
                    "stdio".into()
                };
                command = s(a.get("command"));
                args = string_list(a.get("args"));
                url = s(a.get("url"));
                name = s(a.get("name"));
                description = s(a.get("description"));
                catalog_id = String::new();
                // a remote server takes its values as headers (X-API-Key, Authorization), a command as variables
                let kind = if transport == "stdio" { "env" } else { "header" };
                let given = if kind == "env" { &given_env } else { &given_headers };
                for n in unique(string_list(a.get("ask"))) {
                    if given.iter().any(|(k, _)| k == &n) {
                        continue;
                    }
                    fields.push(HubActionField {
                        name: n,
                        description: String::new(),
                        secret: true,
                        required: true,
                        value: None,
                        kind: Some(kind.into()),
                    });
                }
            }
            // checked as project_mcp.rs takes them, before the person is asked
            if name.is_empty() {
                return Ok(HubToolResult::error("Give it a name."));
            }
            let bad = |m: &str| Err(HttpError::bad_request(m));
            if name.len() > 64 || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
                return bad("Name: 1–64 letters, digits, - or _");
            }
            if name.eq_ignore_ascii_case("hub") {
                return Err(HttpError::bad_request(format!("Name: {name} is the hub's own server")));
            }
            if !["stdio", "http", "sse"].contains(&transport.as_str()) {
                return bad("transport: stdio, http or sse");
            }
            if utf16_len(&command) > 1000 {
                return bad("command: at most 1000 characters");
            }
            if utf16_len(&url) > 2000 {
                return bad("url: at most 2000 characters");
            }
            if transport == "stdio" && command.is_empty() {
                return bad("Command is required for a stdio server");
            }
            let lower = url.to_ascii_lowercase();
            let rest = lower.strip_prefix("https://").or_else(|| lower.strip_prefix("http://"));
            if transport != "stdio" && !rest.is_some_and(|r| !r.is_empty() && !r.chars().any(char::is_whitespace)) {
                return bad("URL: an http:// or https:// address");
            }
            if args.len() > 100 || args.iter().any(|x| utf16_len(x) > 4096) {
                return bad("args: a list of strings");
            }
            if utf16_len(&description) > 4000 {
                return bad("description: at most 4000 characters");
            }
            let names_of = |kind: &str| -> Vec<String> {
                fields.iter().filter(|f| (f.kind.as_deref() == Some("header")) == (kind == "header")).map(|f| f.name.clone()).collect()
            };
            check_mcp_values("env", &names_of("env"), &given_env)?;
            check_mcp_values("header", &names_of("header"), &given_headers)?;
            if crate::project_mcp::find(&*state.db()?, &name)?.is_some() {
                return Ok(HubToolResult::error(format!("The hub already keeps an MCP server named {name}: hub_mcp_bind attaches it.")));
            }
            let note = s(a.get("note"));
            check_note(&note)?;
            let mut details = vec![];
            let mut lines = vec![how_run(&transport, &command, &args, &url)];
            if !description.is_empty() {
                lines.push(text_line("Description", &description, &mut details));
            }
            let given: Vec<(String, String)> = given_env.iter().chain(given_headers.iter()).cloned().collect();
            // as `{ ...env, ...headers }`: a name given twice shows once, in its first place, with the last value
            let mut merged: Vec<(String, String)> = vec![];
            for (k, v) in given {
                match merged.iter_mut().find(|(x, _)| *x == k) {
                    Some(e) => e.1 = v,
                    None => merged.push((k, v)),
                }
            }
            let secret = |n: &str| secret_vars.as_ref().is_none_or(|vs| vs.iter().find(|(x, _)| x == n).is_none_or(|(_, sec)| *sec));
            lines.extend(given_lines(&merged, secret));
            if let Some(t) = &target {
                let note = if note.is_empty() { String::new() } else { format!(" — {}", cut_note(&note, text::LINE_MAX)) };
                lines.push(format!("Attach to {}{note}", t.name()));
            }
            let info = HubActionInfo {
                fields: fields_or_none(fields.clone()),
                ..card("mcp.add", format!("Add MCP server {name}"), lines, details)
            };
            let key = format!("{} {name}", target.as_ref().map_or("-".to_string(), Owner::key));
            let run = db_work_v(move |db, cfg, values| {
                let (env, headers) = filled(&fields, &values)?;
                let input = crate::project_mcp::Input {
                    name: Some(name),
                    transport: Some(transport),
                    command: Some(command),
                    args: Some(json!(args)),
                    url: Some(url),
                    env: Some(object(given_env.into_iter().chain(env))),
                    headers: Some(object(given_headers.into_iter().chain(headers))),
                    description: Some(description),
                    catalog: Some(catalog_id),
                };
                let x = crate::project_mcp::create(db, &cfg.data_dir, input)?;
                if let Some(t) = &target {
                    crate::project_mcp::bind(db, t.ssh(), &x.id, &note)?;
                }
                Ok(match &target {
                    Some(t) => format!(
                        "Added the MCP server {} and attached it to {}: agent sessions there get its tools (mcp__{}__…) from their next message.",
                        x.name,
                        t.name(),
                        x.name
                    ),
                    None => format!("Added the MCP server {} (attached to nothing yet: hub_mcp_bind).", x.name),
                })
            });
            Ok(ask(state, session_id, info, run, to(key)).await)
        }
        "hub_mcp_bind" => {
            let (o, x) = {
                let db = state.db()?;
                (owner(&db, session_id, a)?, mcp_server(&db, a.get("server"))?)
            };
            let note = s(a.get("note"));
            check_note(&note)?;
            let mut details = vec![];
            let mut lines = vec![how_run_brief(&x)];
            if !x.description.is_empty() {
                lines.push(cut_note(&x.description, text::LINE_MAX));
            }
            if !note.is_empty() {
                lines.push(text_line("Note", &note, &mut details));
            }
            let info = card("mcp.bind", format!("Attach MCP server {} to {}", x.name, o.name()), lines, details);
            let target = format!("{} {}", o.key(), x.id);
            let run = db_work(move |db, _| {
                crate::project_mcp::bind(db, o.ssh(), &x.id, &note)?;
                Ok(format!("Attached {} to {}: agent sessions there get its tools from their next message.", x.name, o.name()))
            });
            Ok(ask(state, session_id, info, run, to(target)).await)
        }
        "hub_mcp_unbind" => {
            let (o, x, attached) = {
                let db = state.db()?;
                let o = owner(&db, session_id, a)?;
                let x = mcp_server(&db, a.get("server"))?;
                let attached = crate::project_mcp::bindings(&db, o.ssh())?.iter().any(|b| b.server.id == x.id);
                (o, x, attached)
            };
            if !attached {
                return Ok(HubToolResult::text(format!("{} is not attached to {}.", x.name, o.name())));
            }
            let info = card("mcp.unbind", format!("Detach MCP server {} from {}", x.name, o.name()), vec![], vec![]);
            let target = format!("{} {}", o.key(), x.id);
            let run = db_work(move |db, _| {
                crate::project_mcp::unbind(db, o.ssh(), &x.id)?;
                Ok(format!("Detached {} from {}.", x.name, o.name()))
            });
            Ok(ask(state, session_id, info, run, to(target)).await)
        }
        "hub_mcp_set" => {
            let x = mcp_server(&*state.db()?, a.get("server"))?;
            let given_env = strings(a.get("env"));
            let given_headers = strings(a.get("headers"));
            // a remote server takes its values as headers, a command as variables
            let kind = if x.transport.as_str() == "stdio" { "env" } else { "header" };
            let (given, kept) = if kind == "env" { (&given_env, &x.env) } else { (&given_headers, &x.headers) };
            let fields: Vec<HubActionField> = unique(string_list(a.get("ask")))
                .into_iter()
                .filter(|n| !given.iter().any(|(k, _)| k == n))
                .map(|n| HubActionField {
                    description: if kept.contains(&n) { "A new value".into() } else { String::new() },
                    name: n,
                    secret: true,
                    required: true,
                    value: None,
                    kind: Some(kind.into()),
                })
                .collect();
            let description = a.get("description").and_then(Value::as_str).map(str::to_string);
            if fields.is_empty() && given_env.is_empty() && given_headers.is_empty() && description.is_none() {
                return Ok(HubToolResult::error("Nothing to change: give ask, env, headers or description."));
            }
            let asked: Vec<String> = fields.iter().map(|f| f.name.clone()).collect();
            check_mcp_values("env", if kind == "env" { &asked } else { &[] }, &given_env)?;
            check_mcp_values("header", if kind == "header" { &asked } else { &[] }, &given_headers)?;
            if description.as_ref().is_some_and(|d| utf16_len(d.trim()) > 4000) {
                return Err(HttpError::bad_request("description: at most 4000 characters"));
            }
            let mut details = vec![];
            let mut merged: Vec<(String, String)> = vec![];
            for (k, v) in given_env.iter().chain(given_headers.iter()).cloned() {
                match merged.iter_mut().find(|(x, _)| *x == k) {
                    Some(e) => e.1 = v,
                    None => merged.push((k, v)),
                }
            }
            let mut lines = given_lines(&merged, |_| true);
            if let Some(d) = &description {
                lines.push(text_line("description", d, &mut details));
            }
            let info = HubActionInfo {
                fields: fields_or_none(fields.clone()),
                ..card("mcp.set", format!("Change MCP server {}", x.name), lines, details)
            };
            let target = x.id.clone();
            let run = db_work_v(move |db, cfg, values| {
                let (env, headers) = filled(&fields, &values)?;
                let input = crate::project_mcp::Input {
                    env: Some(object(given_env.into_iter().chain(env))),
                    headers: Some(object(given_headers.into_iter().chain(headers))),
                    description,
                    ..Default::default()
                };
                crate::project_mcp::update(db, &cfg.data_dir, &x.id, input)?;
                Ok(format!("Changed {}: agent sessions get the new values from their next message.", x.name))
            });
            Ok(ask(state, session_id, info, run, to(target)).await)
        }
        "hub_mcp_remove" => {
            let x = mcp_server(&*state.db()?, a.get("server"))?;
            let n = x.project_ids.len() + x.group_ids.len();
            let lines = if n > 0 { vec![format!("Attached to {n} project(s) / group(s): they lose it.")] } else { vec![] };
            let info = card("mcp.remove", format!("Remove MCP server {} from the hub", x.name), lines, vec![]);
            let target = x.id.clone();
            let run = db_work(move |db, _| {
                crate::project_mcp::delete(db, &x.id)?;
                Ok(format!("Removed {}.", x.name))
            });
            Ok(ask(state, session_id, info, run, to(target)).await)
        }
        other => Ok(match admin::dispatch(state, session_id, other, a).await? {
            Some(r) => r,
            None => HubToolResult::error(format!("Unknown hub tool {other}")),
        }),
    }
}

fn bindings_input(list: Vec<Value>) -> ApiResult<Vec<crate::ssh::BindingInput>> {
    serde_json::from_value(Value::Array(list)).map_err(|e| HttpError::bad_request(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_names_every_tool_once() {
        let names = tool_names("hub");
        assert_eq!(names.len(), 29);
        assert_eq!(names[0], "mcp__hub__hub_context");
        assert_eq!(names.last().map(String::as_str), Some("mcp__hub__hub_group_members"));
        let unique: HashSet<&String> = names.iter().collect();
        assert_eq!(unique.len(), names.len());
        for t in tools().as_array().into_iter().flatten() {
            assert!(t["description"].as_str().is_some_and(|d| d.len() > 30), "{}", t["name"]);
            assert_eq!(t["inputSchema"]["type"], "object");
        }
    }
}
