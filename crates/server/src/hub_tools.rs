//! The hub's own tools for agents (`hub_*` in the hub MCP) — a port of `hub-tools.ts` and
//! `hub-tools-spec.ts`: read what the hub has (projects, groups, SSH connections, git logins,
//! secrets' names, run commands) and change it on the person's word. `hubness mcp` only
//! forwards: the list (`GET /sessions/:id/hub/tools`) and the calls (`POST /sessions/:id/hub`)
//! are the server's.
//!
//! Every change asks in the session's feed (an approval card with `hub`), whatever the agent's
//! permission mode. "For this session" on the card allows that kind of change without asking
//! until the hub restarts. A change waits for its answer outside the HTTP call: the call
//! returns `{ pending }` and the MCP server polls `GET /sessions/:id/hub/:requestId`. No tool
//! returns a secret's value or a private key.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::{LazyLock, Mutex};

use hubness_core::{GitLoginSource, HubActionInfo, HubToolResult, Project, ProjectGroup, SessionStatus, SshConnection};
use rusqlite::Connection;
use serde_json::{Map, Value, json};

use crate::db::{groups, projects, sessions as repo};
use crate::error::{ApiResult, HttpError};
use crate::{AppState, catalog, runtime};

type Args = Map<String, Value>;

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

/// The tools, as `tools/list` gives them (the same text as `hub-tools-spec.ts`).
pub fn tools() -> Value {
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

/// Newlines (and the blanks around them) become one space.
fn one_line(t: &str) -> String {
    t.split('\n').map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" ")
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
                p.repo_url.as_ref().map(|r| format!(" · remote {r}")).unwrap_or_default()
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
        out.push(format!("- {} — id {} — {}{}", p.name, p.id, p.path, p.repo_url.map(|r| format!(" — {r}")).unwrap_or_default()));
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

// ---------- changes, on the person's word ----------

type Work = Pin<Box<dyn Future<Output = Result<String, String>> + Send>>;
/// The change itself, run once allowed.
type Run = Box<dyn FnOnce(AppState) -> Work + Send>;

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
    run: Option<Run>,
    state: State,
    result: Option<HubToolResult>,
    /// Asked during a turn: when that turn is gone before the answer, the change expires.
    in_turn: bool,
}

#[derive(Default)]
struct Hub {
    pending: HashMap<String, Pending>,
    /// Kinds of change allowed "for this session", per session (until the hub restarts).
    remembered: HashMap<String, HashSet<String>>,
}

static HUB: LazyLock<Mutex<Hub>> = LazyLock::new(Mutex::default);

fn hub() -> std::sync::MutexGuard<'static, Hub> {
    HUB.lock().unwrap_or_else(|e| e.into_inner())
}

async fn perform(state: AppState, run: Run) -> HubToolResult {
    match run(state).await {
        Ok(t) => HubToolResult::text(t),
        Err(e) => HubToolResult::error(e),
    }
}

fn approval_event(id: &str, info: &HubActionInfo, status: &str) -> Value {
    json!({ "kind": "approval", "requestId": id, "toolName": format!("hub_{}", info.action), "input": {}, "status": status, "hub": info })
}

/// Ask the person (or not, when this kind is remembered); the change runs once allowed.
async fn ask(state: &AppState, session_id: &str, info: HubActionInfo, run: Run) -> HubToolResult {
    let id = format!("hub:{}", uuid_v4());
    let in_turn = state.runtime.is_active(session_id);
    let remembered = hub().remembered.get(session_id).is_some_and(|set| set.contains(&info.action));
    if remembered {
        let info = HubActionInfo { remembered: Some(true), ..info };
        runtime::feed_put(state, session_id, &format!("ap:{id}"), approval_event(&id, &info, "allowed"));
        return perform(state.clone(), run).await;
    }
    hub().pending.insert(
        id.clone(),
        Pending {
            session_id: session_id.into(),
            action: info.action.clone(),
            run: Some(run),
            state: State::Waiting,
            result: None,
            in_turn,
        },
    );
    runtime::feed_put(state, session_id, &format!("ap:{id}"), approval_event(&id, &info, "pending"));
    runtime::feed_set_status(state, session_id, SessionStatus::Waiting);
    HubToolResult::pending(id)
}

fn uuid_v4() -> String {
    crate::db::new_id()
}

/// The person's answer to a hub change (`POST /sessions/:id/approvals/hub:…`); false — nothing
/// waits under that id.
pub async fn respond(state: &AppState, session_id: &str, request_id: &str, d: &crate::agents::ApprovalDecision) -> bool {
    let allow = d.decision == crate::agents::Decision::Allow;
    let run = {
        let mut h = hub();
        let Some(p) = h.pending.get_mut(request_id) else { return false };
        if p.session_id != session_id || p.state != State::Waiting {
            return false;
        }
        let action = p.action.clone();
        if allow {
            p.state = State::Running;
            let run = p.run.take();
            if d.remember == Some(true) {
                h.remembered.entry(session_id.to_string()).or_default().insert(action);
            }
            run
        } else {
            let reason = d.reason.as_deref().map(str::trim).filter(|r| !r.is_empty());
            p.result = Some(HubToolResult::error(format!(
                "The person declined this change{}.",
                reason.map(|r| format!(": {r}")).unwrap_or_default()
            )));
            p.state = State::Done;
            None
        }
    };
    let uid = format!("ap:{request_id}");
    if allow {
        runtime::feed_patch(state, session_id, &uid, json!({ "status": "allowed" }));
        let result = match run {
            Some(run) => perform(state.clone(), run).await,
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
    runtime::feed_set_status(state, session_id, SessionStatus::Running);
    true
}

/// `GET /sessions/:id/hub/:requestId`: the change's outcome, or still waiting (asked in a turn
/// that is gone: it expires).
pub fn poll(state: &AppState, session_id: &str, request_id: &str) -> ApiResult<HubToolResult> {
    let expired = {
        let mut h = hub();
        let Some(p) = h.pending.get(request_id).filter(|p| p.session_id == session_id) else {
            return Err(HttpError::not_found("No such hub request"));
        };
        if p.state == State::Done && p.result.is_some() {
            return Ok(h.pending.remove(request_id).and_then(|p| p.result).unwrap_or_default());
        }
        if p.state == State::Waiting && p.in_turn && !state.runtime.is_active(session_id) {
            h.pending.remove(request_id);
            true
        } else {
            false
        }
    };
    if expired {
        runtime::feed_patch(state, session_id, &format!("ap:{request_id}"), json!({ "status": "expired" }));
        return Ok(HubToolResult::error("The session stopped before the person answered."));
    }
    Ok(HubToolResult::pending(request_id))
}

/// Forget a session's "for this session" choices and its waiting changes (the session is deleted).
pub fn forget(session_id: &str) {
    let mut h = hub();
    h.remembered.remove(session_id);
    h.pending.retain(|_, p| p.session_id != session_id);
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
    Box::new(move |state: AppState| {
        Box::pin(async move {
            let db = state.db().map_err(|e| e.message)?;
            f(&db, state.config()).map_err(|e| e.message)
        }) as Work
    })
}

/// The given name / description / instructions, in the order the TS server lists them.
fn text_patch(a: &Args) -> Vec<(&'static str, String)> {
    ["name", "description", "instructions"]
        .into_iter()
        .filter_map(|k| a.get(k).and_then(Value::as_str).map(|v| (k, v.to_string())))
        .collect()
}

fn patch_lines(patch: &[(&str, String)]) -> Vec<String> {
    patch
        .iter()
        .map(|(k, v)| {
            let short: String = one_line(v).chars().take(300).collect();
            format!("{k}: {}", if short.is_empty() { "(empty)".to_string() } else { short })
        })
        .collect()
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
            let desc = if c.description.is_empty() { String::new() } else { format!(" — {}", one_line(&c.description)) };
            let mut lines = vec![format!("{}@{}:{}{desc}", c.username, c.host, c.port)];
            if !note.is_empty() {
                lines.push(format!("Note: {note}"));
            }
            let tested = !c.host_keys.trim().is_empty();
            if !tested {
                lines.push("Not tested yet: agents get it after a test.".into());
            }
            let info = HubActionInfo {
                action: "ssh.bind".into(),
                title: format!("Attach SSH {} to {}", c.name, o.name()),
                lines,
                remembered: None,
            };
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
            Ok(ask(state, session_id, info, run).await)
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
            let info = HubActionInfo {
                action: "ssh.unbind".into(),
                title: format!("Detach SSH {} from {}", c.name, o.name()),
                lines: vec![],
                remembered: None,
            };
            let run = db_work(move |db, _| {
                let list: Vec<Value> = crate::ssh::bindings(db, o.ssh())?
                    .into_iter()
                    .filter(|b| b.connection.id != c.id)
                    .map(|b| json!({ "connectionId": b.connection.id, "note": b.note }))
                    .collect();
                crate::ssh::set_bindings(db, o.ssh(), bindings_input(list)?)?;
                Ok(format!("Detached {} from {}.", c.name, o.name()))
            });
            Ok(ask(state, session_id, info, run).await)
        }
        "hub_ssh_create" => {
            let port = a.get("port").filter(|p| p.is_number()).cloned();
            let (name, host, username, description) = (s(a.get("name")), s(a.get("host")), s(a.get("username")), s(a.get("description")));
            let shown_port = port.as_ref().map(|p| p.to_string()).unwrap_or_else(|| "22".into());
            let mut lines = vec![format!("{username}@{host}:{shown_port}")];
            if !description.is_empty() {
                lines.push(description.clone());
            }
            lines.push("The hub generates a new key for it.".into());
            let info = HubActionInfo { action: "ssh.create".into(), title: format!("Add SSH connection {name}"), lines, remembered: None };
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
            Ok(ask(state, session_id, info, run).await)
        }
        "hub_ssh_test" => {
            let c = connection(&*state.db()?, a.get("connection"))?;
            let info = HubActionInfo {
                action: "ssh.test".into(),
                title: format!("Connect to {} and trust its host key", c.name),
                lines: vec![format!("{}@{}:{}", c.username, c.host, c.port)],
                remembered: None,
            };
            let run: Run = Box::new(move |state: AppState| {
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
            Ok(ask(state, session_id, info, run).await)
        }
        "hub_project_update" => {
            let p = project_of(&*state.db()?, session_id, a)?;
            let patch = text_patch(a);
            if patch.is_empty() {
                return Ok(HubToolResult::error("Nothing to change: give name, description or instructions."));
            }
            let info = HubActionInfo {
                action: "project.update".into(),
                title: format!("Change project {}", p.name),
                lines: patch_lines(&patch),
                remembered: None,
            };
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
            Ok(ask(state, session_id, info, run).await)
        }
        "hub_group_update" => {
            let g = pick(&groups::list(&*state.db()?)?, &s(a.get("group")), "group")?;
            let patch = text_patch(a);
            if patch.is_empty() {
                return Ok(HubToolResult::error("Nothing to change: give name, description or instructions."));
            }
            let info = HubActionInfo {
                action: "group.update".into(),
                title: format!("Change group {}", g.name),
                lines: patch_lines(&patch),
                remembered: None,
            };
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
            Ok(ask(state, session_id, info, run).await)
        }
        "hub_run_add" => {
            let p = project_of(&*state.db()?, session_id, a)?;
            let (name, command) = (s(a.get("name")), s(a.get("command")));
            let port = a.get("port").filter(|p| p.is_number()).cloned();
            let line = format!("{name}: {command}{}", port.as_ref().map(|p| format!(" (port {p})")).unwrap_or_default());
            let info = HubActionInfo {
                action: "run.add".into(),
                title: format!("Add a run command to {}", p.name),
                lines: vec![line],
                remembered: None,
            };
            let body = json!({ "name": name, "command": command, "port": port });
            let run = db_work(move |db, _| {
                let fields: crate::runs::RunFields = serde_json::from_value(body).map_err(|e| HttpError::bad_request(e.to_string()))?;
                let p = projects::get(db, &p.id)?.unwrap_or(p);
                let r = crate::runs::create_run(db, &p, &fields)?;
                Ok(format!("Added the run command {} to {}.", r.config.name, p.name))
            });
            Ok(ask(state, session_id, info, run).await)
        }
        other => Ok(HubToolResult::error(format!("Unknown hub tool {other}"))),
    }
}

fn bindings_input(list: Vec<Value>) -> ApiResult<Vec<crate::ssh::BindingInput>> {
    serde_json::from_value(Value::Array(list)).map_err(|e| HttpError::bad_request(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_line_joins_lines() {
        assert_eq!(one_line("a\n  b \n\n c"), "a b c");
        assert_eq!(one_line("  x  "), "x");
    }

    #[test]
    fn the_list_names_every_tool_once() {
        let names = tool_names("hub");
        assert_eq!(names.len(), 10);
        assert_eq!(names[0], "mcp__hub__hub_context");
    }
}
