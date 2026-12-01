//! Agents known to the hub. The core talks to agents only through the `Agent` trait (the TS
//! `AgentModule`) and `RunHandle` (`AgentAdapter`): Claude Code (stream-json) and the ACP
//! agents Codex, OpenCode and Grok. Each agent is one `Agent` impl (in `harness/<kind>.rs`)
//! plus one line in `AGENTS`.

pub mod acp;
pub mod claude;

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use futures_util::future::BoxFuture;
use hubness_core::{AgentConfig, AgentModelsResponse, HarnessInfo, ModelStyle, PermissionMode};
use serde::Deserialize;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::task::JoinHandle;

use crate::AppState;
use crate::error::{ApiResult, HttpError};
use crate::extensions::{Layout, McpStore};
use crate::harness::{claude::ClaudeCode, codex::Codex, grok::Grok, opencode::Opencode};
use crate::runtime::Turn;

/// Registered agents in UI order (the order of the TS registry).
pub(crate) static AGENTS: &[&dyn Agent] = &[&Opencode, &ClaudeCode, &Grok, &Codex];

/// The agent new sessions get when none is chosen.
pub const DEFAULT_KIND: &str = crate::harness::claude::CLAUDE;

/// Cheap availability check of an agent, for pickers.
#[derive(Debug, Clone)]
pub struct AgentStatus {
    pub available: bool,
    pub detail: String,
    pub version: Option<String>,
    /// `None` when the agent has no sign-in of its own (or isn't installed).
    pub signed_in: Option<bool>,
}

/// An agent's folders on a host home, for the sandbox: state it writes while it works (login,
/// history, caches) and its own config, read-only — the agent runs that config outside the
/// sandbox too. Only existing paths are mounted.
#[derive(Debug, Default)]
pub struct StatePaths {
    pub writable: Vec<PathBuf>,
    pub read_only: Vec<PathBuf>,
}

/// One agent: identity, harness data (status, models, the Harness page), where it keeps its
/// config (MCP servers, skills, rules…) and state, and how a turn is started.
pub(crate) trait Agent: Sync {
    fn kind(&self) -> &'static str;
    fn label(&self) -> &'static str;
    /// How the model picker offers models: `options` (the agent's own list) or `search`.
    fn model_style(&self) -> ModelStyle {
        ModelStyle::Search
    }
    fn status(&self) -> BoxFuture<'_, AgentStatus>;
    /// The models for the model picker.
    fn models<'a>(&'a self, s: &'a AppState) -> BoxFuture<'a, AgentModelsResponse>;
    /// The full info of the Harness page; `refresh` also re-reads what is cached for hours.
    fn harness<'a>(&'a self, s: &'a AppState, refresh: bool) -> BoxFuture<'a, HarnessInfo>;
    /// Save the agent's default model in its own config.
    fn set_default_model(&self, _model: Option<&str>) -> ApiResult<()> {
        Err(HttpError::not_found("This agent has no default model setting"))
    }
    /// The CLI that manages provider accounts (`accountMode: providers`) with
    /// `<cli> auth switch|logout <provider> <account>`.
    fn accounts_cli(&self) -> Option<String> {
        None
    }
    /// Where and in which format the agent keeps its MCP servers.
    fn mcp_store(&self) -> McpStore;
    /// The folders and files of skills, rules, subagents, commands and plugins.
    fn extensions(&self, project: Option<&Path>) -> Layout;
    /// Its folders on the home `h` (`data_dir`: the hub data, for legacy profiles).
    fn state_paths(&self, h: &Path, data_dir: &Path) -> StatePaths;
    /// Start a turn. `Err` — a message for the feed.
    fn start(&self, turn: Arc<Turn>) -> Result<Started, String>;
}

pub(crate) fn find(kind: &str) -> Option<&'static dyn Agent> {
    AGENTS.iter().copied().find(|a| a.kind() == kind)
}

/// The agent `kind`, or a 404.
pub(crate) fn get(kind: &str) -> ApiResult<&'static dyn Agent> {
    find(kind).ok_or_else(|| HttpError::not_found("Unknown agent"))
}

pub fn is_known(kind: &str) -> bool {
    find(kind).is_some()
}

/// Agent config of a new session: a registered agent; no mode → the hub default. New
/// sessions always use the agent's default account (legacy profiles only resume old ones).
pub fn validate(kind: &str, model: Option<&str>, mode: Option<PermissionMode>, default_mode: PermissionMode) -> Option<AgentConfig> {
    if !is_known(kind) {
        return None;
    }
    Some(AgentConfig {
        kind: kind.to_string(),
        model: model.map(str::trim).filter(|m| !m.is_empty()).map(String::from),
        permission_mode: Some(mode.unwrap_or(default_mode)),
        account: None,
    })
}

/// Why a turn was stopped: by the user (Stop) or by hub exit/restart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    User,
    Shutdown,
}

/// Feed text about the stop.
pub fn stop_notice(reason: StopReason) -> &'static str {
    match reason {
        StopReason::Shutdown => crate::db::sessions::INTERRUPTED_NOTICE,
        StopReason::User => "Stopped",
    }
}

/// The user's answer to a permission request.
#[derive(Debug, Clone, Deserialize)]
pub struct ApprovalDecision {
    pub decision: Decision,
    pub reason: Option<String>,
    pub answers: Option<serde_json::Map<String, serde_json::Value>>,
    /// A hub change: allow this kind of change without asking for the rest of the session.
    #[serde(default)]
    pub remember: Option<bool>,
    /// A hub change: the values of its fields, by name.
    #[serde(default)]
    pub values: Option<std::collections::BTreeMap<String, String>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Decision {
    Allow,
    Deny,
}

/// A running turn.
pub trait RunHandle: Send + Sync {
    fn stop(&self, reason: StopReason);
    /// Reply to a permission request. `false`: the request is not pending.
    fn respond(&self, request_id: &str, decision: ApprovalDecision) -> bool;
}

pub type Started = (Arc<dyn RunHandle>, JoinHandle<()>);

/// Start a turn with the session's agent. `Err` — a message for the feed.
pub fn start(kind: &str, turn: Arc<Turn>) -> Result<Started, String> {
    match find(kind) {
        Some(agent) => agent.start(turn),
        None => Err(format!("Agent “{kind}” is not supported anymore — start a new session")),
    }
}

/// The agent CLI to run: the `env` override, else a real install found on PATH (preferred over a
/// lazy mise wrapper, which would install mise's own copy instead of using the user's), else
/// the bare name.
pub fn agent_bin(env: &str, name: &str) -> String {
    let chosen = std::env::var(env).ok().filter(|b| !b.trim().is_empty()).unwrap_or_else(|| name.to_string());
    resolve(&chosen)
}

/// A command name → the real install on PATH (see `agent_bin`); paths and unknown names as is.
pub fn resolve(name: &str) -> String {
    if name.contains('/') {
        return name.to_string();
    }
    match crate::proc::which(name) {
        Some(p) if !crate::proc::is_lazy_wrapper(&p) => p.to_string_lossy().into_owned(),
        _ => name.to_string(),
    }
}

/// Signal a whole process group (agents run in their own group so stop kills the tree).
pub fn kill_group(pid: u32, signal: i32) {
    // SAFETY: kill(2) with a negative pid only sends a signal; no memory is touched
    unsafe {
        libc::kill(-(pid as i32), signal);
    }
}

type SpawnJob = Box<dyn FnOnce() + Send>;

/// The thread every agent process is started from; it lives as long as the hub.
static SPAWNER: std::sync::LazyLock<std::sync::mpsc::Sender<SpawnJob>> = std::sync::LazyLock::new(|| {
    let (tx, rx) = std::sync::mpsc::channel::<SpawnJob>();
    std::thread::Builder::new()
        .name("agent-spawner".into())
        .spawn(move || {
            for job in rx {
                job();
            }
        })
        .expect("agent spawner thread");
    tx
});

/// Start an agent's process. A sandboxed one runs under `bwrap --die-with-parent`, and the
/// kernel reads "parent" as the thread that started it, not the hub: started from a tokio
/// thread, the agent was killed when that thread went (a worker that has run `block_in_place`
/// is let go after 10 s idle). So agents are started from one thread that never exits.
pub fn spawn_child(mut command: tokio::process::Command) -> std::io::Result<tokio::process::Child> {
    let runtime = tokio::runtime::Handle::current();
    let (tx, rx) = std::sync::mpsc::channel();
    let job: SpawnJob = Box::new(move || {
        let _in_runtime = runtime.enter();
        let _ = tx.send(command.spawn());
    });
    SPAWNER.send(job).map_err(|_| std::io::Error::other("the agent spawner thread is gone"))?;
    rx.recv().map_err(|_| std::io::Error::other("the agent spawner thread is gone"))?
}

/// The last lines an agent wrote to stderr (for the notice when it exits on its own).
pub type StderrTail = Arc<Mutex<VecDeque<String>>>;

/// Copy an agent's stderr into the run log, keeping its last 50 lines.
pub fn read_stderr(turn: Arc<Turn>, stderr: tokio::process::ChildStderr) -> (JoinHandle<()>, StderrTail) {
    let tail = StderrTail::default();
    let reader = {
        let tail = tail.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                turn.raw(&format!("[stderr] {}", line.trim_end()));
                let mut t = tail.lock().expect("stderr tail");
                t.push_back(line);
                if t.len() > 50 {
                    t.pop_front();
                }
            }
        })
    };
    (reader, tail)
}

/// The feed's line for an agent that exited on its own: its exit code and the last 15 lines of
/// its stderr.
pub fn exit_notice(label: &str, code: Option<i32>, tail: &StderrTail) -> String {
    let code = code.map(|c| c.to_string()).unwrap_or_else(|| "null".into());
    let joined = tail.lock().expect("stderr tail").iter().cloned().collect::<Vec<_>>().join("\n");
    let all: Vec<&str> = joined.trim().split('\n').collect();
    let t = all[all.len().saturating_sub(15)..].join("\n");
    if t.is_empty() { format!("{label} exited with code {code}") } else { format!("{label} exited with code {code}:\n{t}") }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::time::Duration;

    /// A process that asks to be killed when its parent goes, as `bwrap --die-with-parent` does.
    fn dies_with_parent() -> tokio::process::Command {
        let mut c = tokio::process::Command::new("sleep");
        c.arg("30").kill_on_drop(true);
        // SAFETY: prctl is async-signal-safe; nothing else runs between fork and exec
        unsafe {
            c.pre_exec(|| {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        c
    }

    /// Start the process from a thread that exits right away, then see whether it is still there.
    async fn alive_after_its_thread(spawn: fn(tokio::process::Command) -> std::io::Result<tokio::process::Child>) -> bool {
        let runtime = tokio::runtime::Handle::current();
        let mut child = std::thread::spawn(move || {
            let _in_runtime = runtime.enter();
            spawn(dies_with_parent())
        })
        .join()
        .expect("spawning thread")
        .expect("sleep starts");
        tokio::time::timeout(Duration::from_millis(500), child.wait()).await.is_err()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_agent_outlives_the_thread_its_turn_started_on() {
        // the kernel kills such a process with the thread that started it…
        assert!(!alive_after_its_thread(|mut c| c.spawn()).await);
        // …so agents are started from the hub's own thread
        assert!(alive_after_its_thread(super::spawn_child).await);
    }
}
