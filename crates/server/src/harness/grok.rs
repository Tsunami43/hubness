//! Grok CLI: version, sign-in, models.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;
use hubness_core::{
    AccountMode, AgentModelsResponse, ExtensionScope, HarnessActionId as Id, HarnessAuth, HarnessInfo, HarnessProtocol, ModelOption,
};
use serde_json::{Value, json};

use crate::agents::{Agent, AgentStatus, Started, StatePaths, acp};
use crate::environments::config_in;
use crate::extensions::{Layout, McpFormat, McpStore, Rules};
use crate::runtime::Turn;
use crate::{AppState, agents};

use super::kit::*;

pub(super) const GROK: &str = "grok";

pub(super) fn grok_bin() -> String {
    agents::agent_bin("HUBNESS_GROK_BIN", "grok")
}

pub(super) async fn grok_version() -> Option<String> {
    parse_version(run_cli(&grok_bin(), &["--version"], Duration::from_secs(10), &[]).await.as_deref())
}

pub(super) fn grok_logged_in() -> bool {
    grok_home().join("auth.json").exists()
}

/// Models from the CLI's own cache (GROK_HOME/models_cache.json), otherwise those declared in
/// the last session.
pub(super) fn grok_models(s: &AppState) -> Vec<String> {
    let cached: Vec<String> = read_json(&grok_home().join("models_cache.json"))
        .and_then(|d| d["models"].as_object().map(|m| m.keys().cloned().collect()))
        .unwrap_or_default();
    if cached.is_empty() { kv_models(s, GROK) } else { cached }
}

pub(super) async fn grok_harness(s: &AppState) -> HarnessInfo {
    let installed = grok_version().await;
    let logged_in = installed.is_some() && grok_logged_in();
    let latest = if installed.is_some() {
        cached_latest(GROK, "self", || async {
            let out = run_cli(&grok_bin(), &["update", "--check", "--json"], Duration::from_secs(30), &[]).await;
            let v: Value = serde_json::from_str(out.as_deref().unwrap_or("{}")).unwrap_or_else(|_| json!({}));
            parse_version(v["latestVersion"].as_str())
        })
        .await
    } else {
        None
    };
    let b = shq(&grok_bin());
    let update = format!("{b} update");
    let actions = if installed.is_some() {
        vec![act(Id::Update, &update), act(Id::Login, &format!("{b} login --device-auth")), act(Id::Logout, &format!("{b} logout"))]
    } else {
        vec![act(Id::Install, "curl -fsSL https://x.ai/cli/install.sh | bash")]
    };
    let accounts =
        if installed.is_some() { vec![single_account("grok", "grok.com", logged_in.then(|| "session".into()), logged_in)] } else { vec![] };
    let source = if installed.is_some() { "grok installer" } else { "—" };
    HarnessInfo {
        kind: GROK.into(),
        label: "Grok CLI".into(),
        protocol: HarnessProtocol::Acp,
        pinned: false,
        version: version_info(installed.as_deref(), latest.as_deref(), source, installed.as_ref().map(|_| update.as_str())),
        actions,
        accounts,
        auth: Some(HarnessAuth { logged_in, method: logged_in.then(|| "grok.com account".into()), ..Default::default() }),
        account_mode: AccountMode::Single,
        limits: None,
        limits_as_of: None,
        models: grok_models(s).into_iter().map(ModelOption::plain).collect(),
        default_model: None,
        default_model_edit: None,
        usage: None,
    }
}

// ---------- the agent ----------

/// Grok's own folder on the home `h`: GROK_HOME, else <h>/.grok.
fn grok_home_in(h: &Path) -> PathBuf {
    env_dir("GROK_HOME").unwrap_or_else(|| h.join(".grok"))
}

fn grok_home() -> PathBuf {
    grok_home_in(&home())
}

pub(crate) struct Grok;

impl Agent for Grok {
    fn kind(&self) -> &'static str {
        GROK
    }

    fn label(&self) -> &'static str {
        "Grok CLI"
    }

    fn status(&self) -> BoxFuture<'_, AgentStatus> {
        Box::pin(async {
            let v = grok_version().await;
            let signed = grok_logged_in();
            let detail = match &v {
                None => not_found(&grok_bin()),
                Some(v) if signed => format!("CLI {v}"),
                Some(_) => "Not signed in — see Harness".into(),
            };
            AgentStatus { available: v.is_some() && signed, detail, version: v.clone(), signed_in: v.map(|_| signed) }
        })
    }

    fn models<'a>(&'a self, s: &'a AppState) -> BoxFuture<'a, AgentModelsResponse> {
        Box::pin(async move { AgentModelsResponse { models: grok_models(s), options: None } })
    }

    fn harness<'a>(&'a self, s: &'a AppState, _refresh: bool) -> BoxFuture<'a, HarnessInfo> {
        Box::pin(grok_harness(s))
    }

    fn mcp_store(&self) -> McpStore {
        McpStore {
            format: McpFormat::Toml { headers: "headers", project_file: ".grok/config.toml" },
            user_file: grok_home().join("config.toml"),
            transports: ALL_TRANSPORTS,
        }
    }

    fn extensions(&self, project: Option<&Path>) -> Layout {
        let base = grok_home();
        let mut l = Layout::standard(&base, ".grok", project, ["skills", "agents", "commands"]);
        l.rules.push(Rules::new("AGENTS.md", base.join("AGENTS.md"), ExtensionScope::User));
        if let Some(pr) = project {
            l.rules.push(Rules::new("AGENTS.md", pr.join("AGENTS.md"), ExtensionScope::Project));
        }
        l
    }

    fn state_paths(&self, h: &Path, _data_dir: &Path) -> StatePaths {
        let grok = grok_home_in(h);
        // MCP servers, instructions, skills, subagents, commands
        let read_only = config_in(&grok, &["config.toml", "AGENTS.md"], &["skills", "agents", "commands"], &[]);
        StatePaths { writable: vec![grok], read_only }
    }

    fn start(&self, turn: Arc<Turn>) -> Result<Started, String> {
        acp::start(&acp::GROK, turn)
    }
}
