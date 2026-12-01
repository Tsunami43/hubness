//! Harness data of the registered agents — a port of `harness.ts`, `agents/kit.ts` and the
//! harness parts of each agent module (`agents/*/index.ts`, `claude/harness.ts`,
//! `claude/models.ts`): the light availability list for pickers, the full per-agent info
//! for the Harness page (versions, update, login, limits, models, default model), provider
//! accounts and default-model settings. Each agent's module here (`claude`, `codex`, `grok`,
//! `opencode`) holds its `agents::Agent` impl.
//!
//! Everything is read from official CLI commands and their local files; tokens are never
//! read. The "latest version" checks go to the npm registry, GitHub releases, pacman or the
//! agent's own updater, cached for an hour.

pub(crate) mod claude;
pub(crate) mod codex;
pub(crate) mod grok;
mod kit;
pub(crate) mod opencode;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::{Path as UrlPath, Query, State};
use axum::routing::{get, post, put};
use futures_util::future::join_all;
use hubness_core::{AccountOpResult, AgentInfo, AgentModelsResponse, AgentsResponse, HarnessOneResponse, HarnessResponse};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::agents::{self, AGENTS};
use crate::db;
use crate::error::{ApiResult, HttpError};
use crate::http::JsonBody;

use kit::*;

/// The agents list with the time it was read.
type AgentsCache = Mutex<Option<(Instant, Vec<AgentInfo>)>>;

/// Harness caches: each harness for a minute, the agents list for a minute.
#[derive(Default, Clone)]
pub struct Caches {
    harness: Arc<Mutex<HashMap<String, (Instant, HarnessOneResponse)>>>,
    agents: Arc<AgentsCache>,
}

impl Caches {
    /// After install, login, logout, update, settings — data is recomputed.
    pub fn invalidate(&self, kind: Option<&str>) {
        match kind {
            Some(k) => {
                self.harness.lock().expect("harness cache").remove(k);
                clear_latest(k);
            }
            None => self.harness.lock().expect("harness cache").clear(),
        }
        *self.agents.lock().expect("agents cache") = None;
    }
}

/// One harness: `{ info, checkedAt }`; `refresh` also re-checks the latest version online.
pub async fn harness_one(s: &AppState, kind: &str, refresh: bool) -> ApiResult<HarnessOneResponse> {
    let agent = agents::get(kind)?;
    let caches = &s.harness;
    if !refresh
        && let Some((at, v)) = caches.harness.lock().expect("harness cache").get(kind)
        && at.elapsed() < Duration::from_secs(60)
    {
        return Ok(v.clone());
    }
    if refresh {
        clear_latest(kind);
        *caches.agents.lock().expect("agents cache") = None;
    }
    let data = HarnessOneResponse { info: agent.harness(s, refresh).await, checked_at: db::now() };
    caches.harness.lock().expect("harness cache").insert(kind.to_string(), (Instant::now(), data.clone()));
    Ok(data)
}

/// Agent availability for selection in the UI (faster than the full harness).
pub async fn agents_list(s: &AppState) -> AgentsResponse {
    let cached = s
        .harness
        .agents
        .lock()
        .expect("agents cache")
        .as_ref()
        .filter(|(at, _)| at.elapsed() < Duration::from_secs(60))
        .map(|(_, v)| v.clone());
    let list = match cached {
        Some(l) => l,
        None => {
            // each check starts a CLI: run them side by side
            let list: Vec<AgentInfo> = join_all(AGENTS.iter().map(|a| async move {
                let st = a.status().await;
                AgentInfo {
                    kind: a.kind().into(),
                    label: a.label().into(),
                    available: st.available,
                    detail: st.detail,
                    version: st.version,
                    signed_in: st.signed_in,
                    model_style: a.model_style(),
                }
            }))
            .await;
            *s.harness.agents.lock().expect("agents cache") = Some((Instant::now(), list.clone()));
            list
        }
    };
    AgentsResponse { agents: list, default_kind: agents::DEFAULT_KIND.into() }
}

// ---------- routes ----------

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/agents", get(agents_route))
        .route("/agents/{kind}/models", get(models_route))
        .route("/harness", get(all_route))
        .route("/harness/agents", get(agents_route))
        .route("/harness/{kind}", get(one_route))
        .route("/harness/{kind}/default-model", put(default_model_route))
        .route("/harness/{kind}/accounts/{provider}/{account}/{op}", post(account_route))
        .route("/harness/{kind}/actions/{action}", post(action_route))
}

#[derive(Deserialize)]
struct RefreshQuery {
    refresh: Option<String>,
}

async fn agents_route(State(s): State<AppState>) -> axum::Json<AgentsResponse> {
    axum::Json(agents_list(&s).await)
}

async fn models_route(State(s): State<AppState>, UrlPath(kind): UrlPath<String>) -> ApiResult<axum::Json<AgentModelsResponse>> {
    Ok(axum::Json(agents::get(&kind)?.models(&s).await))
}

/// All harnesses at once (kept for API clients; the UI reads them per tab).
async fn all_route(State(s): State<AppState>, Query(q): Query<RefreshQuery>) -> ApiResult<axum::Json<HarnessResponse>> {
    let refresh = q.refresh.as_deref() == Some("1");
    let harness = join_all(AGENTS.iter().map(|a| harness_one(&s, a.kind(), refresh)))
        .await
        .into_iter()
        .map(|h| h.map(|h| h.info))
        .collect::<ApiResult<Vec<_>>>()?;
    Ok(axum::Json(HarnessResponse { harness, checked_at: db::now() }))
}

async fn one_route(
    State(s): State<AppState>,
    UrlPath(kind): UrlPath<String>,
    Query(q): Query<RefreshQuery>,
) -> ApiResult<axum::Json<HarnessOneResponse>> {
    Ok(axum::Json(harness_one(&s, &kind, q.refresh.as_deref() == Some("1")).await?))
}

#[derive(Deserialize)]
struct DefaultModelBody {
    model: Option<String>,
}

async fn default_model_route(
    State(s): State<AppState>,
    UrlPath(kind): UrlPath<String>,
    JsonBody(b): JsonBody<DefaultModelBody>,
) -> ApiResult<axum::Json<Value>> {
    let agent = agents::get(&kind)?;
    if b.model.as_ref().is_some_and(|m| m.encode_utf16().count() > 200) {
        return Err(HttpError::bad_request("model: at most 200 characters"));
    }
    let model = b.model.as_deref().map(str::trim).filter(|m| !m.is_empty());
    agent.set_default_model(model)?;
    s.harness.invalidate(Some(&kind));
    Ok(axum::Json(json!({ "ok": true })))
}

/// Run one of the harness's own actions (install, update, login…) as a terminal job. Only
/// actions from the harness's list run — never arbitrary commands.
async fn action_route(
    State(s): State<AppState>,
    UrlPath((kind, id)): UrlPath<(String, String)>,
    crate::http::LenientBody(size): crate::http::LenientBody<crate::runs::TermSize>,
) -> ApiResult<(axum::http::StatusCode, axum::Json<hubness_core::JobInfo>)> {
    let label = agents::get(&kind)?.label();
    size.check()?;
    let info = harness_one(&s, &kind, false).await?;
    let act = info.info.actions.into_iter().find(|x| x.id.as_str() == id).ok_or_else(|| HttpError::not_found("Action is not available"))?;
    if !act.runnable {
        return Err(HttpError::new(403, "This command needs root — run it in a terminal yourself"));
    }
    let caches = s.harness.clone();
    let k = kind.clone();
    let job = crate::terminal::start_job(crate::terminal::JobOpts {
        title: format!("{label} · {id}"),
        command: act.command,
        cols: size.cols,
        rows: size.rows,
        on_exit: Some(Box::new(move |_| caches.invalidate(Some(&k)))),
        ..Default::default()
    });
    Ok((axum::http::StatusCode::CREATED, axum::Json(job)))
}

/// Provider credentials (accountMode: providers): switch / sign out one connection.
async fn account_route(
    State(s): State<AppState>,
    UrlPath((kind, provider, account, op)): UrlPath<(String, String, String, String)>,
) -> ApiResult<axum::Json<AccountOpResult>> {
    let cli = agents::get(&kind)?.accounts_cli().ok_or_else(|| HttpError::not_found("This agent has no provider accounts"))?;
    let valid = |v: &str| (1..=120).contains(&v.len()) && v.chars().all(|c| c.is_ascii_alphanumeric() || "_.:-".contains(c));
    if !valid(&provider) || !valid(&account) {
        return Err(HttpError::bad_request("Bad account id"));
    }
    if op != "switch" && op != "logout" {
        return Err(HttpError::bad_request("op: switch | logout"));
    }
    let (code, output) = run_once(&cli, &["auth", &op, &provider, &account]).await;
    s.harness.invalidate(Some(&kind));
    if code != Some(0) {
        return Err(HttpError::new(500, if output.is_empty() { format!("opencode auth {op} failed") } else { output }));
    }
    Ok(axum::Json(AccountOpResult { ok: true, output }))
}

#[cfg(test)]
mod tests {
    use super::claude::*;
    use super::*;
    use hubness_core::{LimitWindow, VersionStatus};

    #[test]
    fn versions() {
        assert_eq!(parse_version(Some("2.1.332 (Claude Code)")).as_deref(), Some("2.1.332"));
        assert!(cmp_version("1.10.0", "1.9.9").is_gt());
        assert_eq!(version_info(Some("1.0.0"), Some("1.0.1"), "npm", None).status, VersionStatus::UpdateAvailable);
        assert_eq!(version_info(None, None, "—", None).status, VersionStatus::NotInstalled);
    }

    fn window(id: &str, group: Option<&str>, utilization: f64, resets_at: Option<&str>) -> LimitWindow {
        LimitWindow {
            id: id.into(),
            group: group.map(|g| Some(g.to_string())),
            scope: group.map(|_| None),
            utilization,
            resets_at: resets_at.map(String::from),
        }
    }

    #[test]
    fn tiers() {
        assert_eq!(human_tier(Some("default_claude_max_20x")).as_deref(), Some("Max 20x"));
        assert_eq!(human_tier(Some("default_pro_plan")).as_deref(), Some("pro plan"));
    }

    #[test]
    fn limits_merge_prefers_fresher_turn_numbers() {
        let cli = Some((
            vec![window("weekly_all", None, 10.0, None), window("session", Some("session"), 5.0, None)],
            "2026-01-01T00:00:00.000Z".to_string(),
        ));
        let ours = Some((
            vec![window("seven_day", None, 40.0, Some("x")), window("five_hour", None, 7.0, None)],
            "2026-01-02T00:00:00.000Z".to_string(),
        ));
        let (l, at) = merge_limits(cli, ours);
        assert_eq!((l[0].utilization, l[0].resets_at.as_deref()), (40.0, Some("x")));
        assert_eq!((l[1].utilization, l.len()), (7.0, 2), "five_hour updates the session window");
        assert_eq!(at.as_deref(), Some("2026-01-02T00:00:00.000Z"));
        assert_eq!(main_first(vec![window("a", None, 0.0, None), window("seven_day", None, 0.0, None)])[0].id, "seven_day");
        // stored turn windows (no group / scope) read back from kv
        let stored: Vec<LimitWindow> = serde_json::from_value(json!([{ "id": "seven_day", "utilization": 40, "resetsAt": null }])).unwrap();
        assert_eq!(stored[0], window("seven_day", None, 40.0, None));
    }
}
