//! Session turns — a port of `runtime.ts`: starts the agent for a message, persists and
//! broadcasts its events, tracks running turns for stop and approvals.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use hubness_core::{GlobalStreamMsg, HubEvent, Session, SessionStatus, SessionStreamMsg};
use rusqlite::Connection;
use serde_json::{Map, Value, json};

use crate::agents::{self, ApprovalDecision, RunHandle, StopReason};
use crate::db::{self, groups, kv, projects, sessions as repo};
use crate::environments::{self, Wrap};
use crate::error::{ApiResult, HttpError};
use crate::sessions::truncate;
use crate::{AppState, catalog, context, paths, workspaces};

/// Default titles — replaced by the first message (Russian ones are for old records).
const DEFAULT_TITLES: &[&str] = &["New session", "New chat", "Новая сессия", "Новый чат"];

/// A running agent process and its turn. Once the turn has answered (`Turn::answered`) the
/// process may linger — Claude Code waits for its background tasks before it exits; the
/// session is idle for the user then.
#[derive(Clone)]
struct Active {
    handle: Arc<dyn RunHandle>,
    turn: Arc<Turn>,
}

/// Running turns by session id.
#[derive(Default, Clone)]
pub struct Runtime {
    active: Arc<Mutex<HashMap<String, Active>>>,
    /// Sessions whose turn is being set up (between the "is it busy?" check and the agent's
    /// start): a second message in that window is refused like one to a running turn.
    starting: Arc<Mutex<std::collections::HashSet<String>>>,
}

/// A session reserved for a turn that is starting; released when dropped.
struct Starting {
    set: Arc<Mutex<std::collections::HashSet<String>>>,
    id: String,
}

impl Drop for Starting {
    fn drop(&mut self) {
        self.set.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.id);
    }
}

impl Runtime {
    /// The agent is at work in the session (a process that only lingers after its answer is
    /// not), or a turn is being set up for it.
    pub fn is_active(&self, session_id: &str) -> bool {
        self.running(session_id) || self.starting.lock().unwrap_or_else(|e| e.into_inner()).contains(session_id)
    }

    /// A turn of the session runs and has not answered yet.
    fn running(&self, session_id: &str) -> bool {
        self.active.lock().expect("runtime lock").get(session_id).is_some_and(|a| !a.turn.answered.load(Ordering::SeqCst))
    }

    /// Stop the session's process quietly: nothing it says reaches the feed. For one lingering
    /// after its answer, and for a session being deleted (its events would have no session).
    /// Never call it (or `stop`) with the database lock held on purpose: an agent's reader may
    /// be waiting for the database with its own state locked.
    pub fn retire(&self, session_id: &str) {
        let Some(a) = self.active.lock().expect("runtime lock").remove(session_id) else { return };
        a.turn.retired.store(true, Ordering::SeqCst);
        a.handle.stop(StopReason::User);
        // the hub changes it still waited for expire with it
        crate::hub_tools::end_turn(session_id);
    }

    /// Reserve the session for a new turn: `None` while one runs or is starting.
    fn reserve(&self, session_id: &str) -> Option<Starting> {
        let mut starting = self.starting.lock().unwrap_or_else(|e| e.into_inner());
        if self.running(session_id) || !starting.insert(session_id.to_string()) {
            return None;
        }
        Some(Starting { set: self.starting.clone(), id: session_id.to_string() })
    }

    fn handle(&self, session_id: &str) -> Option<Arc<dyn RunHandle>> {
        self.active.lock().expect("runtime lock").get(session_id).map(|a| a.handle.clone())
    }

    /// Stop the session's agent. One that has already answered is stopped quietly.
    pub fn stop(&self, session_id: &str) -> bool {
        let Some(a) = self.active.lock().expect("runtime lock").get(session_id).cloned() else { return false };
        if a.turn.answered.load(Ordering::SeqCst) {
            self.retire(session_id);
        } else {
            a.handle.stop(StopReason::User);
        }
        true
    }

    /// The session's running turn (also one that lingers after its answer), unless retired.
    fn turn(&self, session_id: &str) -> Option<Arc<Turn>> {
        self.active.lock().expect("runtime lock").get(session_id).map(|a| a.turn.clone()).filter(|t| !t.retired.load(Ordering::SeqCst))
    }

    pub fn respond(&self, session_id: &str, request_id: &str, d: ApprovalDecision) -> bool {
        self.handle(session_id).is_some_and(|h| h.respond(request_id, d))
    }

    /// Hub exit: the feed shows "interrupted by restart", not "stopped" (nothing for an answered turn).
    pub fn stop_all(&self) {
        for a in self.active.lock().expect("runtime lock").values() {
            if a.turn.answered.load(Ordering::SeqCst) {
                a.turn.retired.store(true, Ordering::SeqCst);
            }
            a.handle.stop(StopReason::Shutdown);
        }
    }
}

/// What an agent adapter gets for one turn (the TS `RunContext`).
pub struct Turn {
    state: AppState,
    pub session: Mutex<Session>,
    pub cwd: String,
    pub prompt: String,
    /// Files attached to this message (paths are already in `prompt`).
    pub attachments: Vec<hubness_core::Attachment>,
    pub extra_dirs: Vec<String>,
    pub system_prompt: Option<String>,
    pub wrap: Wrap,
    /// Extra environment for the agent process (project secrets, if allowed).
    pub env: Vec<(String, String)>,
    /// Hub MCP servers (open_pane).
    pub mcp_servers: Vec<crate::mcp::McpServer>,
    seq: Mutex<i64>,
    cache: Mutex<HashMap<String, HubEvent>>,
    log: TurnLog,
    /// The agent has answered (a `result`); it may still come back on its own (a background
    /// task finished), which makes it running again.
    answered: AtomicBool,
    /// Replaced by a newer turn or stopped after its answer: whatever it still says is dropped.
    retired: AtomicBool,
}

/// Event kinds that mean the agent is at work again (new events, not updates of old ones).
const WORK_KINDS: &[&str] = &["text", "thinking", "tool", "approval"];

impl Turn {
    pub fn session(&self) -> Session {
        self.session.lock().expect("turn lock").clone()
    }

    /// The session id (without cloning the whole session, as `session()` does).
    fn session_id(&self) -> String {
        self.session.lock().expect("turn lock").id.clone()
    }

    fn stored(&self, uid: &str) -> Option<HubEvent> {
        if let Some(e) = self.cache.lock().expect("turn lock").get(uid) {
            return Some(e.clone());
        }
        self.stored_in_db(uid)
    }

    fn stored_in_db(&self, uid: &str) -> Option<HubEvent> {
        // the session lock before the database, as everywhere (`set_agent_session_id`)
        let sid = self.session_id();
        let db = self.state.db().ok()?;
        db.query_row("SELECT data FROM events WHERE session_id = ? AND uid = ?", [&sid, uid], |r| r.get::<_, String>(0))
            .ok()
            .and_then(|d| serde_json::from_str(&d).ok())
    }

    pub fn get(&self, uid: &str) -> Option<HubEvent> {
        self.stored(uid)
    }

    /// Create or replace an event. `persist = false`: broadcast only (delta streaming).
    pub fn put(&self, uid: &str, body: Value, persist: bool) {
        if self.retired.load(Ordering::SeqCst) {
            return;
        }
        let kind = body["kind"].as_str().unwrap_or_default().to_string();
        // only seq and ts of the previous version are kept: read them without cloning it
        // (a streamed message is replaced on every delta and keeps growing)
        let seq_ts = |p: &Value| (p["seq"].as_i64(), p["ts"].as_str().map(String::from));
        let cached = self.cache.lock().expect("turn lock").get(uid).map(seq_ts);
        let (seq, ts) = cached.or_else(|| self.stored_in_db(uid).as_ref().map(seq_ts)).unwrap_or_default();
        let is_new = seq.is_none();
        let seq = seq.unwrap_or_else(|| {
            let mut s = self.seq.lock().expect("turn lock");
            let v = *s;
            *s += 1;
            v
        });
        let ts = ts.unwrap_or_else(db::now);
        // body first, then the service fields (the key order of the TS server)
        let mut ev = Map::new();
        if let Value::Object(b) = body {
            ev.extend(b);
        }
        ev.insert("uid".into(), json!(uid));
        ev.insert("seq".into(), json!(seq));
        ev.insert("ts".into(), json!(ts));
        let ev = Value::Object(ev);
        self.cache.lock().expect("turn lock").insert(uid.to_string(), ev.clone());
        let sid = self.session_id();
        // an event that can't be stored (its session was deleted meanwhile) is not shown either
        if !persist || self.state.db().is_ok_and(|db| repo::put_event(&db, &sid, &ev).is_ok()) {
            self.state.bus.emit_session(&sid, SessionStreamMsg::Event { event: ev });
        }
        if kind == "result" {
            // the agent has answered: the turn is over for the user, even if the process lingers;
            // a turn that ends with a result is idle even when the answer is an error (API Error 529)
            self.answered.store(true, Ordering::SeqCst);
            finish_turn(&self.state, &sid, false);
        } else if is_new && WORK_KINDS.contains(&kind.as_str()) && self.answered.swap(false, Ordering::SeqCst) {
            // it came back on its own (a background task finished)
            set_status(&self.state, &sid, SessionStatus::Running);
        }
    }

    /// Partially update an existing event (a `null` field removes it).
    pub fn patch(&self, uid: &str, patch: Value, persist: bool) {
        let Some(Value::Object(mut prev)) = self.stored(uid) else { return };
        for k in ["uid", "seq", "ts"] {
            prev.shift_remove(k);
        }
        if let Value::Object(p) = patch {
            for (k, v) in p {
                if v.is_null() {
                    prev.shift_remove(&k);
                } else {
                    prev.insert(k, v);
                }
            }
        }
        self.put(uid, Value::Object(prev), persist);
    }

    pub fn set_status(&self, status: SessionStatus) {
        if self.retired.load(Ordering::SeqCst) {
            return;
        }
        if matches!(status, SessionStatus::Running | SessionStatus::Waiting) {
            self.answered.store(false, Ordering::SeqCst);
        }
        set_status(&self.state, &self.session_id(), status);
    }

    pub fn set_agent_session_id(&self, id: &str) {
        let mut s = self.session.lock().expect("turn lock");
        if self.retired.load(Ordering::SeqCst) || s.agent_session_id.as_deref() == Some(id) {
            return;
        }
        if let Ok(db) = self.state.db() {
            let _ = db.execute("UPDATE sessions SET agent_session_id = ?, updated_at = ? WHERE id = ?", (id, db::now(), &s.id));
        }
        s.agent_session_id = Some(id.to_string());
    }

    /// Raw agent output, appended to the run's log file. A failed write never breaks the turn.
    pub fn raw(&self, line: &str) {
        // a retired process (replaced, or its session deleted) writes nothing anymore
        if !self.retired.load(Ordering::SeqCst) {
            self.log.raw(line);
        }
    }

    /// Full session history (for agents without their own memory).
    pub fn history(&self) -> Vec<HubEvent> {
        let sid = self.session_id();
        self.state.db().ok().and_then(|db| repo::events(&db, &sid).ok()).unwrap_or_default()
    }

    pub fn kv_set(&self, key: &str, value: &Value) {
        if let Ok(db) = self.state.db() {
            let _ = kv::set(&db, key, value);
        }
    }

    pub fn data_dir(&self) -> &std::path::Path {
        &self.state.config().data_dir
    }

    pub fn kv_get<T: serde::de::DeserializeOwned>(&self, key: &str) -> Option<T> {
        self.state.db().ok().and_then(|db| kv::get(&db, key).ok().flatten())
    }

    fn last_is_error(&self) -> bool {
        let sid = self.session_id();
        let Ok(db) = self.state.db() else { return false };
        let last: Option<String> =
            db.query_row("SELECT data FROM events WHERE session_id = ? ORDER BY seq DESC LIMIT 1", [&sid], |r| r.get(0)).ok();
        last.and_then(|d| serde_json::from_str::<Value>(&d).ok()).is_some_and(|e| e["kind"] == "notice" && e["level"] == "error")
    }
}

// ---------- events the hub itself adds to a session (hub changes asked for) ----------

/// Put an event into a session (the TS `sessionFeed`): through the running turn's feed (its
/// sequence numbers), else straight to the store and the stream. Never call it with the
/// database lock held.
pub fn feed_put(state: &AppState, session_id: &str, uid: &str, body: Value) {
    if let Some(t) = state.runtime.turn(session_id) {
        return t.put(uid, body, true);
    }
    let Ok(db) = state.db() else { return };
    let prev: Option<Value> = stored_event(&db, session_id, uid);
    let seq = match prev.as_ref().and_then(|p| p["seq"].as_i64()) {
        Some(s) => s,
        None => repo::next_seq(&db, session_id).unwrap_or(0),
    };
    let ts = prev.as_ref().and_then(|p| p["ts"].as_str().map(String::from)).unwrap_or_else(db::now);
    let mut ev = Map::new();
    if let Value::Object(b) = body {
        ev.extend(b);
    }
    ev.insert("uid".into(), json!(uid));
    ev.insert("seq".into(), json!(seq));
    ev.insert("ts".into(), json!(ts));
    let ev = Value::Object(ev);
    let _ = repo::put_event(&db, session_id, &ev);
    drop(db);
    state.bus.emit_session(session_id, SessionStreamMsg::Event { event: ev });
}

/// Update fields of a session's event (see `feed_put`).
pub fn feed_patch(state: &AppState, session_id: &str, uid: &str, patch: Value) {
    if let Some(t) = state.runtime.turn(session_id) {
        return t.patch(uid, patch, true);
    }
    let prev = match state.db() {
        Ok(db) => stored_event(&db, session_id, uid),
        Err(_) => return,
    };
    let Some(Value::Object(mut prev)) = prev else { return };
    for k in ["uid", "seq", "ts"] {
        prev.shift_remove(k);
    }
    if let Value::Object(p) = patch {
        for (k, v) in p {
            prev.insert(k, v);
        }
    }
    feed_put(state, session_id, uid, Value::Object(prev));
}

/// The running turn's status (waiting for the person, running again); nothing without a turn.
pub fn feed_set_status(state: &AppState, session_id: &str, status: SessionStatus) {
    if let Some(t) = state.runtime.turn(session_id) {
        t.set_status(status);
    }
}

fn stored_event(db: &Connection, session_id: &str, uid: &str) -> Option<Value> {
    db.query_row("SELECT data FROM events WHERE session_id = ? AND uid = ?", [session_id, uid], |r| r.get::<_, String>(0))
        .ok()
        .and_then(|d| serde_json::from_str(&d).ok())
}

fn announce(state: &AppState, s: &Session) {
    state.bus.emit_session(&s.id, SessionStreamMsg::Session { session: s.clone() });
    state.bus.emit_global(GlobalStreamMsg::Session { session: s.clone() });
}

/// The turn is over (answered, or its process is gone): idle or error; a session started from
/// a kanban card sends the card to review.
fn finish_turn(state: &AppState, id: &str, failed: bool) {
    set_status(state, id, if failed { SessionStatus::Error } else { SessionStatus::Idle });
    // the hub changes the turn still waited for expire with it
    crate::hub_tools::end_turn(id);
    if !failed && let Ok(db) = state.db() {
        let card: Option<String> = repo::get(&db, id).ok().flatten().and_then(|s| s.card_id);
        if let Some(card) = card {
            let _ = crate::kanban::card_to_review(&db, &card);
        }
    }
}

pub fn set_status(state: &AppState, id: &str, status: SessionStatus) {
    let session = state.db().ok().and_then(|db| {
        let st = serde_json::to_value(status).ok()?.as_str()?.to_string();
        db.execute("UPDATE sessions SET status = ?, updated_at = ? WHERE id = ?", (st, db::now(), id)).ok()?;
        repo::get(&db, id).ok().flatten()
    });
    if let Some(s) = session {
        announce(state, &s);
    }
}

/// The session's working folder: the project repository, the group workspace, or the chat's
/// Inbox folder (old chats from before Inbox: `<data>/chats/<id>`).
pub fn session_cwd(db: &Connection, cfg: &crate::Config, s: &Session) -> ApiResult<String> {
    if let Some(pid) = &s.project_id {
        return Ok(projects::get(db, pid)?.ok_or_else(|| HttpError::not_found("Session project not found"))?.path);
    }
    if let Some(gid) = &s.group_id {
        let g = groups::get(db, gid)?.ok_or_else(|| HttpError::not_found("Session group not found"))?;
        return Ok(workspaces::group_workspace(db, cfg, &g.id, &catalog::group_projects(db, &g)?)?.path);
    }
    let dir = match &s.cwd {
        Some(c) => std::path::PathBuf::from(c),
        None => cfg.chats_dir.join(&s.id),
    };
    std::fs::create_dir_all(&dir)?;
    Ok(paths::to_string(&dir))
}

fn now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

/// Run blocking work (processes, short waits) so that an async worker isn't held up by it.
fn off_the_async_threads<T>(f: impl FnOnce() -> T) -> T {
    match tokio::runtime::Handle::try_current() {
        Ok(h) if h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => tokio::task::block_in_place(f),
        _ => f(),
    }
}

/// Start a turn: record the user message, launch the agent, return the updated session.
pub fn send_message(state: &AppState, session_id: &str, text: &str, attachments: Vec<hubness_core::Attachment>) -> ApiResult<Session> {
    let (parts, starting) = gather_turn(state, session_id, text, &attachments)?;
    let TurnParts { session, prompt, cwd, scope, mut env, ssh_plan, ssh_untested, git_access, mcp, hub_instructions, seq } = parts;

    let ssh = turn_ssh(ssh_plan, &ssh_untested);
    // the bound author signs the agent's commits (written before the agent starts)
    let repos: Vec<(String, String)> = scope.project.iter().chain(scope.members.iter()).map(|p| (p.path.clone(), p.id.clone())).collect();
    let st = state.clone();
    off_the_async_threads(move || {
        let _ = std::thread::spawn(move || {
            if let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() {
                rt.block_on(async {
                    for (path, id) in &repos {
                        crate::git::sync_author(&st, path, Some(id)).await;
                    }
                });
            }
        })
        .join();
    });
    let parts_ctx: Vec<String> =
        [scope.context, ssh.session.as_ref().map(|s| s.context.clone()), Some(mcp.context.clone()), Some(git_access.context)]
            .into_iter()
            .flatten()
            .filter(|c| !c.is_empty())
            .collect();
    let scope_ctx = if parts_ctx.is_empty() { None } else { Some(parts_ctx.join("\n\n")) };
    if let Some(s) = &ssh.session {
        env.extend(s.env.iter().cloned());
    }
    env.extend(git_access.env);
    let turn = Arc::new(Turn {
        state: state.clone(),
        session: Mutex::new(session.clone()),
        // the agent is told where attached files are; images also go to the model directly
        prompt,
        attachments: attachments.clone(),
        cwd,
        // a group session sees exactly the member repositories (real paths, not symlinks)
        extra_dirs: scope.members.iter().map(|p| p.path.clone()).collect(),
        system_prompt: context::session_system_prompt(&hub_instructions, scope_ctx),
        wrap: ssh_wrap(scope.wrap, ssh.session.as_ref()),
        env,
        mcp_servers: state.self_url.get().and_then(|url| crate::mcp::hub_mcp(url, session_id)).into_iter().chain(mcp.servers).collect(),
        seq: Mutex::new(seq),
        cache: Mutex::default(),
        log: open_turn_log(state.config(), session_id),
        answered: AtomicBool::new(false),
        retired: AtomicBool::new(false),
    });

    let mut user = json!({ "kind": "user", "text": text });
    if !attachments.is_empty() {
        user["attachments"] = json!(attachments);
    }
    turn.put(&format!("u:{}", now_ms()), user, true);
    let paths: Vec<&str> = attachments.iter().map(|a| a.path.as_str()).collect();
    turn.raw(&json!({ "hub": "user", "ts": db::now(), "text": text, "attachments": paths }).to_string());
    for (tag, level, notice) in &ssh.notices {
        turn.put(&format!("{tag}:{}", now_ms()), json!({ "kind": "notice", "level": level, "text": notice }), true);
    }
    if !mcp.failed.is_empty() {
        let text =
            format!("MCP: {} can't be opened (the secret key changed) — enter its values again in Harness → MCP.", mcp.failed.join(", "));
        turn.put(&format!("mcp:{}", now_ms()), json!({ "kind": "notice", "level": "error", "text": text }), true);
    }
    set_status(state, session_id, SessionStatus::Running);

    launch(state, session_id, &session.agent.kind, turn, ssh.session, starting);
    // (never a panic here: one with the database locked would poison the lock for every request)
    let session = repo::get(&*state.db()?, session_id)?;
    if session.is_none() {
        // deleted while the turn was being set up: its agent has nothing to work for
        state.runtime.retire(session_id);
    }
    session.ok_or_else(|| HttpError::not_found("Session not found"))
}

/// What a turn is made of, gathered under the database lock (the SSH setup — processes,
/// waiting — happens after it is released).
struct TurnParts {
    session: Session,
    prompt: String,
    cwd: String,
    scope: TurnScope,
    /// Project secrets, if the project shares them with agents.
    env: Vec<(String, String)>,
    /// A broken setup (an unreadable key) costs the turn its SSH, not the turn.
    ssh_plan: Result<Option<crate::ssh::Plan>, String>,
    /// Bound but not tested yet: not for the agent — the person is told.
    ssh_untested: Vec<String>,
    /// The git logins of the bindings marked for agents.
    git_access: crate::git_auth::AgentAccess,
    /// The MCP servers the hub keeps for the project / group, for this turn.
    mcp: crate::project_mcp::TurnMcp,
    hub_instructions: String,
    seq: i64,
}

fn gather_turn(
    state: &AppState,
    session_id: &str,
    text: &str,
    attachments: &[hubness_core::Attachment],
) -> ApiResult<(TurnParts, Starting)> {
    let db = state.db()?;
    let cfg = state.config();
    let (session, starting) = accept_message(&db, &state.runtime, session_id, text, attachments)?;
    let session = titled(&db, session, text, attachments)?;
    if let Some(id) = &session.project_id {
        db.execute("UPDATE projects SET updated_at = ? WHERE id = ?", (db::now(), id))?;
    }
    if let Some(id) = &session.group_id {
        db.execute("UPDATE project_groups SET updated_at = ? WHERE id = ?", (db::now(), id))?;
    }
    let cwd = session_cwd(&db, cfg, &session)?;
    let scope = turn_scope(&db, cfg, &session, &cwd)?;
    let env = match &scope.project {
        Some(p) if environments::saved_runtime(&db, &p.id)?.share_secrets_with_agents == Some(true) => {
            crate::secrets::env(&db, &cfg.data_dir, &p.id)?
        }
        _ => vec![],
    };
    // after a chat is moved into a project, the agent gets a conversation summary (once)
    let handoff: Option<String> = db.query_row("SELECT handoff FROM sessions WHERE id = ?", [session_id], |r| r.get(0))?;
    if handoff.is_some() {
        db.execute("UPDATE sessions SET handoff = NULL WHERE id = ?", [session_id])?;
    }
    let owners = scope.owners();
    let ssh_plan = crate::ssh::plan(&db, cfg, &owners, session_id).map_err(|e| e.message);
    let ssh_untested = crate::ssh::untested(&db, &owners).unwrap_or_default();
    let git_owners: Vec<crate::git_auth::Owner> = owners
        .iter()
        .map(|o| match o {
            crate::ssh::Owner::Project(id) => crate::git_auth::Owner::Project(id),
            crate::ssh::Owner::Group(id) => crate::git_auth::Owner::Group(id),
        })
        .collect();
    let git_access = crate::git_auth::agent_git_access(&db, &cfg.data_dir, &git_owners).unwrap_or_default();
    let mcp = crate::project_mcp::turn_mcp(&db, &cfg.data_dir, &owners).unwrap_or_default();
    let prompt = match handoff {
        Some(h) => format!("{h}\n{text}"),
        None => text.to_string(),
    } + &crate::attachments::note(attachments);
    let parts = TurnParts {
        session,
        prompt,
        cwd,
        env,
        ssh_plan,
        ssh_untested,
        git_access,
        mcp,
        hub_instructions: catalog::settings(&db, cfg)?.session_instructions,
        seq: repo::next_seq(&db, session_id)?,
        scope,
    };
    Ok((parts, starting))
}

/// The session exists, is not busy (it is reserved for the new turn) and the message is not
/// empty; a lingering previous turn is retired.
fn accept_message(
    db: &Connection,
    rt: &Runtime,
    session_id: &str,
    text: &str,
    attachments: &[hubness_core::Attachment],
) -> ApiResult<(Session, Starting)> {
    let session = repo::get(db, session_id)?.ok_or_else(|| HttpError::not_found("Session not found"))?;
    let Some(starting) = rt.reserve(session_id) else {
        return Err(HttpError::new(409, "The agent is still working — wait for it or stop it"));
    };
    if text.trim().is_empty() && attachments.is_empty() {
        return Err(HttpError::bad_request("Empty message"));
    }
    // the previous turn's process still waits for its background tasks: the new turn replaces it
    rt.retire(session_id);
    Ok((session, starting))
}

/// A session with a default title is named after its first message.
fn titled(db: &Connection, session: Session, text: &str, attachments: &[hubness_core::Attachment]) -> ApiResult<Session> {
    if !session.title.is_empty() && !DEFAULT_TITLES.contains(&session.title.as_str()) {
        return Ok(session);
    }
    let source =
        if text.trim().is_empty() { attachments.iter().map(|a| a.name.as_str()).collect::<Vec<_>>().join(", ") } else { text.to_string() };
    let t = source.split_whitespace().collect::<Vec<_>>().join(" ");
    let title = if t.encode_utf16().count() > 60 { format!("{}…", truncate(&t, 57)) } else { t };
    repo::update(db, &session.id, repo::Patch { title: Some(title), agent: None })?.ok_or_else(|| HttpError::not_found("Session not found"))
}

/// What the session belongs to: its project or group, and what follows from it for the agent.
struct TurnScope {
    project: Option<hubness_core::Project>,
    group: Option<hubness_core::ProjectGroup>,
    /// The group's repositories (empty for a project or a chat).
    members: Vec<hubness_core::Project>,
    /// The project manifest / group context for the system prompt.
    context: Option<String>,
    /// The sandbox launcher, if the scope runs sandboxed.
    wrap: Wrap,
}

impl TurnScope {
    /// Whose SSH connections the turn gets (a group: its own and its repositories').
    fn owners(&self) -> Vec<crate::ssh::Owner<'_>> {
        match (&self.project, &self.group) {
            (Some(p), _) => vec![crate::ssh::Owner::Project(&p.id)],
            (None, Some(g)) => std::iter::once(crate::ssh::Owner::Group(&g.id))
                .chain(self.members.iter().map(|p| crate::ssh::Owner::Project(&p.id)))
                .collect(),
            _ => vec![],
        }
    }
}

fn turn_scope(db: &Connection, cfg: &crate::Config, session: &Session, cwd: &str) -> ApiResult<TurnScope> {
    let project = match &session.project_id {
        Some(id) => projects::get(db, id)?,
        None => None,
    };
    let group = match &session.group_id {
        Some(id) => groups::get(db, id)?,
        None => None,
    };
    let members = match &group {
        Some(g) => catalog::group_projects(db, g)?,
        None => vec![],
    };
    let context = match (&project, &group) {
        (Some(p), _) => context::project_context(p),
        (None, Some(g)) => Some(context::group_context(g, &members)),
        _ => None,
    };
    let wrap = match (&project, &group) {
        (Some(p), _) if environments::project_sandbox(db, p)? => {
            Wrap { bwrap: Some(environments::bwrap_args(db, cfg, std::slice::from_ref(&p.path), &p.path)?) }
        }
        (None, Some(_)) if environments::sandbox_available() => {
            let repos: Vec<String> = members.iter().map(|p| p.path.clone()).collect();
            Wrap { bwrap: Some(environments::bwrap_args(db, cfg, &repos, cwd)?) }
        }
        _ => Wrap::default(),
    };
    Ok(TurnScope { project, group, members, context, wrap })
}

/// The turn's SSH: its session (ssh-agent, config, wrappers; gone when dropped) and the
/// notices for the feed.
struct TurnSsh {
    session: Option<crate::ssh::SessionSsh>,
    /// (uid prefix, level, text) of each notice.
    notices: Vec<(&'static str, &'static str, String)>,
}

/// Start the planned SSH of one turn. A broken setup costs the turn its SSH, not the turn.
fn turn_ssh(plan: Result<Option<crate::ssh::Plan>, String>, untested: &[String]) -> TurnSsh {
    let (session, problem) = match plan {
        Ok(None) => (None, None),
        Ok(Some(plan)) => match off_the_async_threads(|| crate::ssh::start(plan)) {
            Ok(s) if s.failed.is_empty() => (Some(s), None),
            Ok(s) => {
                let problem = format!("SSH: the key of {} could not be loaded — not available in this turn.", s.failed.join(", "));
                (Some(s), Some(problem))
            }
            Err(e) => (None, Some(format!("SSH connections are not available in this turn: {e}"))),
        },
        Err(e) => (None, Some(format!("SSH connections are not available in this turn: {e}"))),
    };
    let mut notices = vec![];
    if let Some(problem) = problem {
        notices.push(("ssh", "error", problem));
    }
    if !untested.is_empty() {
        notices.push(("ssh-untested", "info", crate::ssh::untested_notice(untested)));
    }
    TurnSsh { session, notices }
}

/// The sandbox hides the hub's folders: show it the session's ssh folder, read-only.
fn ssh_wrap(wrap: Wrap, ssh: Option<&crate::ssh::SessionSsh>) -> Wrap {
    match (wrap, ssh) {
        (Wrap { bwrap: Some(mut args) }, Some(s)) => {
            args.extend(["--ro-bind".to_string(), s.mount.clone(), s.mount.clone()]);
            Wrap { bwrap: Some(args) }
        }
        (w, _) => w,
    }
}

/// The raw agent output of a turn, appended to the session's log file. A failed write never
/// breaks the turn.
struct TurnLog {
    path: PathBuf,
    file: Mutex<Option<File>>,
}

fn session_log_file(cfg: &crate::Config, session_id: &str) -> PathBuf {
    Path::new(&cfg.logs_dir).join(format!("{session_id}.jsonl"))
}

/// A deleted session's raw agent output goes with it.
pub fn remove_session_log(cfg: &crate::Config, session_id: &str) {
    let _ = std::fs::remove_file(session_log_file(cfg, session_id));
}

fn open_turn_log(cfg: &crate::Config, session_id: &str) -> TurnLog {
    TurnLog { path: session_log_file(cfg, session_id), file: Mutex::default() }
}

impl TurnLog {
    fn raw(&self, line: &str) {
        let mut file = self.file.lock().expect("turn lock");
        if file.is_none() {
            *file = OpenOptions::new().create(true).append(true).open(&self.path).ok();
        }
        if let Some(f) = file.as_mut() {
            let _ = writeln!(f, "{line}");
        }
    }

    /// The turn is over: close the file (a straggler line opens it again).
    fn close(&self) {
        *self.file.lock().expect("turn lock") = None;
    }
}

/// Start the session's agent for the turn. The turn's SSH lives until the process is gone; the
/// reservation of the session ends once the turn runs (or could not start).
fn launch(state: &AppState, session_id: &str, kind: &str, turn: Arc<Turn>, ssh: Option<crate::ssh::SessionSsh>, starting: Starting) {
    match agents::start(kind, turn.clone()) {
        Err(message) => {
            turn.put(&format!("err:{}", now_ms()), json!({ "kind": "notice", "level": "error", "text": message }), true);
            set_status(state, session_id, SessionStatus::Error);
        }
        Ok((handle, done)) => {
            let rt = &state.runtime;
            rt.active.lock().expect("runtime lock").insert(session_id.to_string(), Active { handle, turn: turn.clone() });
            // the turn runs: the reservation has done its job
            drop(starting);
            let state = state.clone();
            let id = session_id.to_string();
            tokio::spawn(async move {
                let _ = done.await;
                // the process is gone: its ssh-agent and config go away
                drop(ssh);
                turn.log.close();
                // the session was deleted while its agent ran: its log does not come back
                if turn.retired.load(Ordering::SeqCst) && !state.db().is_ok_and(|db| repo::get(&db, &id).is_ok_and(|s| s.is_some())) {
                    remove_session_log(state.config(), &id);
                }
                // a retired process leaves the session to the turn that replaced it
                {
                    let mut active = state.runtime.active.lock().expect("runtime lock");
                    if turn.retired.load(Ordering::SeqCst) || !active.get(&id).is_some_and(|a| Arc::ptr_eq(&a.turn, &turn)) {
                        return;
                    }
                    active.remove(&id);
                }
                finish_turn(&state, &id, turn.last_is_error());
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_turn_being_set_up_counts_as_active() {
        let rt = Runtime::default();
        let starting = rt.reserve("s1").expect("free");
        assert!(rt.is_active("s1"), "a project or session is not removed from under a starting turn");
        assert!(rt.reserve("s1").is_none(), "one turn at a time");
        assert!(!rt.is_active("s2"));
        drop(starting);
        assert!(!rt.is_active("s1"));
        assert!(rt.reserve("s1").is_some());
    }
}
