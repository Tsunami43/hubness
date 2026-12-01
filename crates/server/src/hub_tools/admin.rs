//! The rest of the hub for agents — a port of `hub-tools-admin.ts`: the agents and the hub's
//! settings, skills across the agents, the agents' own rules files, and projects and groups — a
//! new empty repository, a clone, a group and who is in it. Changes go through the same approval
//! card (`super::ask`).

use hubness_core::{HubActionDetail, HubActionInfo, HubToolResult, PermissionMode, Project, ProjectGroup};
use serde_json::{Value, json};

use super::text::{self, MAX_CARD_TEXT, cut_note, details_or_none, line_diff, mask_url, one_line, text_line, utf16_len};
use super::{Args, AskOptions, Run, Values, Work, ask, db_work, str_prop, to, waiting_of};
use crate::agents::AGENTS;
use crate::catalog::{self, GroupFields};
use crate::db::groups;
use crate::error::{ApiResult, HttpError};
use crate::{AppState, extensions};

fn agent_prop() -> Value {
    let kinds: Vec<&str> = AGENTS.iter().map(|a| a.kind()).collect();
    let named: Vec<String> = AGENTS.iter().map(|a| format!("{} ({})", a.kind(), a.label())).collect();
    json!({ "type": "string", "enum": kinds, "description": format!("The agent: {}.", named.join(", ")) })
}

fn agents_prop() -> Value {
    let kinds: Vec<&str> = AGENTS.iter().map(|a| a.kind()).collect();
    json!({ "type": "array", "items": { "type": "string", "enum": kinds }, "description": "Which agents get it (default: every agent)." })
}

fn string_array(description: &str) -> Value {
    json!({ "type": "array", "items": { "type": "string" }, "description": description })
}

/// The tools of this module, after the others in `tools/list` (the same text as `hub-tools-admin.ts`).
pub(super) fn tools() -> Vec<Value> {
    vec![
        json!({
            "name": "hub_agents",
            "description": "The agents the hub runs (installed or not, version, signed in) and the hub's settings: the permission mode new sessions start with, the instructions every session gets, the instructions new projects start with.",
            "inputSchema": { "type": "object", "properties": {} }
        }),
        json!({
            "name": "hub_settings_update",
            "description": "Change the hub's settings: the permission mode new sessions start with (ask, acceptEdits, bypass, plan), the instructions every agent session gets, or the instructions new projects start with. Asks the person first.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "defaultPermission": { "type": "string", "enum": ["ask", "acceptEdits", "bypass", "plan"], "description": "Permission mode of new sessions." },
                    "sessionInstructions": str_prop("Instructions every agent session gets (replace the old ones)."),
                    "defaultInstructions": str_prop("Instructions every new project starts with (replace the old ones).")
                }
            }
        }),
        json!({
            "name": "hub_skills",
            "description": "Skills across the agents: each skill, what it does and which agents have it. With `skill`: its SKILL.md.",
            "inputSchema": { "type": "object", "properties": { "skill": str_prop("A skill name: show its SKILL.md.") } }
        }),
        json!({
            "name": "hub_skill_create",
            "description": "Write a new skill (a SKILL.md: name, a description of when to use it, and the instructions) into the agents' own skills folders. Asks the person first.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "name": str_prop("Skill name: lowercase letters, digits and -."),
                    "description": str_prop("When the agent should use it."),
                    "body": str_prop("The instructions (markdown)."),
                    "agents": agents_prop()
                },
                "required": ["name", "description", "body"]
            }
        }),
        json!({
            "name": "hub_skill_import",
            "description": "Import skills from a git repository (a GitHub URL, possibly of a folder): the hub clones it, finds the SKILL.md files and installs the chosen ones for the agents. Asks the person first.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url": str_prop("Repository or folder URL."),
                    "skills": string_array("Which of the found skills (default: all)."),
                    "agents": agents_prop()
                },
                "required": ["url"]
            }
        }),
        json!({
            "name": "hub_skill_connect",
            "description": "Give a skill one agent has to another agent too (copied into its skills folder), or take it away from an agent. Asks the person first.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "skill": str_prop("The skill name."),
                    "agent": agent_prop(),
                    "remove": { "type": "boolean", "description": "Take it away from the agent instead." }
                },
                "required": ["skill", "agent"]
            }
        }),
        json!({
            "name": "hub_rules",
            "description": "An agent's own rules files (CLAUDE.md, AGENTS.md… in its home folder, read in every session of that agent): which there are, and with `path` the content of one.",
            "inputSchema": {
                "type": "object",
                "properties": { "agent": agent_prop(), "path": str_prop("A path from the list: show its content.") },
                "required": ["agent"]
            }
        }),
        json!({
            "name": "hub_rules_write",
            "description": "Replace the content of one of an agent's own rules files (a path hub_rules lists). Asks the person first.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "agent": agent_prop(),
                    "path": str_prop("The rules file, as hub_rules lists it."),
                    "content": str_prop("The whole new content.")
                },
                "required": ["agent", "path", "content"]
            }
        }),
        json!({
            "name": "hub_project_create",
            "description": "Create a new empty project (a folder with git init) in the hub's projects folder, or in a group's. Asks the person first.",
            "inputSchema": {
                "type": "object",
                "properties": { "name": str_prop("Folder / project name."), "group": str_prop("Add it to this group (name or id).") },
                "required": ["name"]
            }
        }),
        json!({
            "name": "hub_project_clone",
            "description": "Clone a repository as a new project. Asks the person first; the clone runs as a terminal job and the project appears when it finishes (hub_projects shows it). A private https repository uses the git login of its host (System → Git access).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url": str_prop("https://, ssh:// or git@host:path URL."),
                    "name": str_prop("Folder name (default: from the URL)."),
                    "group": str_prop("Add it to this group (name or id).")
                },
                "required": ["url"]
            }
        }),
        json!({
            "name": "hub_group_create",
            "description": "Create a group of projects (one product of several repositories): a group session sees all of them. Asks the person first.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "name": str_prop("Group name."),
                    "description": str_prop("What the product is."),
                    "projects": string_array("Projects in it (names or ids).")
                },
                "required": ["name"]
            }
        }),
        json!({
            "name": "hub_group_members",
            "description": "Add projects to a group or take them out. Asks the person first.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "group": str_prop("The group: name or id."),
                    "add": string_array("Projects to add (names or ids)."),
                    "remove": string_array("Projects to take out (names or ids).")
                },
                "required": ["group"]
            }
        }),
    ]
}

// ---------- helpers ----------

fn s(v: Option<&Value>) -> String {
    v.and_then(Value::as_str).map(|x| x.trim().to_string()).unwrap_or_default()
}

/// The non-empty strings of a list, trimmed.
fn list(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|x| !x.is_empty())
        .map(str::to_string)
        .collect()
}

/// One line of at most `n` characters for an answer the agent reads (… when cut), "(empty)"
/// for nothing.
fn short(t: &str, n: usize) -> String {
    let one = one_line(t);
    if one.chars().count() > n {
        format!("{}…", one.chars().take(n).collect::<String>())
    } else if one.is_empty() {
        "(empty)".into()
    } else {
        one
    }
}

fn bad<T>(message: impl Into<String>) -> ApiResult<T> {
    Err(HttpError::bad_request(message))
}

const INSTRUCTIONS_MAX: usize = 20_000;
/// Imports of one session that may wait for an answer at once: each holds a clone of a repository.
const MAX_IMPORTS_WAITING: usize = 2;
/// The SKILL.md files an import card shows in full; the rest are named.
const MAX_IMPORT_SHOWN: usize = 10;

/// A text the card must show whole: one too long for it is refused, never approved unseen.
fn card_text(field: &str, text: &str) -> ApiResult<()> {
    if utf16_len(text) > MAX_CARD_TEXT {
        return bad(format!("{field}: at most {MAX_CARD_TEXT} characters through this tool (the person can edit a longer one in the hub)"));
    }
    Ok(())
}

fn skill_name_ok(name: &str) -> bool {
    (1..=64).contains(&name.len()) && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// By id, else by exact name, else the first by name in any case.
fn pick<T: Clone>(items: &[T], r: &str, what: &str, id: impl Fn(&T) -> &str, name: impl Fn(&T) -> &str) -> ApiResult<T> {
    if let Some(x) = items.iter().find(|x| id(x) == r).or_else(|| items.iter().find(|x| name(x) == r)) {
        return Ok(x.clone());
    }
    let lower = r.to_lowercase();
    let loose: Vec<&T> = items.iter().filter(|x| name(x).to_lowercase() == lower).collect();
    if loose.len() == 1 {
        return Ok(loose[0].clone());
    }
    let names = items.iter().map(&name).collect::<Vec<_>>().join(", ");
    let names = if names.is_empty() { "none".to_string() } else { names };
    Err(HttpError::not_found(if loose.is_empty() {
        format!("No {what} {r}. There are: {names}")
    } else {
        format!("Several {what}s are called {r}: use the id")
    }))
}

fn pick_group(groups: &[ProjectGroup], r: &str) -> ApiResult<ProjectGroup> {
    pick(groups, r, "group", |g| &g.id, |g| &g.name)
}

fn pick_project(projects: &[Project], r: &str) -> ApiResult<Project> {
    pick(projects, r, "project", |p| &p.id, |p| &p.name)
}

fn agent_of(v: Option<&Value>) -> ApiResult<String> {
    let k = s(v);
    AGENTS
        .iter()
        .find(|a| a.kind() == k)
        .map(|a| a.kind().to_string())
        .ok_or_else(|| HttpError::bad_request(format!("agent: one of {}", AGENTS.iter().map(|a| a.kind()).collect::<Vec<_>>().join(", "))))
}

/// The agents named (each once), or every agent.
fn agents_of(v: Option<&Value>) -> ApiResult<Vec<String>> {
    let given = list(v);
    if given.is_empty() {
        return Ok(AGENTS.iter().map(|a| a.kind().to_string()).collect());
    }
    let mut out: Vec<String> = vec![];
    for k in &given {
        let kind = agent_of(Some(&Value::String(k.clone())))?;
        if !out.contains(&kind) {
            out.push(kind);
        }
    }
    Ok(out)
}

fn info(action: &str, title: String, lines: Vec<String>, details: Vec<HubActionDetail>) -> HubActionInfo {
    HubActionInfo { action: action.into(), title, lines, details: details_or_none(details), ..Default::default() }
}

/// A card that is asked every time: "for this session" is not offered.
fn once(info: HubActionInfo) -> HubActionInfo {
    HubActionInfo { once: Some(true), ..info }
}

fn detail(label: impl Into<String>, text: impl Into<String>) -> HubActionDetail {
    HubActionDetail { label: label.into(), text: text.into(), diff: None }
}

/// A change that needs the whole state (async work, the data folder).
fn state_work<F, Fut>(f: F) -> Run
where
    F: FnOnce(AppState) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ApiResult<String>> + Send + 'static,
{
    Box::new(move |state: AppState, _values: Values| Box::pin(async move { f(state).await.map_err(|e| e.message) }) as Work)
}

const MODES: [&str; 4] = ["ask", "acceptEdits", "bypass", "plan"];

fn import_dir(data_dir: &std::path::Path, id: &str) -> std::path::PathBuf {
    data_dir.join("tmp").join("skill-imports").join(id)
}

/// The ids of projects, sorted, for a "for this session" key.
fn ids(ps: &[Project]) -> String {
    let mut l: Vec<&str> = ps.iter().map(|p| p.id.as_str()).collect();
    l.sort_unstable();
    l.join(",")
}

// ---------- the calls ----------

/// One of this module's tools; `None` — not one of them.
pub(super) async fn dispatch(state: &AppState, session_id: &str, tool: &str, a: &Args) -> ApiResult<Option<HubToolResult>> {
    let r = match tool {
        "hub_agents" => {
            let r = crate::harness::agents_list(state).await;
            let st = catalog::settings(&*state.db()?, state.config())?;
            let mut out = vec!["# Agents".to_string()];
            for x in &r.agents {
                let what = if x.available {
                    format!("installed {}", x.version.clone().unwrap_or_else(|| x.detail.clone()))
                } else {
                    format!("not available: {}", x.detail)
                };
                let signed = if x.signed_in == Some(false) { ", not signed in" } else { "" };
                out.push(format!("- {} ({}) — {what}{signed}", x.kind, x.label));
            }
            out.extend([
                String::new(),
                "# Hub settings".into(),
                format!("- new sessions start in: {}", st.default_permission.as_str()),
                format!("- instructions for every session: {}", short(&st.session_instructions, 300)),
                format!("- instructions new projects start with: {}", short(&st.default_instructions, 300)),
            ]);
            HubToolResult::text(out.join("\n"))
        }
        "hub_settings_update" => {
            let mode = s(a.get("defaultPermission"));
            let session = a.get("sessionInstructions").and_then(Value::as_str).map(str::to_string);
            let default = a.get("defaultInstructions").and_then(Value::as_str).map(str::to_string);
            let mut lines = vec![];
            let mut details = vec![];
            if !mode.is_empty() {
                lines.push(format!("new sessions start in: {mode}"));
            }
            if let Some(t) = &session {
                lines.push(text_line("instructions for every session", t, &mut details));
            }
            if let Some(t) = &default {
                lines.push(text_line("instructions new projects start with", t, &mut details));
            }
            if lines.is_empty() {
                return Ok(Some(HubToolResult::error(
                    "Nothing to change: give defaultPermission, sessionInstructions or defaultInstructions.",
                )));
            }
            // everything is checked before the person is asked: an allowed change is made whole, or not at all
            if !mode.is_empty() && !MODES.contains(&mode.as_str()) {
                return Ok(Some(HubToolResult::error("defaultPermission: ask, acceptEdits, bypass or plan")));
            }
            if session.as_ref().is_some_and(|t| utf16_len(t) > INSTRUCTIONS_MAX) {
                return bad(format!("sessionInstructions: at most {INSTRUCTIONS_MAX} characters"));
            }
            if default.as_ref().is_some_and(|t| utf16_len(t) > INSTRUCTIONS_MAX) {
                return bad(format!("defaultInstructions: at most {INSTRUCTIONS_MAX} characters"));
            }
            let run = db_work(move |db, _| {
                if let Some(m) = PermissionMode::parse(&mode) {
                    catalog::set_default_permission(db, m)?;
                }
                if let Some(t) = &session {
                    catalog::set_session_instructions(db, t)?;
                }
                if let Some(t) = &default {
                    catalog::set_default_instructions(db, t)?;
                }
                Ok("The hub's settings are changed: new sessions get them.".into())
            });
            // the permission mode of every new session, the instructions every session reads: asked each time
            ask(state, session_id, once(info("settings.update", "Change the hub's settings".into(), lines, details)), run, to("")).await
        }
        "hub_skills" => {
            let skill = s(a.get("skill"));
            if !skill.is_empty() {
                return Ok(Some(HubToolResult::text(extensions::hub_skill_content(&skill)?.content)));
            }
            let m = extensions::hub_skills();
            if m.skills.is_empty() {
                return Ok(Some(HubToolResult::text(
                    "No skills yet (hub_skill_create writes one, hub_skill_import brings them from a repository).",
                )));
            }
            let mut out = vec!["# Skills".to_string()];
            for k in &m.skills {
                // in the agents' order, as the TS server lists them
                let has: Vec<String> = m
                    .agents
                    .iter()
                    .filter_map(|ag| {
                        let scope = k.agents.get(&ag.kind).copied().flatten()?;
                        Some(if scope.as_str() == "user" { ag.kind.clone() } else { format!("{} ({})", ag.kind, scope.as_str()) })
                    })
                    .collect();
                let has = if has.is_empty() { "no agent".to_string() } else { has.join(", ") };
                out.push(format!("- {} — {} — {has}", k.name, short(&k.description, 200)));
            }
            HubToolResult::text(out.join("\n"))
        }
        "hub_skill_create" => {
            let name = s(a.get("name"));
            if !skill_name_ok(&name) {
                return bad("name: letters, digits, - and _ only (at most 64)");
            }
            let description = s(a.get("description"));
            if description.is_empty() {
                return bad("description: say when the agent should use the skill");
            }
            if description.chars().count() > 1024 {
                return bad("description: at most 1024 characters");
            }
            let agents = agents_of(a.get("agents"))?;
            let body = a.get("body").and_then(Value::as_str).unwrap_or("").to_string();
            card_text("body", &body)?;
            let lines = vec![
                cut_note(&description, text::LINE_MAX),
                format!("for: {}", agents.join(", ")),
                format!("{} lines of instructions", body.split('\n').count()),
            ];
            // the file as it is written, whole: every session of those agents may read it
            let details = vec![detail(format!("{name}/SKILL.md"), extensions::hub_skill_markdown(&name, &description, &body))];
            let title = format!("Write the skill {name}");
            let target = name.clone();
            let run = db_work(move |_, cfg| {
                extensions::hub_skill_create(&cfg.data_dir, &name, &description, &body, &agents)?;
                Ok(format!("Wrote the skill {name} for {}: new sessions of those agents have it.", agents.join(", ")))
            });
            ask(state, session_id, once(info("skill.create", title, lines, details)), run, to(target)).await
        }
        "hub_skill_import" => {
            let agents = agents_of(a.get("agents"))?;
            // each import waiting for an answer holds a clone: a session may keep only a few
            if waiting_of(session_id, "skill.import") >= MAX_IMPORTS_WAITING {
                return Err(HttpError::new(
                    429,
                    "Earlier skill imports of this session still wait for the person: they are answered first.",
                ));
            }
            let data_dir = state.config().data_dir.clone();
            let preview = extensions::hub_skill_import_preview(&data_dir, &s(a.get("url"))).await?;
            let dir = import_dir(&data_dir, &preview.id);
            let wanted = list(a.get("skills"));
            let chosen: Vec<_> = if wanted.is_empty() {
                preview.skills.clone()
            } else {
                preview.skills.iter().filter(|k| wanted.contains(&k.name)).cloned().collect()
            };
            if chosen.is_empty() {
                let _ = std::fs::remove_dir_all(&dir);
                let named = if wanted.is_empty() { String::new() } else { format!(" named {}", wanted.join(", ")) };
                let found = preview.skills.iter().map(|k| k.name.as_str()).collect::<Vec<_>>().join(", ");
                return Ok(Some(HubToolResult::error(format!(
                    "No skills to import there{named}. Found: {}",
                    if found.is_empty() { "none" } else { &found }
                ))));
            }
            let mut lines = vec![mask_url(&preview.url)];
            lines.extend(chosen.iter().map(|k| format!("{} — {}", k.name, cut_note(&k.description, 160))));
            lines.push(format!("for: {}", agents.join(", ")));
            // what the agents will read, whole (the first skills; the rest are named, and can be imported by name to be read)
            let details: Vec<HubActionDetail> = chosen
                .iter()
                .take(MAX_IMPORT_SHOWN)
                .map(|k| {
                    let text = std::fs::read_to_string(dir.join("repo").join(&k.path).join("SKILL.md")).unwrap_or_default();
                    let len = utf16_len(&text);
                    if len > MAX_CARD_TEXT {
                        let units: Vec<u16> = text.encode_utf16().take(MAX_CARD_TEXT).collect();
                        detail(format!("{}/SKILL.md ({MAX_CARD_TEXT} of {len} characters)", k.name), String::from_utf16_lossy(&units))
                    } else {
                        detail(format!("{}/SKILL.md", k.name), text)
                    }
                })
                .collect();
            if chosen.len() > MAX_IMPORT_SHOWN {
                lines.push(format!(
                    "SKILL.md of the first {MAX_IMPORT_SHOWN} is below; {} more are not shown",
                    chosen.len() - MAX_IMPORT_SHOWN
                ));
            }
            let names: Vec<String> = chosen.iter().map(|k| k.name.clone()).collect();
            let title = format!("Import {} skill(s)", names.len());
            let id = preview.id.clone();
            let run = db_work(move |_, cfg| {
                extensions::hub_skill_import(&cfg.data_dir, &id, &names, &agents)?;
                Ok(format!("Imported {} for {}.", names.join(", "), agents.join(", ")))
            });
            let opts = AskOptions {
                target: preview.url.clone(),
                drop: Some(Box::new(move || {
                    let _ = std::fs::remove_dir_all(&dir);
                })),
            };
            ask(state, session_id, once(info("skill.import", title, lines, details)), run, opts).await
        }
        "hub_skill_connect" => {
            let name = s(a.get("skill"));
            if !skill_name_ok(&name) {
                return bad("name: letters, digits, - and _ only (at most 64)");
            }
            let kind = agent_of(a.get("agent"))?;
            let remove = a.get("remove") == Some(&Value::Bool(true));
            let m = extensions::hub_skills();
            let Some(row) = m.skills.iter().find(|k| k.name == name) else {
                return Err(HttpError::not_found("Skill not found"));
            };
            if remove && row.agents.get(&kind).copied().flatten().is_none() {
                return Err(HttpError::not_found("This agent does not have the skill"));
            }
            let (action, title) = if remove {
                ("skill.disconnect", format!("Take the skill {name} away from {kind}"))
            } else {
                ("skill.connect", format!("Give the skill {name} to {kind}"))
            };
            let target = format!("{kind} {name}");
            let run = db_work(move |_, cfg| {
                extensions::hub_skill_connect(&cfg.data_dir, &name, &kind, remove)?;
                Ok(if remove { format!("{kind} no longer has {name}.") } else { format!("{kind} has {name} now.") })
            });
            ask(state, session_id, info(action, title, vec![], vec![]), run, to(target)).await
        }
        "hub_rules" => {
            let kind = agent_of(a.get("agent"))?;
            let path = s(a.get("path"));
            if !path.is_empty() {
                let r = extensions::hub_read_rules(&kind, &path)?;
                return Ok(Some(HubToolResult::text(if r.exists { r.content } else { format!("{} does not exist yet.", r.path) })));
            }
            let rules = extensions::hub_rules(&kind)?;
            if rules.is_empty() {
                return Ok(Some(HubToolResult::text(format!("{kind} has no rules files the hub knows."))));
            }
            let mut out = vec![format!("# Rules files of {kind}")];
            for r in &rules {
                let what = if r.exists { format!(" ({} bytes)", r.size) } else { " (not created yet)".into() };
                out.push(format!("- {} — {}{what}", r.path, r.label));
            }
            HubToolResult::text(out.join("\n"))
        }
        "hub_rules_write" => {
            let kind = agent_of(a.get("agent"))?;
            let path = s(a.get("path"));
            let content = a.get("content").and_then(Value::as_str).unwrap_or("").to_string();
            card_text("content", &content)?;
            let now = extensions::hub_read_rules(&kind, &path)?;
            if now.exists && now.content == content {
                return Ok(Some(HubToolResult::text(format!("{path} already has this content: nothing to change."))));
            }
            let n = content.split('\n').count();
            let lines = vec![
                path.clone(),
                if now.exists {
                    format!("{} lines → {n} lines", now.content.split('\n').count())
                } else {
                    format!("new file, {n} lines")
                },
            ];
            // what changes in the file, line by line (a new file: all of it): every session of that agent reads it
            let diff = if now.exists { line_diff(&now.content, &content) } else { String::new() };
            let details = vec![if diff.is_empty() {
                detail(if now.exists { "New content" } else { "Content" }, content.clone())
            } else {
                HubActionDetail { label: "Changes".into(), text: diff, diff: Some(true) }
            }];
            let title = format!("Rewrite the rules file of {kind}");
            let target = path.clone();
            let run = db_work(move |_, _| {
                extensions::hub_save_rules(&kind, &path, &content)?;
                Ok(format!("Wrote {path}: new {kind} sessions read it."))
            });
            ask(state, session_id, once(info("rules.write", title, lines, details)), run, to(target)).await
        }
        "hub_project_create" => {
            let name = s(a.get("name"));
            // (what is left of the name as a folder: letters, digits and _ at least)
            if !name.chars().any(|c| c.is_ascii_alphanumeric() || c == '_') {
                return bad("Name is required");
            }
            let group_ref = s(a.get("group"));
            let group = if group_ref.is_empty() { None } else { Some(pick_group(&groups::list(&*state.db()?)?, &group_ref)?) };
            let lines = group.as_ref().map(|g| vec![format!("in the group {}", g.name)]).unwrap_or_default();
            let title = format!("Create the project {}", cut_note(&name, 120));
            let group_id = group.map(|g| g.id);
            let target = format!("{} {name}", group_id.as_deref().unwrap_or("-"));
            let run = state_work(move |st| async move {
                let p = catalog::create_repo(&st, Some(&name), group_id.as_deref()).await?;
                Ok(format!("Created the project {} ({}).", p.name, p.path))
            });
            ask(state, session_id, info("project.create", title, lines, vec![]), run, to(target)).await
        }
        "hub_project_clone" => {
            let url = s(a.get("url"));
            if !crate::git_providers::is_clone_url(&url) {
                return bad("Use an https://, ssh:// or git@host:path repository URL");
            }
            let name = s(a.get("name"));
            let group_ref = s(a.get("group"));
            let group = if group_ref.is_empty() { None } else { Some(pick_group(&groups::list(&*state.db()?)?, &group_ref)?) };
            let mut lines = vec![mask_url(&url)];
            if !name.is_empty() {
                lines.push(format!("folder: {}", cut_note(&name, 120)));
            }
            if let Some(g) = &group {
                lines.push(format!("in the group {}", g.name));
            }
            let group_id = group.map(|g| g.id);
            let target = format!("{} {name} {url}", group_id.as_deref().unwrap_or("-"));
            let run = state_work(move |st| async move {
                let name = (!name.is_empty()).then_some(name);
                let job = catalog::clone_repo(&st, &url, name.as_deref(), group_id.as_deref(), None, &crate::runs::TermSize::default())?;
                Ok(format!("Cloning ({}): the project appears when it finishes — hub_projects shows it.", job.title))
            });
            ask(state, session_id, info("project.clone", "Clone a repository as a new project".into(), lines, vec![]), run, to(target))
                .await
        }
        "hub_group_create" => {
            let name = s(a.get("name"));
            if name.is_empty() {
                return bad("Name is required");
            }
            if utf16_len(&name) > 120 {
                return bad("name is too long (max 120)");
            }
            let description = s(a.get("description"));
            if utf16_len(&description) > 4000 {
                return bad("description is too long (max 4000)");
            }
            let all = catalog::list_projects(&*state.db()?)?;
            let members = list(a.get("projects")).iter().map(|p| pick_project(&all, p)).collect::<ApiResult<Vec<_>>>()?;
            let mut lines = vec![];
            let mut details = vec![];
            if !description.is_empty() {
                lines.push(text_line("Description", &description, &mut details));
            }
            if !members.is_empty() {
                lines.push(format!("projects: {}", members.iter().map(|p| p.name.as_str()).collect::<Vec<_>>().join(", ")));
            }
            let title = format!("Create the group {name}");
            let target = format!("{name} {}", ids(&members));
            let project_ids: Vec<String> = members.into_iter().map(|p| p.id).collect();
            let run = db_work(move |db, cfg| {
                let g = catalog::create_group(
                    db,
                    cfg,
                    GroupFields { name: Some(name), description: Some(description), project_ids: Some(project_ids), ..Default::default() },
                )?;
                Ok(format!("Created the group {}.", g.group.name))
            });
            ask(state, session_id, info("group.create", title, lines, details), run, to(target)).await
        }
        "hub_group_members" => {
            let (g, all) = {
                let db = state.db()?;
                (pick_group(&groups::list(&db)?, &s(a.get("group")))?, catalog::list_projects(&db)?)
            };
            let add = list(a.get("add")).iter().map(|p| pick_project(&all, p)).collect::<ApiResult<Vec<_>>>()?;
            let remove = list(a.get("remove")).iter().map(|p| pick_project(&all, p)).collect::<ApiResult<Vec<_>>>()?;
            if add.is_empty() && remove.is_empty() {
                return Ok(Some(HubToolResult::error("Nothing to change: give add or remove.")));
            }
            let names = |ps: &[Project]| ps.iter().map(|p| p.name.as_str()).collect::<Vec<_>>().join(", ");
            let mut lines = vec![];
            if !add.is_empty() {
                lines.push(format!("add: {}", names(&add)));
            }
            if !remove.is_empty() {
                lines.push(format!("take out: {}", names(&remove)));
            }
            let title = format!("Change who is in the group {}", g.name);
            // a group session sees every project of the group: the very same projects only are remembered
            let target = format!("{} +{} -{}", g.id, ids(&add), ids(&remove));
            let run = db_work(move |db, cfg| {
                let now = groups::get(db, &g.id)?.unwrap_or(g);
                let mut ids: Vec<String> = vec![];
                for id in now.project_ids.iter().cloned().chain(add.iter().map(|p| p.id.clone())) {
                    if !ids.contains(&id) && !remove.iter().any(|p| p.id == id) {
                        ids.push(id);
                    }
                }
                let r = catalog::update_group(
                    db,
                    cfg,
                    &now.id,
                    GroupFields { name: Some(now.name.clone()), project_ids: Some(ids), ..Default::default() },
                )?;
                let members = r.projects.iter().map(|p| p.name.as_str()).collect::<Vec<_>>().join(", ");
                Ok(format!("The group {} has {} now.", r.group.name, if members.is_empty() { "no projects" } else { &members }))
            });
            ask(state, session_id, info("group.members", title, lines, vec![]), run, to(target)).await
        }
        _ => return Ok(None),
    };
    Ok(Some(r))
}
