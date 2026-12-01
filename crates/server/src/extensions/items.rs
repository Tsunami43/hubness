//! What else the agents read from their folders: skills, rules files, subagents, commands
//! and plugins.

use std::io::Read;
use std::path::{Path, PathBuf};

use hubness_core::{
    CommandInfo, ExtensionScope, ExtensionTargets, HarnessExtensionTargets, HarnessExtensions, PluginInfo, RulesFileInfo, SkillInfo,
    SubagentInfo,
};

use crate::agents::Agent;
use crate::error::{ApiResult, HttpError};

use super::*;

pub(super) const HEAD_BYTES: u64 = 64 * 1024;
pub(super) const MAX_ENTRIES: usize = 500;
pub(super) const MAX_RULES: u64 = 1024 * 1024;

/// The first `max` bytes of a file as text ('' when unreadable).
pub(super) fn read_head(path: &Path, max: u64) -> String {
    let mut buf = vec![];
    match std::fs::File::open(path) {
        Ok(f) => {
            let _ = f.take(max).read_to_end(&mut buf);
            String::from_utf8_lossy(&buf).into_owned()
        }
        Err(_) => String::new(),
    }
}

pub(crate) fn cut(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

pub(super) fn unquote(v: &str) -> String {
    if v.len() >= 2 && v.starts_with('"') && v.ends_with('"') {
        return serde_json::from_str::<String>(v).unwrap_or_else(|_| v[1..v.len() - 1].to_string());
    }
    if v.len() >= 2 && v.starts_with('\'') && v.ends_with('\'') {
        return v[1..v.len() - 1].replace("''", "'");
    }
    v.to_string()
}

/// YAML frontmatter, the small subset agents use: top-level `key: value` with plain or
/// quoted values, plain values continued on indented lines, and `>` / `|` block scalars.
/// Nested maps and lists are skipped. Never fails.
pub fn parse_frontmatter(text: &str) -> (Vec<(String, String)>, String) {
    use std::sync::OnceLock;
    static KEY: OnceLock<regex::Regex> = OnceLock::new();
    static BLOCK: OnceLock<regex::Regex> = OnceLock::new();
    let key_re = KEY.get_or_init(|| regex::Regex::new(r"^([A-Za-z0-9_-]+)\s*:(?:\s+(.*))?$").expect("regex"));
    let block_re = BLOCK.get_or_init(|| regex::Regex::new(r"^[>|][-+0-9]*$").expect("regex"));
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let lines: Vec<&str> = text.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)).collect();
    if lines.first().map(|l| l.trim()) != Some("---") {
        return (vec![], text.to_string());
    }
    let Some(end) = lines.iter().enumerate().skip(1).find(|(_, l)| l.trim() == "---" || l.trim() == "...").map(|(i, _)| i) else {
        return (vec![], text.to_string());
    };
    let indented = |l: &str| l.starts_with(' ') || l.starts_with('\t');
    let mut fields: Vec<(String, String)> = vec![];
    let mut i = 1;
    while i < end {
        let caps = key_re.captures(lines[i]);
        i += 1;
        let Some(caps) = caps else { continue };
        let key = caps[1].to_string();
        let mut val = caps.get(2).map(|m| m.as_str()).unwrap_or_default().trim().to_string();
        let mut more: Vec<&str> = vec![];
        while i < end && (indented(lines[i]) || lines[i].trim().is_empty()) {
            more.push(lines[i]);
            i += 1;
        }
        while more.last().is_some_and(|l| l.trim().is_empty()) {
            more.pop();
        }
        if block_re.is_match(&val) {
            let parts: Vec<&str> = more.iter().map(|l| l.trim()).collect();
            val = if val.starts_with('>') {
                parts.into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" ")
            } else {
                parts.join("\n")
            };
        } else if val.starts_with('"') || val.starts_with('\'') {
            let mut parts = vec![val.as_str()];
            parts.extend(more.iter().map(|l| l.trim()));
            val = unquote(&parts.into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" "));
        } else if !val.is_empty() {
            let mut parts = vec![val.as_str()];
            parts.extend(more.iter().map(|l| l.trim()));
            let mut joined = parts.into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" ");
            if let Some(h) = joined.find(" #") {
                joined.truncate(h);
            }
            val = joined;
        }
        let val = val.trim().to_string();
        match fields.iter_mut().find(|(k, _)| *k == key) {
            Some(f) => f.1 = val,
            None => fields.push((key, val)),
        }
    }
    (fields, lines[end + 1..].join("\n"))
}

pub(super) fn field<'a>(fields: &'a [(String, String)], key: &str) -> &'a str {
    fields.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str()).unwrap_or_default()
}

/// The first meaningful line of a markdown body (a command without a description).
pub(super) fn first_line(body: &str) -> String {
    for l in body.split('\n') {
        let s = l.trim_start_matches('#').trim();
        if !s.is_empty() {
            return cut(s, 200);
        }
    }
    String::new()
}

pub(super) fn names(dir: &Path) -> Vec<String> {
    let Ok(rd) = std::fs::read_dir(dir) else { return vec![] };
    let mut out: Vec<String> = rd.filter_map(|e| e.ok()?.file_name().into_string().ok()).filter(|n| !n.starts_with('.')).collect();
    out.sort();
    out.truncate(MAX_ENTRIES);
    out
}

pub(super) fn is_file(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file())
}

pub(super) fn is_dir(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_dir())
}

/// A folder of extensions and its scope.
pub(crate) type Dir = (PathBuf, ExtensionScope);

/// A rules file: label, path, scope, listed only when present.
pub(crate) struct Rules {
    label: &'static str,
    path: PathBuf,
    scope: ExtensionScope,
    if_exists: bool,
}

impl Rules {
    pub(crate) fn new(label: &'static str, path: PathBuf, scope: ExtensionScope) -> Self {
        Rules { label, path, scope, if_exists: false }
    }

    /// Listed only when the file exists.
    pub(crate) fn if_exists(self) -> Self {
        Rules { if_exists: true, ..self }
    }
}

/// Where an agent keeps its extensions (`Agent::extensions`).
#[derive(Default)]
pub(crate) struct Layout {
    pub(crate) skills: Vec<Dir>,
    pub(crate) rules: Vec<Rules>,
    pub(crate) agents: Vec<Dir>,
    pub(crate) commands: Vec<Dir>,
    /// How a new subagent file names itself: by default `name` and `description` in its
    /// frontmatter; with a mode (OpenCode), the file name is the name and the frontmatter
    /// carries `mode: <subagent_mode>`.
    pub(crate) subagent_mode: Option<&'static str>,
    /// How plugins of this agent are installed: commands or a config snippet (Plugins page).
    pub(crate) plugins_how_to: Option<&'static str>,
    /// From the agent's own config: agents listed in it, plugins and their skills.
    pub(crate) more_agents: Vec<SubagentInfo>,
    pub(crate) plugins: Vec<PluginInfo>,
}

impl Layout {
    /// The `name` folders of skills, subagents and commands under the user config `base`
    /// and under `<project>/<project_dir>` (the layout Claude Code and Grok share).
    pub(crate) fn standard(base: &Path, project_dir: &str, project: Option<&Path>, names: [&str; 3]) -> Self {
        let mut l = Layout::default();
        for (dirs, name) in [(&mut l.skills, names[0]), (&mut l.agents, names[1]), (&mut l.commands, names[2])] {
            dirs.push((base.join(name), ExtensionScope::User));
            if let Some(pr) = project {
                dirs.push((pr.join(project_dir).join(name), ExtensionScope::Project));
            }
        }
        l
    }
}

pub(super) fn skills_in(&(ref dir, scope): &Dir) -> Vec<SkillInfo> {
    names(dir)
        .into_iter()
        .filter_map(|n| {
            let path = dir.join(&n).join("SKILL.md");
            if !is_file(&path) {
                return None;
            }
            let (f, _) = parse_frontmatter(&read_head(&path, HEAD_BYTES));
            let name = Some(field(&f, "name")).filter(|s| !s.is_empty()).unwrap_or(&n);
            Some(SkillInfo { name: name.to_string(), description: cut(field(&f, "description"), 1000), path: p(&path), scope })
        })
        .collect()
}

/// The real path of `path`, or of its nearest folder that exists (a file not written yet).
fn real_of(path: &Path) -> Option<PathBuf> {
    path.ancestors().find_map(|a| std::fs::canonicalize(a).ok())
}

/// Whether `path` really lies in the project folder. A repository can carry symlinks
/// (`.claude/agents/x.md -> ~/.bashrc`): what leads out of the project is neither listed nor
/// written.
pub(super) fn in_project(root: &Path, path: &Path) -> bool {
    matches!((real_of(root), real_of(path)), (Some(base), Some(real)) if real.starts_with(&base))
}

/// The files of a subagent / command folder the hub may show and change: all of a user
/// folder, of a project one those inside the project.
fn allowed(scope: ExtensionScope, root: Option<&Path>, path: &Path) -> bool {
    match root {
        Some(root) if scope == ExtensionScope::Project => in_project(root, path),
        _ => true,
    }
}

pub(super) fn agents_in(&(ref dir, scope): &Dir, root: Option<&Path>) -> Vec<SubagentInfo> {
    names(dir)
        .into_iter()
        .filter_map(|n| {
            let path = dir.join(&n);
            let stem = n.strip_suffix(".md")?;
            if !is_file(&path) || !allowed(scope, root, &path) {
                return None;
            }
            let (f, _) = parse_frontmatter(&read_head(&path, HEAD_BYTES));
            let name = Some(field(&f, "name")).filter(|s| !s.is_empty()).unwrap_or(stem);
            let model = Some(field(&f, "model")).filter(|s| !s.is_empty()).map(String::from);
            Some(SubagentInfo { name: name.to_string(), description: cut(field(&f, "description"), 1000), model, path: p(&path), scope })
        })
        .collect()
}

pub(super) fn commands_in(&(ref dir, scope): &Dir, root: Option<&Path>) -> Vec<CommandInfo> {
    let one = |path: &Path, name: String| {
        let (f, body) = parse_frontmatter(&read_head(path, HEAD_BYTES));
        let d = field(&f, "description");
        let description = if d.is_empty() { first_line(&body) } else { d.to_string() };
        CommandInfo { name, description: cut(&description, 1000), path: p(path), scope }
    };
    let mut out = vec![];
    for n in names(dir) {
        let path = dir.join(&n);
        if let Some(stem) = n.strip_suffix(".md")
            && is_file(&path)
        {
            if allowed(scope, root, &path) {
                out.push(one(&path, stem.to_string()));
            }
        } else if is_dir(&path) {
            // a sub-folder is a namespace: frontend/review.md → frontend:review
            for m in names(&path) {
                if let Some(stem) = m.strip_suffix(".md")
                    && is_file(&path.join(&m))
                    && allowed(scope, root, &path.join(&m))
                {
                    out.push(one(&path.join(&m), format!("{n}:{stem}")));
                }
            }
        }
    }
    out
}

pub(super) fn rules_of(l: &Layout) -> Vec<RulesFileInfo> {
    l.rules
        .iter()
        .filter_map(|r| {
            let exists = is_file(&r.path);
            if r.if_exists && !exists {
                return None;
            }
            let size = if exists { std::fs::metadata(&r.path).map(|m| m.len()).unwrap_or(0) } else { 0 };
            let preview =
                if exists { Some(cut(&read_head(&r.path, 4096), 300).trim_end().to_string()).filter(|s| !s.is_empty()) } else { None };
            Some(RulesFileInfo { label: r.label.to_string(), path: p(&r.path), scope: r.scope, exists, size, preview })
        })
        .collect()
}

/// The folder a new file of `scope` goes to: the first of that scope that exists, else the first.
pub(super) fn target_dir(dirs: &[Dir], scope: ExtensionScope) -> Option<&Path> {
    let mut of = dirs.iter().filter(|(_, s)| *s == scope).map(|(d, _)| d.as_path());
    let first = of.clone().next();
    of.find(|d| is_dir(d)).or(first)
}

fn targets_of(dirs: &[Dir]) -> ExtensionTargets {
    ExtensionTargets { user: target_dir(dirs, ExtensionScope::User).map(p), project: target_dir(dirs, ExtensionScope::Project).map(p) }
}

pub(super) fn extensions_of(agent: &dyn Agent, project: Option<&Path>) -> HarnessExtensions {
    let l = agent.extensions(project);
    let mut agents: Vec<SubagentInfo> = l.agents.iter().flat_map(|d| agents_in(d, project)).collect();
    let rules = rules_of(&l);
    let targets = HarnessExtensionTargets { agents: targets_of(&l.agents), commands: targets_of(&l.commands) };
    agents.extend(l.more_agents);
    HarnessExtensions {
        plugins_how_to: l.plugins_how_to.map(String::from),
        targets,
        kind: agent.kind().to_string(),
        skills: l.skills.iter().flat_map(skills_in).collect(),
        rules,
        agents,
        commands: l.commands.iter().flat_map(|d| commands_in(d, project)).collect(),
        plugins: l.plugins,
    }
}

/// Only a rules file the listing names can be opened or saved — never an arbitrary path.
pub(super) fn listed_rules(agent: &dyn Agent, project: Option<&Path>, path: Option<&str>) -> ApiResult<PathBuf> {
    let path = path.filter(|p| !p.is_empty()).ok_or_else(|| HttpError::bad_request("path is required"))?;
    let l = agent.extensions(project);
    rules_of(&l)
        .iter()
        .find(|r| r.path == path)
        .map(|_| PathBuf::from(path))
        .ok_or_else(|| HttpError::new(403, "Not a rules file of this agent"))
}

// ---------- new subagents and commands, edits, the trash ----------

const MAX_ITEM_BODY: usize = 256 * 1024;
/// As the TS server's schema: at most this many characters (UTF-16 units) in a description.
const MAX_ITEM_DESCRIPTION: usize = 4000;

/// What a new subagent / command is made of (`POST /api/harness/subagents|commands`).
#[derive(serde::Deserialize)]
pub(super) struct ItemBody {
    name: String,
    description: String,
    body: String,
    scope: ItemScope,
    agents: Vec<String>,
    replace: Option<bool>,
}

#[derive(serde::Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(super) enum ItemScope {
    User,
    Project,
}

/// Subagents or commands.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ItemKind {
    Agents,
    Commands,
}

fn now_ms() -> u128 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0)
}

/// Move a subagent or command file into the hub trash (<data>/trash/extensions).
fn item_to_trash(data_dir: &Path, path: &Path, kind: &str) -> ApiResult<()> {
    let dir = data_dir.join("trash").join("extensions");
    std::fs::create_dir_all(&dir)?;
    let base = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let mut target = dir.join(format!("{}-{kind}-{base}", now_ms()));
    let mut i = 2;
    while target.exists() {
        target = dir.join(format!("{}-{kind}-{i}-{base}", now_ms()));
        i += 1;
    }
    if let Err(e) = std::fs::rename(path, &target) {
        if e.raw_os_error() != Some(libc::EXDEV) {
            return Err(e.into());
        }
        std::fs::copy(path, &target)?;
        std::fs::remove_file(path)?;
    }
    Ok(())
}

/// Plain words YAML reads as something else than the string (null, booleans in both YAML
/// versions, numbers).
const YAML_WORDS: [&str; 12] = ["null", "true", "false", "yes", "no", "on", "off", "y", "n", "nan", "inf", "infinity"];

/// A frontmatter value: plain only when YAML reads it back as the same string — it starts with
/// a letter (a leading `-` opens a list, a digit may be a number or a date) and is no YAML
/// word; JSON-quoted (valid YAML) otherwise. `yamlValue` in extensions.ts is the same.
pub(super) fn yaml_value(v: &str) -> String {
    let mut chars = v.chars();
    let plain = chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '_' | '.' | '/' | '-'))
        && !v.ends_with(' ')
        && !YAML_WORDS.iter().any(|w| w.eq_ignore_ascii_case(v));
    if plain { v.to_string() } else { serde_json::to_string(v).expect("json") }
}

/// A new subagent or command: `<name>.md` with frontmatter in the target folder of `scope`
/// of every picked agent. All targets are checked before any is written; an existing file is
/// replaced only with `replace` (the old one goes to the hub trash).
pub(super) fn create_item(data_dir: &Path, kind: ItemKind, b: ItemBody, project: Option<&Path>) -> ApiResult<()> {
    let name = b.name.trim();
    let name_ok = (1..=64).contains(&name.len()) && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if !name_ok {
        return Err(HttpError::bad_request("name: letters, digits, - and _ (at most 64)"));
    }
    if len(&b.description) > MAX_ITEM_DESCRIPTION {
        return Err(HttpError::bad_request(format!("description: Too big: expected string to have <={MAX_ITEM_DESCRIPTION} characters")));
    }
    let description = b.description.trim();
    if kind == ItemKind::Agents && description.is_empty() {
        return Err(HttpError::bad_request("description is required"));
    }
    if b.body.trim().is_empty() {
        return Err(HttpError::bad_request(if kind == ItemKind::Agents { "instructions are required" } else { "the prompt is required" }));
    }
    if b.body.len() > MAX_ITEM_BODY {
        return Err(HttpError::new(413, "body: at most 256 KB"));
    }
    if b.scope == ItemScope::Project && project.is_none() {
        return Err(HttpError::bad_request("Pick a project for a project subagent or command"));
    }
    if b.agents.is_empty() {
        return Err(HttpError::bad_request("Pick at least one agent"));
    }
    let what = if kind == ItemKind::Agents { "subagents" } else { "commands" };
    let scope = if b.scope == ItemScope::Project { ExtensionScope::Project } else { ExtensionScope::User };
    let mut seen: Vec<&str> = vec![];
    let mut files: Vec<(&'static str, PathBuf, String)> = vec![];
    // every file in the way is named: `replace` swaps them all
    let mut taken: Vec<(&'static str, String)> = vec![];
    for k in &b.agents {
        if seen.contains(&k.as_str()) {
            continue;
        }
        seen.push(k);
        let agent = crate::agents::get(k)?;
        let l = agent.extensions(project);
        let dirs = if kind == ItemKind::Agents { &l.agents } else { &l.commands };
        let Some(dir) = target_dir(dirs, scope) else {
            let pr = if b.scope == ItemScope::Project { "project " } else { "" };
            return Err(HttpError::bad_request(format!("{} has no {pr}{what}", agent.label())));
        };
        let file = dir.join(format!("{name}.md"));
        // a project's folder may be a symlink out of the project (a cloned repository): nothing is written through it
        if let (ExtensionScope::Project, Some(root)) = (scope, project)
            && !in_project(root, dir)
        {
            return Err(HttpError::new(409, format!("{} leads out of the project folder — the hub does not write there", p(dir))));
        }
        if file.exists() && b.replace != Some(true) {
            taken.push((agent.label(), p(&file)));
        }
        let fields: Vec<(&str, &str)> = match (kind, l.subagent_mode) {
            (ItemKind::Commands, _) if description.is_empty() => vec![],
            (ItemKind::Commands, _) => vec![("description", description)],
            (ItemKind::Agents, Some(mode)) => vec![("description", description), ("mode", mode)],
            (ItemKind::Agents, None) => vec![("name", name), ("description", description)],
        };
        let head = if fields.is_empty() {
            String::new()
        } else {
            let lines: Vec<String> = fields.iter().map(|(k, v)| format!("{k}: {}", yaml_value(v))).collect();
            format!("---\n{}\n---\n\n", lines.join("\n"))
        };
        files.push((agent.kind(), file, format!("{head}{}\n", b.body.trim())));
    }
    if let [(label, file)] = taken.as_slice() {
        return Err(HttpError::new(
            409,
            format!("{label} already has “{name}” ({file}) — pass replace to swap it (the old one goes to the hub trash)"),
        ));
    }
    if !taken.is_empty() {
        let labels: Vec<&str> = taken.iter().map(|(l, _)| *l).collect();
        let paths: Vec<&str> = taken.iter().map(|(_, f)| f.as_str()).collect();
        return Err(HttpError::new(
            409,
            format!(
                "{} already have “{name}” ({}) — pass replace to swap them (the old ones go to the hub trash)",
                labels.join(", "),
                paths.join(", ")
            ),
        ));
    }
    for (k, file, text) in files {
        if file.exists() {
            item_to_trash(data_dir, &file, k)?;
        }
        write_config(&file, &text, false)?;
    }
    Ok(())
}

/// A subagent or command markdown file of the agent's user or project folders (the only
/// ones it may change).
pub(super) fn writable_item(agent: &dyn Agent, project: Option<&Path>, path: Option<&str>) -> ApiResult<PathBuf> {
    let path = path.filter(|p| !p.is_empty()).ok_or_else(|| HttpError::bad_request("path is required"))?;
    let ext = extensions_of(agent, project);
    let scope = ext
        .agents
        .iter()
        .find(|x| x.path == path)
        .map(|x| x.scope)
        .or_else(|| ext.commands.iter().find(|x| x.path == path).map(|x| x.scope));
    match scope {
        Some(s) if s != ExtensionScope::Plugin && path.ends_with(".md") => Ok(PathBuf::from(path)),
        _ => Err(HttpError::new(403, "Not a subagent or command file of this agent")),
    }
}

pub(super) fn delete_item(data_dir: &Path, agent: &dyn Agent, project: Option<&Path>, path: Option<&str>) -> ApiResult<()> {
    let file = writable_item(agent, project, path)?;
    if file.exists() {
        item_to_trash(data_dir, &file, agent.kind())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The same table as `YAML_VECTORS` in mcp-extensions.test.ts, where a YAML parser reads
    /// every written value back as the same string: the two servers write the same files.
    #[test]
    fn yaml_value_vectors() {
        let vectors = [
            ("tester", "tester"),
            ("Ship it", "Ship it"),
            ("code-reviewer_2", "code-reviewer_2"),
            ("docs/api v1.2", "docs/api v1.2"),
            ("Writes tests: unit first", "\"Writes tests: unit first\""),
            ("- reviews code", "\"- reviews code\""),
            ("-", "\"-\""),
            ("-foo", "\"-foo\""),
            ("_private", "\"_private\""),
            ("null", "\"null\""),
            ("Null", "\"Null\""),
            ("true", "\"true\""),
            ("FALSE", "\"FALSE\""),
            ("yes", "\"yes\""),
            ("No", "\"No\""),
            ("on", "\"on\""),
            ("off", "\"off\""),
            ("y", "\"y\""),
            ("n", "\"n\""),
            ("123", "\"123\""),
            ("1.5", "\"1.5\""),
            ("1e3", "\"1e3\""),
            ("0x1F", "\"0x1F\""),
            ("2024-01-01", "\"2024-01-01\""),
            ("nan", "\"nan\""),
            ("trailing ", "\"trailing \""),
            ("two\nlines", "\"two\\nlines\""),
            ("--- x", "\"--- x\""),
            ("say \"hi\" # now", "\"say \\\"hi\\\" # now\""),
            ("", "\"\""),
        ];
        for (value, written) in vectors {
            assert_eq!(yaml_value(value), written, "{value:?}");
        }
    }

    #[test]
    fn a_project_file_that_leads_out_of_the_project_is_not_listed() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let (project, outside) = (tmp.path().join("project"), tmp.path().join("outside"));
        let agents = project.join(".claude").join("agents");
        std::fs::create_dir_all(&agents).expect("agents");
        std::fs::create_dir_all(outside.join("shared")).expect("outside");
        std::fs::write(agents.join("own.md"), "---\nname: own\n---\n").expect("own");
        std::fs::write(outside.join("secret.md"), "---\nname: secret\n---\n").expect("secret");
        std::fs::write(outside.join("shared").join("far.md"), "x").expect("far");
        std::os::unix::fs::symlink(outside.join("secret.md"), agents.join("leak.md")).expect("link");
        std::os::unix::fs::symlink(agents.join("own.md"), agents.join("alias.md")).expect("alias");
        std::os::unix::fs::symlink(outside.join("shared"), agents.join("ns")).expect("dir link");

        let dir: Dir = (agents.clone(), ExtensionScope::Project);
        let listed = |root: Option<&Path>| agents_in(&dir, root).into_iter().map(|a| a.path).collect::<Vec<_>>();
        assert_eq!(listed(Some(&project)), [p(&agents.join("alias.md")), p(&agents.join("own.md"))], "a link inside the project is fine");
        assert_eq!(commands_in(&dir, Some(&project)).len(), 2, "neither the linked file nor the linked folder's files");
        // a user folder is the person's own: links out of it are theirs
        let user: Dir = (agents.clone(), ExtensionScope::User);
        assert_eq!(agents_in(&user, Some(&project)).len(), 3);
        assert_eq!(commands_in(&user, Some(&project)).len(), 4);

        assert!(in_project(&project, &agents.join("new.md")), "a file not written yet");
        assert!(!in_project(&project, &agents.join("ns").join("new.md")));
        assert!(!in_project(&project, &outside));
    }
}
