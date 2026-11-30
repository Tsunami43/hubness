//! Agents known to the hub. The core talks to agents only through the `Agent` trait (the TS
//! `AgentModule`) and `RunHandle` (`AgentAdapter`): Claude Code (stream-json) and the ACP
//! agents Codex, OpenCode and Grok. Each agent is one `Agent` impl (in `harness/<kind>.rs`)
//! plus one line in `AGENTS`.

pub mod acp;
pub mod claude;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures_util::future::BoxFuture;
use hubness_core::{AgentConfig, PermissionMode};
use serde::Deserialize;
use serde_json::Value;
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
    fn model_style(&self) -> &'static str {
        "search"
    }
    fn status(&self) -> BoxFuture<'_, AgentStatus>;
    /// `{ models, options? }` for the model picker.
    fn models<'a>(&'a self, s: &'a AppState) -> BoxFuture<'a, Value>;
    /// The full info of the Harness page; `refresh` also re-reads what is cached for hours.
    fn harness<'a>(&'a self, s: &'a AppState, refresh: bool) -> BoxFuture<'a, Value>;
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

/// A lazy command wrapper of mise (Omarchy puts `~/.local/share/mise/command-wrappers` first
/// on PATH): running one makes mise download and install its own copy of the tool.
pub fn is_lazy_wrapper(path: &std::path::Path) -> bool {
    path.to_string_lossy().contains("/mise/command-wrappers/")
}

/// Where `name` is on PATH: the first real binary (lazy mise wrappers skipped), or the wrapper
/// when that is all there is (`Err`), or nothing.
pub fn find_on_path(name: &str) -> Option<Result<std::path::PathBuf, std::path::PathBuf>> {
    find_in(&std::env::var("PATH").ok()?, name)
}

fn find_in(path: &str, name: &str) -> Option<Result<std::path::PathBuf, std::path::PathBuf>> {
    let mut wrapper = None;
    for dir in path.split(':').filter(|d| !d.is_empty()) {
        let p = std::path::Path::new(dir).join(name);
        if !p.is_file() {
            continue;
        }
        if is_lazy_wrapper(&p) {
            wrapper.get_or_insert(p);
        } else {
            return Some(Ok(p));
        }
    }
    wrapper.map(Err)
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
    match find_on_path(name) {
        Some(Ok(p)) => p.to_string_lossy().into_owned(),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn real_installs_win_over_lazy_mise_wrappers() {
        let dir = tempfile::tempdir().unwrap();
        let wrappers = dir.path().join("mise/command-wrappers/bin");
        let local = dir.path().join("bin");
        for d in [&wrappers, &local] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(wrappers.join("tool"), "").unwrap();
        std::fs::write(wrappers.join("only-wrapped"), "").unwrap();
        std::fs::write(local.join("tool"), "").unwrap();
        let path = format!("{}:{}", wrappers.display(), local.display());
        assert_eq!(find_in(&path, "tool"), Some(Ok(local.join("tool"))));
        assert_eq!(find_in(&path, "only-wrapped"), Some(Err(wrappers.join("only-wrapped"))));
        assert_eq!(find_in(&path, "missing"), None);
    }
}
