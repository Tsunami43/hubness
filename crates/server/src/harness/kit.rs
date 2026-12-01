//! Shared helpers of the harness modules: running CLIs, versions, the latest-version cache.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use hubness_core::{HarnessAccount, HarnessAction, HarnessActionId, HarnessVersion, McpTransport, VersionStatus};
use serde_json::{Value, json};

use crate::AppState;
use crate::agents::acp::models_key;
use crate::db::kv;
use crate::error::{ApiResult, HttpError};
use crate::proc::{self, Capture};

pub(super) use crate::proc::shq;

/// Run a CLI for a status check: stdout, or `None` when it failed or timed out. A bare name runs
/// the first real install on PATH (a path runs as given); when only a lazy mise wrapper has it,
/// the CLI counts as not installed (running the wrapper would download the tool just to answer).
pub(super) async fn run_cli(cmd: &str, args: &[&str], timeout: Duration, env: &[(String, String)]) -> Option<String> {
    let found = if cmd.contains('/') { None } else { proc::which(cmd) };
    if found.as_deref().is_some_and(proc::is_lazy_wrapper) {
        return None;
    }
    let bin = found.map_or_else(|| cmd.into(), PathBuf::into_os_string);
    let r = proc::exec(bin, args).envs(env.iter().cloned()).timeout(timeout).capture(Capture::Out).run().await;
    r.ok().then_some(r.out)
}

/// Run a command once: exit code and stdout+stderr without ANSI colors (the TS `runOnce`).
pub(super) async fn run_once(cmd: &str, args: &[&str]) -> (Option<i32>, String) {
    let r = proc::exec(cmd, args).timeout(Duration::from_secs(60)).run().await;
    match r.error {
        Some(e) => (None, e),
        None => (r.code, strip_ansi(&format!("{}{}", r.out, r.err)).trim().to_string()),
    }
}

pub(super) fn strip_ansi(s: &str) -> String {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    RE.get_or_init(|| regex::Regex::new(r"\x1b\[[0-9;]*m").expect("valid")).replace_all(s, "").into_owned()
}

pub(crate) fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

/// The first `x.y.z` in the text.
pub(super) fn parse_version(s: Option<&str>) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    RE.get_or_init(|| regex::Regex::new(r"(\d+\.\d+\.\d+)").expect("valid")).captures(s?).map(|c| c[1].to_string())
}

pub(super) fn cmp_version(a: &str, b: &str) -> std::cmp::Ordering {
    let p = |v: &str| v.split('.').map(|x| x.parse::<u64>().unwrap_or(0)).collect::<Vec<_>>();
    let (pa, pb) = (p(a), p(b));
    for i in 0..3 {
        let (x, y) = (pa.get(i).copied().unwrap_or(0), pb.get(i).copied().unwrap_or(0));
        if x != y {
            return x.cmp(&y);
        }
    }
    std::cmp::Ordering::Equal
}

pub(super) fn version_info(installed: Option<&str>, latest: Option<&str>, source: &str, update: Option<&str>) -> HarnessVersion {
    let status = match (installed, latest) {
        (None, _) => VersionStatus::NotInstalled,
        (Some(_), None) => VersionStatus::Unknown,
        (Some(i), Some(l)) if cmp_version(i, l).is_lt() => VersionStatus::UpdateAvailable,
        _ => VersionStatus::UpToDate,
    };
    HarnessVersion {
        installed: installed.map(String::from),
        latest: latest.map(String::from),
        status,
        source: source.to_string(),
        update_command: update.map(String::from),
    }
}

pub(super) fn action(id: HarnessActionId, command: &str, runnable: bool, interactive: bool) -> HarnessAction {
    HarnessAction { id, command: command.to_string(), runnable, interactive }
}

pub(super) fn act(id: HarnessActionId, command: &str) -> HarnessAction {
    action(id, command, true, true)
}

/// The agent's one login as an account row (`accountMode: single`).
pub(super) fn single_account(id: &str, label: &str, detail: Option<String>, logged_in: bool) -> HarnessAccount {
    HarnessAccount { id: id.to_string(), label: label.to_string(), detail, logged_in, active: true, provider: None, provider_name: None }
}

pub(super) fn not_found(bin: &str) -> String {
    format!("Not installed (“{bin}” not found) — see Harness")
}

pub(super) type LatestCache = Mutex<HashMap<String, (Instant, Option<String>)>>;

pub(super) fn latest_cache() -> &'static LatestCache {
    static C: OnceLock<LatestCache> = OnceLock::new();
    C.get_or_init(Default::default)
}

/// Latest versions from the network, per agent kind, cached for an hour (failures too).
pub(super) async fn cached_latest<F: std::future::Future<Output = Option<String>>>(
    kind: &str,
    key: &str,
    fetch: impl FnOnce() -> F,
) -> Option<String> {
    let k = format!("{kind}\0{key}");
    if let Some((at, v)) = latest_cache().lock().expect("latest cache").get(&k)
        && at.elapsed() < Duration::from_secs(3600)
    {
        return v.clone();
    }
    let v = fetch().await;
    latest_cache().lock().expect("latest cache").insert(k, (Instant::now(), v.clone()));
    v
}

/// Forget the cached latest versions of one agent (its refresh, or after an update).
pub(super) fn clear_latest(kind: &str) {
    latest_cache().lock().expect("latest cache").retain(|k, _| !k.starts_with(&format!("{kind}\0")));
}

pub(super) fn http() -> &'static reqwest::Client {
    static C: OnceLock<reqwest::Client> = OnceLock::new();
    C.get_or_init(|| reqwest::Client::builder().timeout(Duration::from_secs(10)).user_agent("hubness").build().expect("http client"))
}

pub(super) async fn npm_latest(pkg: &str) -> Option<String> {
    let res = http().get(format!("https://registry.npmjs.org/{pkg}/latest")).send().await.ok()?;
    if !res.status().is_success() {
        return None;
    }
    let v: Value = res.json().await.ok()?;
    parse_version(v["version"].as_str())
}

/// Full path of a binary found on PATH (a real install, never a lazy mise wrapper), with
/// symlinks resolved.
pub(super) fn resolve_bin(bin: &str) -> Option<PathBuf> {
    let found = if bin.contains('/') { Some(PathBuf::from(bin)).filter(|p| p.is_file()) } else { proc::which(bin) }?;
    if proc::is_lazy_wrapper(&found) {
        return None;
    }
    Some(std::fs::canonicalize(&found).unwrap_or(found))
}

pub(super) use crate::paths::home;

pub(super) fn env_set(k: &str) -> bool {
    std::env::var(k).is_ok_and(|v| !v.is_empty())
}

/// A folder from the environment (an empty value counts as unset).
pub(super) fn env_dir(k: &str) -> Option<PathBuf> {
    std::env::var(k).ok().filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// The transports most agents support.
pub(super) const ALL_TRANSPORTS: &[McpTransport] = &McpTransport::ALL;

/// Models an ACP agent declared in its last session (stored in kv).
pub(super) fn kv_models(s: &AppState, kind: &str) -> Vec<String> {
    s.db().ok().and_then(|db| kv::get::<Vec<String>>(&db, &models_key(kind)).ok().flatten()).unwrap_or_default()
}

pub(super) fn write_json_key(path: &Path, key: &str, value: Option<&str>, init: Option<Value>, label: &str) -> ApiResult<()> {
    let mut cfg = if path.exists() {
        read_json(path)
            .filter(Value::is_object)
            .ok_or_else(|| HttpError::new(409, format!("{label} is not plain JSON — edit it by hand")))?
    } else {
        init.unwrap_or_else(|| json!({}))
    };
    let obj = cfg.as_object_mut().expect("an object");
    match value {
        Some(v) => {
            obj.insert(key.into(), json!(v));
        }
        None => {
            obj.shift_remove(key);
        }
    }
    let real = if path.exists() { std::fs::canonicalize(path)? } else { path.to_path_buf() };
    if let Some(parent) = real.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = real.with_file_name(format!("{}.hub-{}.tmp", crate::paths::basename(&real), std::process::id()));
    std::fs::write(&tmp, serde_json::to_string_pretty(&cfg).expect("json") + "\n")?;
    std::fs::rename(&tmp, &real)?;
    Ok(())
}
