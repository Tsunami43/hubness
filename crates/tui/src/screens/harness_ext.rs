//! An agent's extensions inside its Harness tab (the web app's Extensions card): skills,
//! rules files, subagents, commands and plugins read from the agent's own folders (and a
//! picked project's). `e` on a rules file opens it in the editor (Vim keys, `:w` / Ctrl+S
//! save, `:q` / Esc close); only files the hub listed can be opened or saved.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use edtui::clipboard::InternalClipboard;
use edtui::{EditorEventHandler, EditorMode, EditorState, EditorTheme, EditorView, LineNumbers, Lines};
use hubness_core::{ExtensionScope, HarnessExtensions, RulesFileContent};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{List, ListItem, Paragraph, Wrap};

use super::kit::{Nav, click_items, click_select, clicked_row, s};
use crate::core::{Action, Ctx, Handled, Reply};
use crate::ui::{Theme, block};

/// The sections after the overview, with their keys in the extensions response.
pub const SECTIONS: [(&str, &str); 5] =
    [("Skills", "skills"), ("Rules", "rules"), ("Agents", "agents"), ("Commands", "commands"), ("Plugins", "plugins")];

struct RulesEditor {
    path: String,
    state: EditorState,
    handler: EditorEventHandler,
    original: String,
}

impl RulesEditor {
    fn new(path: &str, content: &str) -> Self {
        let mut state = EditorState::new(Lines::from(content));
        state.set_clipboard(InternalClipboard::default());
        state.mode = EditorMode::Normal;
        Self { path: path.to_string(), state, handler: EditorEventHandler::vim_mode(), original: content.to_string() }
    }

    fn text(&self) -> String {
        self.state.lines.flatten(&Some('\n')).into_iter().collect()
    }

    fn dirty(&self) -> bool {
        self.text() != self.original
    }
}

/// A path with the home folder shown as `~`.
pub fn tilde(path: &str) -> String {
    match std::env::var("HOME") {
        Ok(h) if !h.is_empty() && path.starts_with(&format!("{h}/")) => format!("~{}", &path[h.len()..]),
        _ => path.to_string(),
    }
}

/// One listed item of any section, as the list and the details show it.
#[derive(Clone, Default)]
struct Item {
    /// The name (a rules file: its label).
    name: String,
    description: String,
    path: String,
    scope: &'static str,
    model: Option<String>,
    version: Option<String>,
    /// Rules files: whether it exists and its size.
    exists: bool,
    size: u64,
    /// Plugins: turned on.
    enabled: bool,
}

impl Item {
    fn new(name: &str, description: &str, path: &str, scope: ExtensionScope) -> Self {
        Item { name: name.into(), description: description.into(), path: path.into(), scope: scope.as_str(), ..Default::default() }
    }
}

/// The items of section `section` (an index of SECTIONS).
fn items_of(ext: &HarnessExtensions, section: usize) -> Vec<Item> {
    match SECTIONS.get(section).map_or("skills", |(_, k)| *k) {
        "rules" => ext.rules.iter().map(|r| Item { exists: r.exists, size: r.size, ..Item::new(&r.label, "", &r.path, r.scope) }).collect(),
        "agents" => {
            ext.agents.iter().map(|a| Item { model: a.model.clone(), ..Item::new(&a.name, &a.description, &a.path, a.scope) }).collect()
        }
        "commands" => ext.commands.iter().map(|c| Item::new(&c.name, &c.description, &c.path, c.scope)).collect(),
        "plugins" => ext
            .plugins
            .iter()
            .map(|p| Item { version: p.version.clone(), enabled: p.enabled, ..Item::new(&p.name, "", &p.path, p.scope) })
            .collect(),
        _ => ext.skills.iter().map(|s| Item::new(&s.name, &s.description, &s.path, s.scope)).collect(),
    }
}

/// What comes back to the view: its loads and saves, and the answers of its prompts.
pub enum ExtTask {
    /// The extensions read with this project picked (`None` — the user's own folders).
    Loaded(Option<String>, Box<anyhow::Result<HarnessExtensions>>),
    /// The picked project (`<id>\u{1f}<name>`, `""` for none); `None` when cancelled.
    Project(Option<String>),
    RulesOpened(anyhow::Result<RulesFileContent>),
    /// The file at this path saved (or not).
    RulesSaved(String, anyhow::Result<RulesFileContent>),
    EditorCommand(Option<String>),
    Discard(bool),
}

pub struct ExtView {
    kind: String,
    data: Option<HarnessExtensions>,
    error: Option<String>,
    nav: Nav,
    project: Option<(String, String)>,
    editor: Option<RulesEditor>,
    /// `:wq`: the editor closes once its save is answered — a refused save keeps the text.
    close_after_save: bool,
    pub loaded: bool,
}

impl ExtView {
    pub fn new(kind: &str) -> Self {
        Self {
            kind: kind.to_string(),
            data: None,
            error: None,
            nav: Nav::default(),
            project: None,
            editor: None,
            close_after_save: false,
            loaded: false,
        }
    }

    /// The kind and the picked project, for a call in the background.
    fn scope(&self) -> (String, Option<String>) {
        (self.kind.clone(), self.project.as_ref().map(|(id, _)| id.clone()))
    }

    pub fn load(&mut self, ctx: &Ctx) {
        self.loaded = true;
        let (kind, project) = self.scope();
        let asked = project.clone();
        ctx.call(move |c| async move { Box::new(c.extensions(&kind, project.as_deref()).await) }, move |r| ExtTask::Loaded(asked, r));
    }

    pub fn editing(&self) -> bool {
        self.editor.is_some()
    }

    fn items(&self, section: usize) -> Vec<Item> {
        self.data.as_ref().map(|d| items_of(d, section)).unwrap_or_default()
    }

    /// Counts for the section pills.
    pub fn count(&self, section: usize) -> Option<usize> {
        let data = self.data.as_ref()?;
        Some(if SECTIONS[section].1 == "rules" { data.rules.iter().filter(|r| r.exists).count() } else { items_of(data, section).len() })
    }

    fn open_rules(&self, ctx: &mut Ctx) {
        let Some(r) = self.nav.selected().and_then(|i| self.items(1).get(i).cloned()) else { return };
        let (kind, project) = self.scope();
        ctx.call(move |c| async move { c.rules(&kind, &r.path, project.as_deref()).await }, ExtTask::RulesOpened);
    }

    fn save(&self, ctx: &mut Ctx) {
        let Some(ed) = &self.editor else { return };
        let ((kind, project), path, content) = (self.scope(), ed.path.clone(), ed.text());
        let saved = path.clone();
        ctx.call(
            move |c| async move { c.save_rules(&kind, &path, &content, project.as_deref()).await },
            move |r| ExtTask::RulesSaved(saved, r),
        );
    }

    fn details(&self, section: usize, ctx: &mut Ctx) {
        let Some(it) = self.nav.selected().and_then(|i| self.items(section).get(i).cloned()) else { return };
        if SECTIONS[section].1 == "rules" {
            return self.open_rules(ctx);
        }
        let mut text = String::new();
        if !it.description.is_empty() {
            text.push_str(&it.description);
            text.push_str("\n\n");
        }
        if let Some(m) = &it.model {
            text.push_str(&format!("model: {m}\n"));
        }
        if let Some(v) = &it.version {
            text.push_str(&format!("version: {v}\n"));
        }
        text.push_str(&format!("scope: {}\n{}", it.scope, tilde(&it.path)));
        ctx.message(it.name, text);
    }

    pub fn actions(&self, section: usize) -> Vec<Action> {
        if self.editor.is_some() {
            return vec![];
        }
        let mut a = vec![Action::new("P", "Show a project's extensions too")];
        if SECTIONS.get(section).is_some_and(|(_, k)| *k == "rules") {
            a.insert(0, Action::new("e", "Edit the rules file"));
        }
        a
    }

    /// A screen action of the section; `true` when it was one.
    pub fn on_action(&mut self, key: &str, section: usize, ctx: &mut Ctx) -> bool {
        if self.editor.is_some() {
            match key {
                ":w" | "Ctrl+S" => self.save(ctx),
                ":q" => self.editor_command("q", ctx),
                _ => return false,
            }
            return true;
        }
        match key {
            "e" if SECTIONS.get(section).is_some_and(|(_, k)| *k == "rules") => self.open_rules(ctx),
            "P" => {
                let mut items = vec![("".to_string(), "No project — the user's own folders".to_string())];
                items.extend(
                    ctx.shared
                        .projects
                        .iter()
                        .filter(|p| p["kind"] == "normal")
                        .map(|p| (format!("{}\u{1f}{}", s(&p["id"], ""), s(&p["name"], "")), s(&p["name"], "").to_string())),
                );
                ctx.pick(Reply::text(ExtTask::Project), "Show a project's extensions too", items);
            }
            _ => return false,
        }
        true
    }

    pub fn on_key(&mut self, k: KeyEvent, section: usize, ctx: &mut Ctx) -> Handled {
        if self.editor.is_some() {
            return self.editor_key(k, ctx);
        }
        let n = self.items(section).len();
        if self.nav.key(&k, n) {
            return Handled::Yes;
        }
        match k.code {
            KeyCode::Enter => self.details(section, ctx),
            _ => return Handled::No,
        }
        Handled::Yes
    }

    pub fn reset_selection(&mut self) {
        self.nav.reset();
    }

    fn editor_command(&mut self, cmd: &str, ctx: &mut Ctx) {
        let dirty = self.editor.as_ref().is_some_and(RulesEditor::dirty);
        match cmd.trim() {
            "w" => self.save(ctx),
            "wq" | "x" => {
                if dirty {
                    // closed by the answer: a save the hub refuses leaves the text in the editor
                    self.close_after_save = true;
                    self.save(ctx);
                } else {
                    self.editor = None;
                }
            }
            "q" if dirty => ctx.error("unsaved changes — :w to save, :q! to discard"),
            "q" | "q!" => self.editor = None,
            "" => {}
            other => ctx.error(format!("not an editor command: :{other}")),
        }
    }

    fn editor_key(&mut self, k: KeyEvent, ctx: &mut Ctx) -> Handled {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let normal = self.editor.as_ref().is_some_and(|e| e.state.mode == EditorMode::Normal);
        match k.code {
            KeyCode::Char('s') if ctrl => self.save(ctx),
            KeyCode::Char(':') if normal => ctx.prompt(Reply::text(ExtTask::EditorCommand), ":", ""),
            KeyCode::Esc if normal => {
                if self.editor.as_ref().is_some_and(RulesEditor::dirty) {
                    ctx.confirm(Reply::yes(ExtTask::Discard), "Unsaved changes", "Discard the unsaved changes of this file?", true);
                } else {
                    self.editor = None;
                }
            }
            _ => {
                if let Some(ed) = self.editor.as_mut() {
                    ed.handler.on_key_event(k, &mut ed.state);
                }
            }
        }
        Handled::Yes
    }

    pub fn on_paste(&mut self, text: &str) {
        if let Some(ed) = self.editor.as_mut() {
            ed.handler.on_paste_event(text.to_string(), &mut ed.state);
        }
    }

    /// The status line mode while the editor is open.
    pub fn mode(&self) -> Option<&'static str> {
        Some(match self.editor.as_ref()?.state.mode {
            EditorMode::Insert => "INSERT",
            EditorMode::Visual => "VISUAL",
            _ => "EDIT",
        })
    }

    pub fn hints(&self) -> Option<Vec<(String, String)>> {
        self.editor.as_ref()?;
        Some(vec![
            (":w".into(), "save".into()),
            (":q".into(), "close".into()),
            ("i".into(), "type".into()),
            ("Esc".into(), "normal".into()),
        ])
    }

    /// `section`: the section on display (an index of SECTIONS; `None` — the overview).
    pub fn on_msg(&mut self, task: ExtTask, section: Option<usize>, ctx: &mut Ctx) {
        match task {
            // an answer for a project picked before the current one is not this list
            ExtTask::Loaded(project, _) if project != self.scope().1 => {}
            ExtTask::Loaded(_, r) => match *r {
                Ok(v) => {
                    self.data = Some(v);
                    self.error = None;
                }
                Err(e) => self.error = Some(e.to_string()),
            },
            ExtTask::Project(Some(id)) => {
                self.project = id.split_once('\u{1f}').map(|(i, n)| (i.to_string(), n.to_string()));
                self.nav.reset();
                self.load(ctx);
            }
            ExtTask::Project(None) => {}
            ExtTask::RulesOpened(Ok(v)) => {
                // the user left Rules before the file came: an editor nobody sees would take the keys
                if section.and_then(|i| SECTIONS.get(i)).is_none_or(|(_, k)| *k != "rules") {
                    return;
                }
                self.close_after_save = false;
                self.editor = Some(RulesEditor::new(&v.path, &v.content));
                ctx.info("i / a / o type · Esc stops typing · :w or Ctrl+S saves · :q closes");
            }
            ExtTask::RulesSaved(path, Ok(_)) => {
                let close = std::mem::take(&mut self.close_after_save);
                if self.editor.as_ref().is_some_and(|ed| ed.path == path) {
                    if close {
                        self.editor = None;
                    } else if let Some(ed) = &mut self.editor {
                        ed.original = ed.text();
                    }
                }
                ctx.info("saved");
                self.load(ctx);
            }
            ExtTask::RulesSaved(_, Err(e)) => {
                // not saved: the editor stays open with the text
                self.close_after_save = false;
                ctx.error(e);
            }
            ExtTask::RulesOpened(Err(e)) => ctx.error(e),
            ExtTask::EditorCommand(Some(cmd)) => self.editor_command(&cmd, ctx),
            ExtTask::EditorCommand(None) => {}
            ExtTask::Discard(yes) => {
                if yes {
                    self.editor = None;
                }
            }
        }
    }

    /// A click on a row of the list; `true` when it was one.
    pub fn on_click(&mut self, id: &str, section: usize, ctx: &mut Ctx) -> bool {
        let Some(i) = clicked_row(id, "ext") else { return false };
        if click_select(&mut self.nav.state, i) {
            self.details(section, ctx);
        }
        true
    }

    pub fn draw(&mut self, f: &mut Frame, area: Rect, section: usize, ctx: &Ctx) {
        let t = Theme::get();
        if let Some(ed) = &mut self.editor {
            let dirty = if ed.dirty() { " ● unsaved" } else { "" };
            let mode = match ed.state.mode {
                EditorMode::Insert => "INSERT",
                EditorMode::Visual => "VISUAL",
                _ => "NORMAL",
            };
            let theme = EditorTheme::default()
                .base(Style::default().bg(t.bg).fg(t.fg))
                .cursor_style(Style::default().bg(t.accent).fg(t.bg))
                .selection_style(Style::default().bg(t.selection))
                .line_numbers_style(t.muted_style())
                .hide_status_line()
                .block(block(format!("{}{dirty}  [{mode}]", tilde(&ed.path)), true));
            let view = EditorView::new(&mut ed.state)
                .theme(theme)
                .line_numbers(LineNumbers::Absolute)
                .wrap(true)
                .syntax_highlighter(crate::ui::code::editor_highlighter("md"));
            f.render_widget(view, area);
            return;
        }
        let (label, key) = SECTIONS[section];
        let project = self.project.as_ref().map(|(_, n)| format!(" · project {n}")).unwrap_or_default();
        let hint = if key == "rules" { "Enter / e edit · P project" } else { "Enter details · P project" };
        let title = format!("{label}{project} — {hint}");
        if self.data.is_none() {
            let msg = self.error.clone().unwrap_or_else(|| "Loading…".into());
            f.render_widget(Paragraph::new(msg).wrap(Wrap { trim: false }).block(block(title, true)), area);
            return;
        }
        let items = self.items(section);
        if items.is_empty() {
            let empty = match key {
                "skills" => "No skills found.",
                "agents" => "No subagents found.",
                "commands" => "No custom commands found.",
                "plugins" => "No plugins installed.",
                _ => "No rules files.",
            };
            f.render_widget(Paragraph::new(Line::styled(format!(" {empty}"), t.muted_style())).block(block(title, true)), area);
            return;
        }
        let width = area.width.saturating_sub(6) as usize;
        let short = |x: &str| -> String {
            let one = x.replace('\n', " ");
            if one.chars().count() > width { format!("{}…", one.chars().take(width.saturating_sub(1)).collect::<String>()) } else { one }
        };
        let list: Vec<ListItem> = items
            .iter()
            .map(|it| {
                let scope = it.scope;
                let scope_style = match scope {
                    "project" => t.accent_style(),
                    "plugin" => Style::default().fg(t.warn),
                    _ => t.muted_style(),
                };
                let (name, sub) = if key == "rules" {
                    let state = if it.exists { format!("{} B", it.size) } else { "not created yet".into() };
                    (it.name.clone(), format!("{state} · {}", tilde(&it.path)))
                } else if key == "plugins" {
                    let on = if it.enabled { "enabled" } else { "disabled" };
                    let ver = it.version.as_deref().map(|v| format!(" {v}")).unwrap_or_default();
                    (format!("{}{ver}", it.name), format!("{on} · {}", tilde(&it.path)))
                } else {
                    let prefix = if key == "commands" { "/" } else { "" };
                    let model = it.model.as_deref().map(|m| format!("  [{m}]")).unwrap_or_default();
                    (
                        format!("{prefix}{}{model}", it.name),
                        if it.description.is_empty() { tilde(&it.path) } else { it.description.clone() },
                    )
                };
                ListItem::new(Text::from(vec![
                    Line::from(vec![Span::styled(format!(" {name}"), t.bold()), Span::styled(format!("  {scope}"), scope_style)]),
                    Line::styled(format!("   {}", short(&sub)), t.muted_style()),
                ]))
            })
            .collect();
        self.nav.clamp(list.len());
        f.render_stateful_widget(List::new(list).block(block(title, true)).highlight_style(t.selected()), area, &mut self.nav.state);
        click_items(ctx, "ext", area, true, &self.nav.state, &vec![2; items.len()]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::test_ctx;

    const RULES: usize = 1;

    fn file(path: &str) -> RulesFileContent {
        RulesFileContent { path: path.into(), exists: true, content: "old".into() }
    }

    fn extensions(skill: &str) -> HarnessExtensions {
        serde_json::from_value(serde_json::json!({
            "kind": "codex", "skills": [{ "name": skill, "description": "", "path": "/s", "scope": "user" }],
            "rules": [], "agents": [], "commands": [], "plugins": []
        }))
        .expect("extensions as a hub before 0.5 sends them")
    }

    #[test]
    fn a_rules_file_opens_only_in_the_section_it_was_asked_from() {
        assert_eq!(SECTIONS[RULES].1, "rules");
        let mut ctx = test_ctx();
        let mut view = ExtView::new("codex");
        // `e` on a rules file, then `[` `[` to the overview before the file came
        view.on_msg(ExtTask::RulesOpened(Ok(file("/r/AGENTS.md"))), None, &mut ctx);
        assert!(!view.editing(), "no editor behind the overview, taking the keys");
        view.on_msg(ExtTask::RulesOpened(Ok(file("/r/AGENTS.md"))), Some(0), &mut ctx);
        assert!(!view.editing(), "nor over another section");
        view.on_msg(ExtTask::RulesOpened(Ok(file("/r/AGENTS.md"))), Some(RULES), &mut ctx);
        assert!(view.editing());
    }

    #[tokio::test]
    async fn wq_closes_the_rules_editor_only_after_the_save_answered() {
        let mut ctx = test_ctx();
        let mut view = ExtView::new("codex");
        view.on_msg(ExtTask::RulesOpened(Ok(file("/r/AGENTS.md"))), Some(RULES), &mut ctx);
        view.editor.as_mut().expect("the editor").state = EditorState::new(Lines::from("mine"));
        view.editor_command("wq", &mut ctx);
        assert!(view.editing(), "open while the save is on its way");
        view.on_msg(ExtTask::RulesSaved("/r/AGENTS.md".into(), Err(anyhow::anyhow!("403: not a rules file"))), Some(RULES), &mut ctx);
        assert!(view.editing(), "a refused save keeps the text");
        assert_eq!(view.editor.as_ref().map(RulesEditor::text).as_deref(), Some("mine"));
        view.editor_command("wq", &mut ctx);
        view.on_msg(ExtTask::RulesSaved("/r/AGENTS.md".into(), Ok(file("/r/AGENTS.md"))), Some(RULES), &mut ctx);
        assert!(!view.editing());
        // `:w` keeps it open
        view.on_msg(ExtTask::RulesOpened(Ok(file("/r/AGENTS.md"))), Some(RULES), &mut ctx);
        view.editor.as_mut().expect("the editor").state = EditorState::new(Lines::from("mine"));
        view.editor_command("w", &mut ctx);
        view.on_msg(ExtTask::RulesSaved("/r/AGENTS.md".into(), Ok(file("/r/AGENTS.md"))), Some(RULES), &mut ctx);
        assert!(view.editing() && !view.editor.as_ref().is_some_and(RulesEditor::dirty));
    }

    #[tokio::test]
    async fn the_list_of_another_project_is_dropped() {
        let mut ctx = test_ctx();
        let mut view = ExtView::new("codex");
        view.project = Some(("b".into(), "B".into()));
        view.on_msg(ExtTask::Loaded(Some("b".into()), Box::new(Ok(extensions("of-b")))), Some(0), &mut ctx);
        view.on_msg(ExtTask::Loaded(Some("a".into()), Box::new(Ok(extensions("of-a")))), Some(0), &mut ctx);
        view.on_msg(ExtTask::Loaded(None, Box::new(Err(anyhow::anyhow!("gone")))), Some(0), &mut ctx);
        assert_eq!(view.data.as_ref().map(|d| d.skills[0].name.as_str()), Some("of-b"));
        assert!(view.error.is_none());
    }
}
