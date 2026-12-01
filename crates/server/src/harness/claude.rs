//! Claude Code: version, sign-in, models (the CLI's /model list), limits, default model.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use futures_util::future::BoxFuture;
use hubness_core::{
    AccountMode, AgentModelsResponse, ExtensionScope, HarnessActionId as Id, HarnessAuth, HarnessInfo, HarnessProtocol, LimitWindow,
    ModelOption, ModelStyle, PluginInfo,
};
use serde_json::{Value, json};
use tokio::io::{AsyncWriteExt, BufReader};

use crate::agents::{Agent, AgentStatus, Started, StatePaths};
use crate::db::kv;
use crate::error::{ApiResult, HttpError};
use crate::extensions::{Layout, McpFormat, McpStore, Rules};
use crate::runtime::Turn;
use crate::{AppState, agents};

use super::kit::*;

pub(crate) const CLAUDE: &str = "claude-code";

pub(super) fn claude_bin() -> String {
    agents::claude::claude_bin()
}

pub(super) fn claude_json() -> PathBuf {
    home().join(".claude.json")
}

pub(super) fn claude_settings() -> PathBuf {
    home().join(".claude").join("settings.json")
}

pub(super) async fn claude_version() -> Option<String> {
    run_cli(&claude_bin(), &["--version"], Duration::from_secs(10), &[]).await.map(|v| v.trim().to_string())
}

/// Cheap check for pickers: the CLI keeps the signed-in account in ~/.claude.json.
pub(super) fn claude_signed_in() -> bool {
    read_json(&claude_json()).is_some_and(|j| j.get("oauthAccount").is_some_and(|o| !o.is_null() && o != &json!(false)))
        || env_set("ANTHROPIC_API_KEY")
}

pub(super) const MODELS_KEY: &str = "claude.models";
pub(super) const MODELS_TTL: Duration = Duration::from_secs(6 * 3600);

pub(super) fn fallback_models() -> Vec<ModelOption> {
    [("opus", "Opus"), ("sonnet", "Sonnet"), ("haiku", "Haiku")]
        .into_iter()
        .map(|(id, label)| ModelOption { id: id.into(), label: label.into(), description: None, resolved: None })
        .collect()
}

/// Models as the CLI lists them (the /model picker): the `initialize` control request of
/// stream-json mode returns `models`. No prompt is sent, so no tokens are spent.
pub(super) async fn read_claude_models() -> Option<Vec<ModelOption>> {
    let mut child = tokio::process::Command::new(claude_bin())
        .args(["-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose"])
        .current_dir(std::env::temp_dir())
        .env_clear()
        .envs(crate::config::child_env())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .ok()?;
    let mut stdin = child.stdin.take()?;
    let req = json!({ "type": "control_request", "request_id": "hub-models", "request": { "subtype": "initialize" } });
    stdin.write_all(format!("{req}\n").as_bytes()).await.ok()?;
    let stdout = child.stdout.take()?;
    let read = async move {
        use tokio::io::AsyncBufReadExt;
        let mut lines = BufReader::new(stdout).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let Ok(j) = serde_json::from_str::<Value>(&line) else { continue };
            if j["type"] != "control_response" {
                continue;
            }
            let r = if j["response"]["response"].is_object() { &j["response"]["response"] } else { &j["response"] };
            let models = r["models"].as_array()?;
            return Some(
                models
                    .iter()
                    .filter_map(|m| {
                        let id = m["value"].as_str()?.to_string();
                        let s = |k: &str| m[k].as_str().filter(|v| !v.is_empty()).map(String::from);
                        Some(ModelOption {
                            label: s("displayName").unwrap_or_else(|| id.clone()),
                            id,
                            description: s("description"),
                            resolved: s("resolvedModel"),
                        })
                    })
                    .collect(),
            );
        }
        None
    };
    let result = tokio::time::timeout(Duration::from_secs(30), read).await.ok().flatten();
    drop(stdin);
    let _ = child.kill().await;
    result
}

/// Models offered by the installed Claude Code (cached 6 hours; refresh re-reads).
pub(super) async fn claude_model_list(s: &AppState, refresh: bool) -> Vec<ModelOption> {
    let saved = s.db().ok().and_then(|db| kv_with_time::<Vec<ModelOption>>(&db, MODELS_KEY));
    if !refresh
        && let Some((v, at)) = &saved
        && fresh(at, MODELS_TTL)
    {
        return v.clone();
    }
    match read_claude_models().await.filter(|l| !l.is_empty()) {
        Some(list) => {
            if let Ok(db) = s.db() {
                let _ = kv::set(&db, MODELS_KEY, &list);
            }
            list
        }
        None => saved.map(|(v, _)| v).unwrap_or_else(fallback_models),
    }
}

/// A kv value with the time it was written (`None` when missing or not of type `T`).
pub(super) fn kv_with_time<T: serde::de::DeserializeOwned>(db: &rusqlite::Connection, key: &str) -> Option<(T, String)> {
    db.query_row("SELECT value, updated_at FROM kv WHERE key = ?", [key], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .ok()
        .and_then(|(v, t)| serde_json::from_str(&v).ok().map(|v| (v, t)))
}

pub(super) fn fresh(iso: &str, ttl: Duration) -> bool {
    iso.parse::<jiff::Timestamp>().is_ok_and(|t| (jiff::Timestamp::now().as_millisecond() - t.as_millisecond()) < ttl.as_millis() as i64)
}

pub(super) fn human_tier(tier: Option<&str>) -> Option<String> {
    let tier = tier.filter(|t| !t.is_empty())?;
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    if let Some(c) = RE.get_or_init(|| regex::Regex::new(r"max_(\d+x)").expect("valid")).captures(tier) {
        return Some(format!("Max {}", &c[1]));
    }
    Some(tier.strip_prefix("default_").unwrap_or(tier).replace('_', " "))
}

pub(super) async fn claude_auth() -> Option<HarnessAuth> {
    let out = run_cli(&claude_bin(), &["auth", "status"], Duration::from_secs(20), &[]).await?;
    let st: Value = serde_json::from_str(&out).unwrap_or_else(|_| json!({}));
    let oa = read_json(&claude_json()).map(|j| j["oauthAccount"].clone()).filter(Value::is_object).unwrap_or_else(|| json!({}));
    let s = |v: &Value| v.as_str().map(String::from);
    let sub = s(&st["subscriptionType"]);
    let plan = human_tier(oa["userRateLimitTier"].as_str().or(oa["organizationRateLimitTier"].as_str())).or_else(|| {
        sub.map(|v| {
            let mut c = v.chars();
            c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
        })
    });
    // Claude Code reports every detail: unknown ones are null, never left out
    Some(HarnessAuth {
        logged_in: st["loggedIn"].as_bool().unwrap_or(false),
        method: st["authMethod"].as_str().filter(|m| !m.is_empty() && *m != "none").map(String::from),
        plan: Some(plan),
        plan_detail: Some(s(&oa["planDisplayName"])),
        email: Some(s(&st["email"]).or_else(|| s(&oa["emailAddress"]))),
        org: Some(s(&st["orgName"]).or_else(|| s(&oa["organizationName"]))),
        expires_at: Some(s(&st["loginExpiresAt"])),
        extra_usage: Some(oa["hasExtraUsageEnabled"].as_bool()),
    })
}

/// A reset time as the CLI wrote it (a string; anything else but null as its JSON text).
fn resets_at(v: Option<&Value>) -> Option<String> {
    match v? {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        other => Some(other.to_string()),
    }
}

/// Limits from the CLI's own cache (.claude.json → cachedUsageUtilization), what /usage shows.
pub(super) fn cli_cached_limits(claude_json: Option<&Value>) -> Option<(Vec<LimitWindow>, String)> {
    let c = &claude_json?["cachedUsageUtilization"];
    let u = c.get("utilization").filter(|u| u.is_object())?;
    let mut limits: Vec<LimitWindow> = u["limits"]
        .as_array()
        .map(|ls| {
            ls.iter()
                .filter(|l| l["percent"].is_number() && l["kind"].is_string())
                .map(|l| {
                    let sc = &l["scope"];
                    let scope = sc["model"]["display_name"]
                        .as_str()
                        .or(sc["surface"]["display_name"].as_str())
                        .or(sc["surface"].as_str())
                        .map(String::from);
                    let kind = l["kind"].as_str().unwrap_or_default();
                    let id = match &scope {
                        Some(s) => format!("{kind}:{s}"),
                        None => kind.to_string(),
                    };
                    LimitWindow {
                        id,
                        group: Some(l["group"].as_str().map(String::from)),
                        scope: Some(scope),
                        utilization: l["percent"].as_f64().unwrap_or(0.0).round(),
                        resets_at: resets_at(l.get("resets_at")),
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    if limits.is_empty() {
        limits = ["five_hour", "seven_day", "seven_day_opus", "seven_day_sonnet"]
            .iter()
            .filter(|id| u[**id]["utilization"].is_number())
            .map(|id| LimitWindow {
                id: id.to_string(),
                group: None,
                scope: None,
                utilization: u[*id]["utilization"].as_f64().unwrap_or(0.0).round(),
                resets_at: resets_at(u[*id].get("resets_at")),
            })
            .collect();
    }
    let at = crate::db::iso(jiff::Timestamp::from_millisecond(c["fetchedAtMs"].as_i64().unwrap_or(0)).ok()?);
    (!limits.is_empty()).then_some((limits, at))
}

/// Our rate_limit_event windows → the CLI limit they update.
pub(super) fn window_matches(ours: &str, l: &LimitWindow) -> Option<bool> {
    let group = l.group.as_ref().and_then(|g| g.as_deref());
    let scope = l.scope.as_ref().and_then(|s| s.as_deref());
    match ours {
        "seven_day" => Some(l.id == "seven_day" || l.id == "weekly_all"),
        "five_hour" => Some(l.id == "five_hour" || (group == Some("session") && scope.is_none_or(str::is_empty))),
        _ => None,
    }
}

/// The CLI list (all windows) with fresher numbers from our own turns where they match.
pub(super) fn merge_limits(
    cli: Option<(Vec<LimitWindow>, String)>,
    ours: Option<(Vec<LimitWindow>, String)>,
) -> (Vec<LimitWindow>, Option<String>) {
    let Some((cli_list, cli_at)) = cli else {
        return match ours {
            Some((l, t)) => (l, Some(t)),
            None => (vec![], None),
        };
    };
    let Some((ours_list, ours_at)) = ours.filter(|(_, t)| *t > cli_at) else { return (cli_list, Some(cli_at)) };
    let mut limits: Vec<LimitWindow> = cli_list
        .iter()
        .map(|l| {
            let mut m = l.clone();
            if let Some(w) = ours_list.iter().find(|o| window_matches(&o.id, l) == Some(true)) {
                m.utilization = w.utilization;
                if w.resets_at.is_some() {
                    m.resets_at = w.resets_at.clone();
                }
            }
            m
        })
        .collect();
    // a window we saw that the CLI cache doesn't have yet
    for o in &ours_list {
        if !cli_list.iter().any(|l| window_matches(&o.id, l).unwrap_or(l.id == o.id)) {
            limits.push(o.clone());
        }
    }
    (limits, Some(ours_at))
}

/// The headline limit goes first: the UI shows the first one in the stats row.
pub(super) fn main_first(mut limits: Vec<LimitWindow>) -> Vec<LimitWindow> {
    if let Some(i) = limits.iter().position(|w| w.id == "weekly_all" || w.id == "seven_day")
        && i > 0
    {
        let w = limits.remove(i);
        limits.insert(0, w);
    }
    limits
}

pub(super) fn claude_default_model() -> Option<String> {
    read_json(&claude_settings()).and_then(|j| j["model"].as_str().filter(|m| !m.is_empty()).map(String::from))
}

/// Set / clear `model` in ~/.claude/settings.json; the rest of the file is untouched. Written
/// atomically through the real path (a symlinked settings.json stays a symlink).
pub(super) fn set_claude_default_model(model: Option<&str>) -> ApiResult<()> {
    if let Some(m) = model
        && !(m.len() <= 100 && !m.is_empty() && m.chars().all(|c| c.is_ascii_alphanumeric() || "_.:[]-".contains(c)))
    {
        return Err(HttpError::bad_request("Bad model id"));
    }
    write_json_key(&claude_settings(), "model", model, None, "settings.json")
}

/// Update command by install method: the binary's npm prefix or its own updater.
pub(super) fn claude_update_command(real: Option<&Path>) -> String {
    let real = real.map(crate::paths::to_string).unwrap_or_default();
    match real.find("/lib/node_modules/@anthropic-ai/claude-code/") {
        Some(i) => format!("npm install -g --prefix {} @anthropic-ai/claude-code@latest", shq(&real[..i])),
        None => format!("{} update", shq(&claude_bin())),
    }
}

pub(super) async fn claude_harness(s: &AppState, refresh: bool) -> HarnessInfo {
    let bin = claude_bin();
    let installed = parse_version(run_cli(&bin, &["--version"], Duration::from_secs(20), &[]).await.as_deref());
    let real = resolve_bin(&bin);
    let latest = cached_latest(CLAUDE, "npm", || npm_latest("@anthropic-ai/claude-code")).await;
    let real_s = real.as_deref().map(crate::paths::to_string);
    let npm_prefix = real_s.as_deref().and_then(|r| r.find("/lib/node_modules/").map(|i| r[..i].to_string()));
    let update = claude_update_command(real.as_deref());
    let source = npm_prefix.map(|p| format!("npm ({p})")).unwrap_or_else(|| "native installer".into());
    let version = version_info(installed.as_deref(), latest.as_deref(), &source, Some(&update));
    let b = shq(&bin);
    let actions = if installed.is_some() {
        vec![
            act(Id::Update, &update),
            act(Id::Login, &format!("{b} auth login")),
            act(Id::LoginConsole, &format!("{b} auth login --console")),
            act(Id::Logout, &format!("{b} auth logout")),
        ]
    } else {
        vec![act(Id::Install, "npm install -g @anthropic-ai/claude-code@latest")]
    };
    let auth = if installed.is_some() { claude_auth().await } else { None };
    let accounts = if installed.is_some() {
        let email = auth.as_ref().and_then(|a| a.email.clone().flatten());
        vec![single_account("default", "claude.ai", email, auth.as_ref().is_some_and(|a| a.logged_in))]
    } else {
        vec![]
    };
    let ours = s.db().ok().and_then(|db| kv_with_time(&db, "claude.limits"));
    let (limits, as_of) = merge_limits(cli_cached_limits(read_json(&claude_json()).as_ref()), ours);
    let models = if installed.is_some() { claude_model_list(s, refresh).await } else { vec![] };
    HarnessInfo {
        kind: CLAUDE.into(),
        label: "Claude Code".into(),
        protocol: HarnessProtocol::Cli,
        pinned: false,
        version,
        actions,
        accounts,
        auth,
        account_mode: AccountMode::Single,
        limits: Some(main_first(limits)),
        limits_as_of: as_of,
        models,
        default_model: claude_default_model(),
        default_model_edit: Some(ModelStyle::Options),
        usage: None,
    }
}

// ---------- the agent ----------

/// The config folder: CLAUDE_CONFIG_DIR, else ~/.claude.
fn config_dir() -> PathBuf {
    env_dir("CLAUDE_CONFIG_DIR").unwrap_or_else(|| home().join(".claude"))
}

/// .claude.json (MCP servers): in CLAUDE_CONFIG_DIR when set, else in the home folder.
fn mcp_file() -> PathBuf {
    match env_dir("CLAUDE_CONFIG_DIR") {
        Some(d) => d.join(".claude.json"),
        None => home().join(".claude.json"),
    }
}

/// What Claude Code writes while it works (transcripts, todos, login refresh…) — writable in the
/// sandbox; the rest of its config folder (settings with hooks and the scripts they run, plugins,
/// skills) and ~/.claude.json (MCP servers) stay read-only.
const RUNTIME_DIRS: [&str; 17] = [
    "projects",
    "sessions",
    "session-env",
    "todos",
    "tasks",
    "plans",
    "shell-snapshots",
    "file-history",
    "statsig",
    "telemetry",
    "debug",
    "logs",
    "ide",
    "cache",
    "paste-cache",
    "image-cache",
    "backups",
];
const RUNTIME_FILES: [&str; 3] = [".credentials.json", "history.jsonl", "stats-cache.json"];

pub(crate) struct ClaudeCode;

impl Agent for ClaudeCode {
    fn kind(&self) -> &'static str {
        CLAUDE
    }

    fn label(&self) -> &'static str {
        "Claude Code"
    }

    fn model_style(&self) -> ModelStyle {
        ModelStyle::Options
    }

    fn status(&self) -> BoxFuture<'_, AgentStatus> {
        Box::pin(async {
            let v = claude_version().await;
            let detail = v.as_ref().map(|v| format!("CLI {v}")).unwrap_or_else(|| not_found(&claude_bin()));
            AgentStatus {
                available: v.is_some(),
                detail,
                version: parse_version(v.as_deref()),
                signed_in: v.as_ref().map(|_| claude_signed_in()),
            }
        })
    }

    fn models<'a>(&'a self, s: &'a AppState) -> BoxFuture<'a, AgentModelsResponse> {
        Box::pin(async move {
            // the list the CLI shows in /model; "default" = no --model, so it isn't offered as a choice
            let options: Vec<ModelOption> = claude_model_list(s, false).await.into_iter().filter(|m| m.id != "default").collect();
            AgentModelsResponse { models: options.iter().map(|m| m.id.clone()).collect(), options: Some(options) }
        })
    }

    fn harness<'a>(&'a self, s: &'a AppState, refresh: bool) -> BoxFuture<'a, HarnessInfo> {
        Box::pin(claude_harness(s, refresh))
    }

    fn set_default_model(&self, model: Option<&str>) -> ApiResult<()> {
        set_claude_default_model(model)
    }

    fn mcp_store(&self) -> McpStore {
        McpStore { format: McpFormat::Claude, user_file: mcp_file(), transports: ALL_TRANSPORTS }
    }

    fn extensions(&self, project: Option<&Path>) -> Layout {
        let base = config_dir();
        let mut l = Layout::standard(&base, ".claude", project, ["skills", "agents", "commands"]);
        l.plugins_how_to = Some("claude plugin marketplace add <owner/repo>\nclaude plugin install <plugin>@<marketplace>");
        l.rules.push(Rules::new("CLAUDE.md", base.join("CLAUDE.md"), ExtensionScope::User));
        if let Some(pr) = project {
            l.rules.push(Rules::new("CLAUDE.md", pr.join("CLAUDE.md"), ExtensionScope::Project));
            l.rules.push(Rules::new("CLAUDE.local.md", pr.join("CLAUDE.local.md"), ExtensionScope::Project));
        }
        // installed plugins (plugins/installed_plugins.json, v1 or v2) and their skills
        let enabled = read_json(&base.join("settings.json")).map(|s| s["enabledPlugins"].clone()).unwrap_or(Value::Null);
        if let Some(installed) = read_json(&base.join("plugins").join("installed_plugins.json"))
            .and_then(|j| j.get("plugins").and_then(Value::as_object).cloned())
        {
            for (id, v) in installed {
                let rec = if v.is_array() { v[0].clone() } else { v };
                let Some(install) = rec["installPath"].as_str() else { continue };
                l.plugins.push(PluginInfo {
                    enabled: enabled[&id] == true,
                    name: id,
                    version: rec["version"].as_str().map(String::from),
                    path: install.to_string(),
                    scope: ExtensionScope::Plugin,
                });
                l.skills.push((PathBuf::from(install).join("skills"), ExtensionScope::Plugin));
            }
        }
        l
    }

    fn state_paths(&self, h: &Path, data_dir: &Path) -> StatePaths {
        let mut p = StatePaths::default();
        // legacy CLAUDE_CONFIG_DIR profiles live in the hub data
        let profiles = data_dir.join("claude-profiles");
        let mut dirs = vec![h.join(".claude")];
        dirs.extend(std::fs::read_dir(&profiles).into_iter().flatten().flatten().map(|e| e.path()));
        for dir in dirs.into_iter().filter(|d| d.exists()) {
            // a folder missing under a read-only one can't be created inside the sandbox
            for d in RUNTIME_DIRS {
                let _ = std::fs::create_dir_all(dir.join(d));
            }
            p.writable.extend(RUNTIME_DIRS.iter().chain(&RUNTIME_FILES).map(|e| dir.join(e)));
        }
        p.read_only.extend([h.join(".claude"), h.join(".claude.json"), profiles]);
        p
    }

    fn start(&self, turn: Arc<Turn>) -> Result<Started, String> {
        agents::claude::start(turn)
    }
}
