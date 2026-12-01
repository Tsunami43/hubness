//! What each agent is extended with (the Harness page, as `mcp-servers.ts`, `extensions.ts`
//! and the agents' `extensions.ts` modules in TS): MCP servers in the agents' own config
//! files — the matrix "server × agent", adding, connecting, disconnecting and deleting them
//! in the user configs — and the skills, rules files, subagents, commands and plugins the
//! agents read from their folders. Config edits keep everything else in the file, are atomic,
//! keep a one-time `<file>.hubness.bak` and never touch a file that doesn't parse.

mod catalog;
pub(crate) use catalog::{catalog_lookup, mcp_catalog};
mod items;
mod mcp;
mod skills;

use std::path::{Path, PathBuf};

use axum::Router;
use axum::extract::{Path as UrlPath, Query, State};
use axum::routing::{delete, get, post, put};
use hubness_core::{
    HarnessExtensions, HarnessExtensionsAll, McpCatalogResponse, McpResponse, RulesFileContent, SkillContent, SkillImportPreview,
    SkillsResponse,
};
use serde::Deserialize;
use serde_json::{Map, Value};
use toml_edit::DocumentMut;

use crate::AppState;
use crate::agents::{self, AGENTS};
use crate::db::projects;
use crate::error::{ApiResult, HttpError};
use crate::http::JsonBody;

use items::*;
use mcp::*;

pub(crate) use items::{Layout, Rules, cut};
pub(crate) use mcp::{McpFormat, McpStore};

/// The hub's own server: attached to every hub session by the hub itself.
const BUILTIN_MCP: &str = "hub";

pub(crate) fn p(path: &Path) -> String {
    crate::paths::to_string(path)
}

// ---------- config files ----------

const MAX_CONFIG: u64 = 16 * 1024 * 1024;

fn unreadable(file: &Path, what: &str) -> HttpError {
    HttpError::new(409, format!("{} is not valid {what} — fix it or edit it by hand; the hub left it untouched", p(file)))
}

fn read_text(file: &Path) -> ApiResult<Option<String>> {
    if !file.exists() {
        return Ok(None);
    }
    if std::fs::metadata(file)?.len() > MAX_CONFIG {
        return Err(HttpError::new(409, format!("{} is too large to edit", p(file))));
    }
    Ok(Some(std::fs::read_to_string(file).map_err(|_| unreadable(file, "UTF-8 text"))?))
}

/// Atomic write through the real path (a symlink stays a symlink), keeping the file mode;
/// with `backup`, the first write keeps a copy of the original as `<file>.hubness.bak`.
fn write_config(file: &Path, text: &str, backup: bool) -> ApiResult<()> {
    use std::os::unix::fs::PermissionsExt;
    let exists = file.exists();
    let real = if exists { std::fs::canonicalize(file)? } else { file.to_path_buf() };
    if let Some(parent) = real.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut mode = 0o644;
    if exists {
        mode = std::fs::metadata(&real)?.permissions().mode() & 0o777;
        let bak = PathBuf::from(format!("{}.hubness.bak", p(file)));
        if backup && !bak.exists() {
            std::fs::copy(&real, &bak)?;
        }
    }
    let tmp = PathBuf::from(format!("{}.hubness-{}.tmp", p(&real), std::process::id()));
    // born with the file's mode: a config with secrets (0600) is never readable by others, not
    // even for the moment before a chmod; a stale temp file of a crashed write is not reused
    let _ = std::fs::remove_file(&tmp);
    let written = (|| {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(mode).open(&tmp)?;
        f.write_all(text.as_bytes())?;
        // the umask may have taken bits off the mode asked for
        f.set_permissions(std::fs::Permissions::from_mode(mode))?;
        drop(f);
        std::fs::rename(&tmp, &real)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    Ok(written?)
}

fn read_json_file(file: &Path) -> ApiResult<Option<Map<String, Value>>> {
    let Some(text) = read_text(file)? else { return Ok(None) };
    match serde_json::from_str::<Value>(&text) {
        Ok(Value::Object(m)) => Ok(Some(m)),
        _ => Err(unreadable(file, "JSON")),
    }
}

fn write_json_file(file: &Path, cfg: &Map<String, Value>) -> ApiResult<()> {
    write_config(file, &(serde_json::to_string_pretty(cfg).expect("json") + "\n"), true)
}

fn read_toml_file(file: &Path) -> ApiResult<Option<DocumentMut>> {
    let Some(text) = read_text(file)? else { return Ok(None) };
    text.parse::<DocumentMut>().map(Some).map_err(|_| unreadable(file, "TOML"))
}

// ---------- routes ----------

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/harness/mcp", get(mcp_get).post(mcp_post))
        .route("/harness/mcp/catalog", get(catalog_get))
        .route("/harness/extensions", get(extensions_all))
        .route("/harness/skills", get(skills_get).post(skills_post))
        .route("/harness/skills/import/preview", post(skills_preview))
        .route("/harness/skills/import", post(skills_import))
        .route("/harness/skills/{name}", get(skill_get).delete(skill_delete_route))
        .route("/harness/skills/{name}/agents/{kind}", put(skill_connect_route).delete(skill_disconnect_route))
        .route("/harness/mcp/{name}", delete(mcp_delete_route))
        .route("/harness/mcp/{name}/agents/{kind}", put(mcp_connect_route).delete(mcp_disconnect_route))
        .route("/harness/{kind}/extensions", get(extensions_route))
        .route("/harness/{kind}/rules", get(rules_get).put(rules_put))
        .route("/harness/subagents", post(subagents_post))
        .route("/harness/commands", post(commands_post))
        .route("/harness/{kind}/file", get(file_get).put(file_put).delete(file_delete))
}

#[derive(Deserialize)]
struct ExtQuery {
    project: Option<String>,
    path: Option<String>,
    q: Option<String>,
    cursor: Option<String>,
    agent: Option<String>,
}

/// The folder of `?project=<id>` (None without one).
fn project_dir(s: &AppState, q: &ExtQuery) -> ApiResult<Option<PathBuf>> {
    let Some(id) = q.project.as_deref().filter(|id| !id.is_empty()) else { return Ok(None) };
    let db = s.db()?;
    let p = projects::get(&db, id)?.ok_or_else(|| HttpError::not_found("Project not found"))?;
    Ok(Some(PathBuf::from(p.path)))
}

async fn mcp_get(State(s): State<AppState>, Query(q): Query<ExtQuery>) -> ApiResult<axum::Json<McpResponse>> {
    let dir = project_dir(&s, &q)?;
    Ok(axum::Json(mcp_matrix(dir.as_deref())))
}

async fn mcp_post(
    State(s): State<AppState>,
    Query(q): Query<ExtQuery>,
    JsonBody(b): JsonBody<McpBody>,
) -> ApiResult<axum::Json<McpResponse>> {
    let dir = project_dir(&s, &q)?;
    Ok(axum::Json(mcp_add(b, dir.as_deref())?))
}

async fn mcp_connect_route(
    State(s): State<AppState>,
    UrlPath((name, kind)): UrlPath<(String, String)>,
    Query(q): Query<ExtQuery>,
) -> ApiResult<axum::Json<McpResponse>> {
    let dir = project_dir(&s, &q)?;
    Ok(axum::Json(mcp_connect(&name, &kind, dir.as_deref())?))
}

async fn mcp_disconnect_route(
    State(s): State<AppState>,
    UrlPath((name, kind)): UrlPath<(String, String)>,
    Query(q): Query<ExtQuery>,
) -> ApiResult<axum::Json<McpResponse>> {
    let dir = project_dir(&s, &q)?;
    Ok(axum::Json(mcp_disconnect(&name, &kind, dir.as_deref())?))
}

async fn mcp_delete_route(
    State(s): State<AppState>,
    UrlPath(name): UrlPath<String>,
    Query(q): Query<ExtQuery>,
) -> ApiResult<axum::Json<McpResponse>> {
    let dir = project_dir(&s, &q)?;
    Ok(axum::Json(mcp_delete(&name, dir.as_deref())?))
}

async fn catalog_get(Query(q): Query<ExtQuery>) -> ApiResult<axum::Json<McpCatalogResponse>> {
    Ok(axum::Json(catalog::mcp_catalog(q.q.as_deref(), q.cursor.as_deref()).await?))
}

/// Every agent's extensions at once (the cross-agent Rules / Subagents / Commands / Plugins pages).
fn extensions_all_of(project: Option<&Path>) -> HarnessExtensionsAll {
    HarnessExtensionsAll { agents: AGENTS.iter().map(|a| extensions_of(*a, project)).collect() }
}

async fn extensions_all(State(s): State<AppState>, Query(q): Query<ExtQuery>) -> ApiResult<axum::Json<HarnessExtensionsAll>> {
    let dir = project_dir(&s, &q)?;
    Ok(axum::Json(extensions_all_of(dir.as_deref())))
}

// ---------- new subagents and commands, edits ----------

async fn subagents_post(
    State(s): State<AppState>,
    Query(q): Query<ExtQuery>,
    JsonBody(b): JsonBody<ItemBody>,
) -> ApiResult<axum::Json<HarnessExtensionsAll>> {
    let dir = project_dir(&s, &q)?;
    create_item(&s.config().data_dir, ItemKind::Agents, b, dir.as_deref())?;
    Ok(axum::Json(extensions_all_of(dir.as_deref())))
}

async fn commands_post(
    State(s): State<AppState>,
    Query(q): Query<ExtQuery>,
    JsonBody(b): JsonBody<ItemBody>,
) -> ApiResult<axum::Json<HarnessExtensionsAll>> {
    let dir = project_dir(&s, &q)?;
    create_item(&s.config().data_dir, ItemKind::Commands, b, dir.as_deref())?;
    Ok(axum::Json(extensions_all_of(dir.as_deref())))
}

/// A subagent or command file saved in place.
async fn file_put(
    State(s): State<AppState>,
    UrlPath(kind): UrlPath<String>,
    Query(q): Query<ExtQuery>,
    JsonBody(b): JsonBody<RulesBody>,
) -> ApiResult<axum::Json<RulesFileContent>> {
    let agent = agents::get(&kind)?;
    let dir = project_dir(&s, &q)?;
    let path = writable_item(agent, dir.as_deref(), q.path.as_deref())?;
    if b.content.len() as u64 > MAX_RULES {
        return Err(HttpError::new(413, "content: at most 1 MB"));
    }
    write_config(&path, &b.content, false)?;
    Ok(axum::Json(RulesFileContent { path: p(&path), exists: true, content: b.content }))
}

/// A subagent or command file moved into the hub trash.
async fn file_delete(
    State(s): State<AppState>,
    UrlPath(kind): UrlPath<String>,
    Query(q): Query<ExtQuery>,
) -> ApiResult<axum::Json<HarnessExtensionsAll>> {
    let agent = agents::get(&kind)?;
    let dir = project_dir(&s, &q)?;
    delete_item(&s.config().data_dir, agent, dir.as_deref(), q.path.as_deref())?;
    Ok(axum::Json(extensions_all_of(dir.as_deref())))
}

// ---------- skills across the agents ----------

async fn skills_get(State(s): State<AppState>, Query(q): Query<ExtQuery>) -> ApiResult<axum::Json<SkillsResponse>> {
    let dir = project_dir(&s, &q)?;
    Ok(axum::Json(skills::skills_matrix(dir.as_deref())))
}

async fn skills_post(
    State(s): State<AppState>,
    Query(q): Query<ExtQuery>,
    JsonBody(b): JsonBody<skills::SkillBody>,
) -> ApiResult<axum::Json<SkillsResponse>> {
    let dir = project_dir(&s, &q)?;
    Ok(axum::Json(skills::skill_create(&s.config().data_dir, b, dir.as_deref())?))
}

#[derive(Deserialize)]
struct PreviewBody {
    url: String,
}

async fn skills_preview(State(s): State<AppState>, JsonBody(b): JsonBody<PreviewBody>) -> ApiResult<axum::Json<SkillImportPreview>> {
    Ok(axum::Json(skills::skill_import_preview(&s.config().data_dir, &b.url).await?))
}

async fn skills_import(
    State(s): State<AppState>,
    Query(q): Query<ExtQuery>,
    JsonBody(b): JsonBody<skills::ImportBody>,
) -> ApiResult<axum::Json<SkillsResponse>> {
    let dir = project_dir(&s, &q)?;
    Ok(axum::Json(skills::skill_import(&s.config().data_dir, b, dir.as_deref())?))
}

async fn skill_get(
    State(s): State<AppState>,
    UrlPath(name): UrlPath<String>,
    Query(q): Query<ExtQuery>,
) -> ApiResult<axum::Json<SkillContent>> {
    let dir = project_dir(&s, &q)?;
    Ok(axum::Json(skills::skill_content(&name, q.agent.as_deref(), dir.as_deref())?))
}

async fn skill_delete_route(
    State(s): State<AppState>,
    UrlPath(name): UrlPath<String>,
    Query(q): Query<ExtQuery>,
) -> ApiResult<axum::Json<SkillsResponse>> {
    let dir = project_dir(&s, &q)?;
    Ok(axum::Json(skills::skill_delete(&s.config().data_dir, &name, dir.as_deref())?))
}

async fn skill_connect_route(
    State(s): State<AppState>,
    UrlPath((name, kind)): UrlPath<(String, String)>,
    Query(q): Query<ExtQuery>,
) -> ApiResult<axum::Json<SkillsResponse>> {
    let dir = project_dir(&s, &q)?;
    Ok(axum::Json(skills::skill_connect(&name, &kind, dir.as_deref())?))
}

async fn skill_disconnect_route(
    State(s): State<AppState>,
    UrlPath((name, kind)): UrlPath<(String, String)>,
    Query(q): Query<ExtQuery>,
) -> ApiResult<axum::Json<SkillsResponse>> {
    let dir = project_dir(&s, &q)?;
    Ok(axum::Json(skills::skill_disconnect(&s.config().data_dir, &name, &kind, dir.as_deref())?))
}

async fn extensions_route(
    State(s): State<AppState>,
    UrlPath(kind): UrlPath<String>,
    Query(q): Query<ExtQuery>,
) -> ApiResult<axum::Json<HarnessExtensions>> {
    let agent = agents::get(&kind)?;
    let dir = project_dir(&s, &q)?;
    Ok(axum::Json(extensions_of(agent, dir.as_deref())))
}

async fn rules_get(
    State(s): State<AppState>,
    UrlPath(kind): UrlPath<String>,
    Query(q): Query<ExtQuery>,
) -> ApiResult<axum::Json<RulesFileContent>> {
    let agent = agents::get(&kind)?;
    let dir = project_dir(&s, &q)?;
    Ok(axum::Json(read_rules(agent, dir.as_deref(), q.path.as_deref())?))
}

/// A rules file the listing names (never an arbitrary path), with its content.
fn read_rules(agent: &dyn agents::Agent, dir: Option<&Path>, path: Option<&str>) -> ApiResult<RulesFileContent> {
    let path = listed_rules(agent, dir, path)?;
    if !path.exists() {
        return Ok(RulesFileContent { path: p(&path), exists: false, content: String::new() });
    }
    if std::fs::metadata(&path)?.len() > MAX_RULES {
        return Err(HttpError::new(413, "The file is too large to edit here"));
    }
    let content = std::fs::read_to_string(&path).map_err(|_| HttpError::new(422, "The file is not UTF-8 text"))?;
    Ok(RulesFileContent { path: p(&path), exists: true, content })
}

/// Write a rules file the listing names.
fn save_rules(agent: &dyn agents::Agent, dir: Option<&Path>, path: Option<&str>, content: &str) -> ApiResult<RulesFileContent> {
    let path = listed_rules(agent, dir, path)?;
    if content.len() as u64 > MAX_RULES {
        return Err(HttpError::new(413, "content: at most 1 MB"));
    }
    write_config(&path, content, false)?;
    Ok(RulesFileContent { path: p(&path), exists: true, content: content.to_string() })
}

/// A skill, subagent or command file the listing names, read-only (markdown files only: an
/// agent defined inside a JSON config is never served, the config may hold secrets).
async fn file_get(
    State(s): State<AppState>,
    UrlPath(kind): UrlPath<String>,
    Query(q): Query<ExtQuery>,
) -> ApiResult<axum::Json<RulesFileContent>> {
    let agent = agents::get(&kind)?;
    let dir = project_dir(&s, &q)?;
    let path = q.path.as_deref().filter(|p| !p.is_empty()).ok_or_else(|| HttpError::bad_request("path is required"))?;
    let ext = extensions_of(agent, dir.as_deref());
    let listed = ext.skills.iter().any(|x| x.path == path)
        || ext.agents.iter().any(|x| x.path == path)
        || ext.commands.iter().any(|x| x.path == path);
    if !listed || !path.ends_with(".md") {
        return Err(HttpError::new(403, "Not an extension file of this agent"));
    }
    let file = PathBuf::from(path);
    if !is_file(&file) {
        return Ok(axum::Json(RulesFileContent { path: path.to_string(), exists: false, content: String::new() }));
    }
    if std::fs::metadata(&file)?.len() > MAX_RULES {
        return Err(HttpError::new(413, "The file is too large to show here"));
    }
    let content = std::fs::read_to_string(&file).map_err(|_| HttpError::new(422, "The file is not UTF-8 text"))?;
    Ok(axum::Json(RulesFileContent { path: path.to_string(), exists: true, content }))
}

#[derive(Deserialize)]
struct RulesBody {
    content: String,
}

async fn rules_put(
    State(s): State<AppState>,
    UrlPath(kind): UrlPath<String>,
    Query(q): Query<ExtQuery>,
    JsonBody(b): JsonBody<RulesBody>,
) -> ApiResult<axum::Json<RulesFileContent>> {
    let agent = agents::get(&kind)?;
    let dir = project_dir(&s, &q)?;
    Ok(axum::Json(save_rules(agent, dir.as_deref(), q.path.as_deref(), &b.content)?))
}

// ---------- for the hub tools (hub_tools.rs): the agents' own (user) skills and rules ----------

pub(crate) fn hub_skills() -> SkillsResponse {
    skills::skills_matrix(None)
}

pub(crate) fn hub_skill_content(name: &str) -> ApiResult<SkillContent> {
    skills::skill_content(name, None, None)
}

fn body_of<T: serde::de::DeserializeOwned>(v: Value) -> ApiResult<T> {
    serde_json::from_value(v).map_err(|e| HttpError::bad_request(e.to_string()))
}

pub(crate) fn hub_skill_create(data_dir: &Path, name: &str, description: &str, body: &str, agents: &[String]) -> ApiResult<()> {
    let b = body_of(serde_json::json!({ "name": name, "description": description, "body": body, "agents": agents }))?;
    skills::skill_create(data_dir, b, None).map(|_| ())
}

/// The SKILL.md a new skill is written as (what the approval card shows).
pub(crate) fn hub_skill_markdown(name: &str, description: &str, body: &str) -> String {
    skills::skill_markdown(name, description, body)
}

pub(crate) async fn hub_skill_import_preview(data_dir: &Path, url: &str) -> ApiResult<SkillImportPreview> {
    skills::skill_import_preview(data_dir, url).await
}

pub(crate) fn hub_skill_import(data_dir: &Path, id: &str, names: &[String], agents: &[String]) -> ApiResult<()> {
    let b = body_of(serde_json::json!({ "id": id, "skills": names, "agents": agents }))?;
    skills::skill_import(data_dir, b, None).map(|_| ())
}

pub(crate) fn hub_skill_connect(data_dir: &Path, name: &str, kind: &str, remove: bool) -> ApiResult<()> {
    if remove {
        skills::skill_disconnect(data_dir, name, kind, None).map(|_| ())
    } else {
        skills::skill_connect(name, kind, None).map(|_| ())
    }
}

pub(crate) fn hub_rules(kind: &str) -> ApiResult<Vec<hubness_core::RulesFileInfo>> {
    Ok(extensions_of(agents::get(kind)?, None).rules)
}

pub(crate) fn hub_read_rules(kind: &str, path: &str) -> ApiResult<RulesFileContent> {
    read_rules(agents::get(kind)?, None, Some(path))
}

pub(crate) fn hub_save_rules(kind: &str, path: &str, content: &str) -> ApiResult<()> {
    save_rules(agents::get(kind)?, None, Some(path), content).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use hubness_core::McpTransport;

    #[test]
    fn a_config_is_rewritten_with_its_mode_and_no_temp_file_is_left() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("claude.json");
        std::fs::write(&file, "{}\n").expect("write");
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).expect("chmod");
        // a temp file a crashed write left behind, readable by everybody: never reused
        let stale = dir.path().join(format!("claude.json.hubness-{}.tmp", std::process::id()));
        std::fs::write(&stale, "old").expect("stale");
        std::fs::set_permissions(&stale, std::fs::Permissions::from_mode(0o666)).expect("chmod");
        write_config(&file, "{\"a\":1}\n", true).expect("write_config");
        assert_eq!(std::fs::read_to_string(&file).expect("read"), "{\"a\":1}\n");
        assert_eq!(std::fs::metadata(&file).expect("meta").permissions().mode() & 0o777, 0o600);
        let mut names: Vec<String> =
            std::fs::read_dir(dir.path()).expect("dir").map(|e| e.expect("entry").file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        assert_eq!(names, ["claude.json", "claude.json.hubness.bak"]);
        // a new file: the default mode
        let new = dir.path().join("sub").join("new.md");
        write_config(&new, "x", false).expect("new");
        assert_eq!(std::fs::metadata(&new).expect("meta").permissions().mode() & 0o777, 0o644);
    }

    #[test]
    fn frontmatter_subset() {
        let (f, body) = parse_frontmatter(
            "---\nname: pdf\ndescription: >\n  Read PDFs.\n  Use it.\ntools:\n  - Read\nq: 'it''s'\nc: plain # comment\n---\n# Body\n",
        );
        assert_eq!(field(&f, "name"), "pdf");
        assert_eq!(field(&f, "description"), "Read PDFs. Use it.");
        assert_eq!(field(&f, "tools"), "");
        assert_eq!(field(&f, "q"), "it's");
        assert_eq!(field(&f, "c"), "plain");
        assert_eq!(body, "# Body\n");
        assert!(parse_frontmatter("no frontmatter").0.is_empty());
        assert!(parse_frontmatter("---\nunterminated: yes\n").0.is_empty());
        let (lit, _) = parse_frontmatter("---\nd: |\n  one\n  two\n---\n");
        assert_eq!(field(&lit, "d"), "one\ntwo");
    }

    #[test]
    fn toml_edits_keep_the_rest() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("config.toml");
        std::fs::write(&file, "# top\nmodel = \"x\"\n\n[mcp_servers.a]\ncommand = \"a\"\n\n[mcp_servers.a.env]\nK = \"v\"\n\n# keep me\n[profiles.p]\nmodel = \"y\"\n").expect("write");
        let def = McpDef {
            name: "b".into(),
            transport: McpTransport::Http,
            command: None,
            args: vec![],
            env: vec![],
            url: Some("https://b.example".into()),
            headers: vec![("Authorization".into(), "t".into())],
            enabled: true,
        };
        let codex = agents::get("codex").expect("codex").mcp_store().format;
        put_def(codex, &file, &def).expect("put");
        assert!(remove_def(codex, &file, "a").expect("remove"));
        let text = std::fs::read_to_string(&file).expect("read");
        assert!(text.contains("# top") && text.contains("# keep me") && text.contains("[profiles.p]"), "{text}");
        assert!(!text.contains("mcp_servers.a"), "{text}");
        let defs = read_user(codex, &file).expect("read");
        assert_eq!(defs, vec![def]);
        assert!(std::fs::read_to_string(dir.path().join("config.toml.hubness.bak")).expect("bak").contains("[mcp_servers.a]"));
        std::fs::write(&file, "broken = \n").expect("write");
        assert_eq!(put_def(codex, &file, &defs[0]).map_err(|e| e.status.as_u16()), Err(409));
    }
}
