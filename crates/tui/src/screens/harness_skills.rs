//! Harness → Skills (the web app's Skills page): skills × agents, read from each agent's
//! skills folders. The first column is the skill (Enter or `v` shows its SKILL.md), the
//! others are the agents: Enter copies the skill into that agent's folder or moves the
//! agent's copy into the hub trash. `n` writes a new skill, `i` imports skills from a git
//! repository, `x` removes a skill from every agent. Project and plugin skills are read-only.

use crossterm::event::{KeyCode, KeyEvent};
use hubness_core::{
    ExtensionScope, SkillAgentInfo, SkillContent, SkillCreateInput, SkillImportInput, SkillImportPreview, SkillRow, SkillsResponse,
};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{List, ListItem, Paragraph, Wrap};

use super::harness_ext::tilde;
use super::kit::{MultiPick, Nav, TextView, click_items, click_select, clicked_row, s};
use crate::core::{Action, Ctx, Handled, Hit, Msg, Reply, Screen};
use crate::ui::theme::icon;
use crate::ui::{Theme, block};

/// What the tab is, in plain words (the line under the tab bar).
pub const SKILLS_HELP: &str = "Packaged instructions (a folder with SKILL.md). Only the name and description sit in the agent's context; the agent loads a skill by itself when it fits the task. Viewing one here does not load it anywhere.";

/// A skill being written through prompts.
#[derive(Default, Clone)]
struct NewSkill {
    name: String,
    description: String,
    body: String,
}

/// A write that may answer 409 (an existing different skill): kept to send again with
/// `replace` when confirmed.
#[derive(Clone)]
enum Write {
    Create(SkillCreateInput),
    Import(SkillImportInput),
}

/// What comes back to the tab, by job: the matrix and its changes, SKILL.md, writing a new
/// skill and importing from git.
enum Task {
    /// The matrix read with this project picked (`None` — user folders only).
    Loaded(Option<String>, anyhow::Result<SkillsResponse>),
    /// Connect, disconnect or delete: the matrix after the change, for the project it was
    /// asked with.
    Changed(Option<String>, anyhow::Result<SkillsResponse>),
    /// A skill written (`imported == false`) or skills imported.
    Written {
        imported: bool,
        project: Option<String>,
        result: anyhow::Result<SkillsResponse>,
    },
    ConfirmReplace(bool),
    /// SKILL.md for the view opened as number `.0` (an earlier one's answer is dropped).
    Viewed(u64, anyhow::Result<SkillContent>),
    /// The picked project (`<id>\u{1f}<name>`, `""` for none).
    Project(Option<String>),
    ConfirmDelete(String, bool),
    /// An answer of the new-skill prompts.
    New(NewStep, Option<String>),
    /// An answer of the import prompts.
    Import(ImportStep, Option<String>),
    Previewed(anyhow::Result<SkillImportPreview>),
}

#[derive(Clone, Copy)]
enum NewStep {
    Name,
    Description,
    Body,
    Agents,
}

#[derive(Clone, Copy)]
enum ImportStep {
    Url,
    Skills,
    Agents,
}

fn new_step(step: NewStep) -> Reply {
    Reply::text(move |a| Task::New(step, a))
}

fn import_step(step: ImportStep) -> Reply {
    Reply::text(move |a| Task::Import(step, a))
}

#[derive(Default)]
pub struct SkillsTab {
    data: Option<SkillsResponse>,
    error: Option<String>,
    nav: Nav,
    /// The column under the cursor: 0 — the skill itself, 1… — the agents.
    col: usize,
    project: Option<(String, String)>,
    draft: NewSkill,
    /// The last write (sent again with `replace: true` when it answers 409 and that is confirmed).
    retry: Option<Write>,
    /// The import being set up: its preview, then the skills and agents chosen.
    preview: Option<SkillImportPreview>,
    pick_skills: MultiPick,
    pick_agents: MultiPick,
    /// SKILL.md open over the matrix.
    viewer: Option<TextView>,
    /// How many times SKILL.md was opened: the answer of the last one is the one shown.
    views: u64,
}

const NAME_W: usize = 28;
const CELL_W: usize = 13;

impl SkillsTab {
    pub fn new() -> Self {
        Self::default()
    }

    fn project_id(&self) -> Option<String> {
        self.project.as_ref().map(|(id, _)| id.clone())
    }

    fn load(&self, ctx: &Ctx) {
        let project = self.project_id();
        let asked = project.clone();
        ctx.call(move |c| async move { c.skills(project.as_deref()).await }, move |r| Task::Loaded(asked, r));
    }

    /// The message of a change's answer: the matrix of the project picked when it was asked.
    fn changed(&self) -> impl FnOnce(anyhow::Result<SkillsResponse>) -> Task + Send + 'static {
        let asked = self.project_id();
        move |r| Task::Changed(asked, r)
    }

    fn skills(&self) -> &[SkillRow] {
        self.data.as_ref().map_or(&[], |d| &d.skills)
    }

    fn agents(&self) -> &[SkillAgentInfo] {
        self.data.as_ref().map_or(&[], |d| &d.agents)
    }

    fn selected(&self) -> Option<SkillRow> {
        self.nav.selected().and_then(|i| self.skills().get(i).cloned())
    }

    fn move_col(&mut self, d: isize) {
        let n = self.agents().len() + 1;
        self.col = (self.col as isize + d).rem_euclid(n as isize) as usize;
    }

    /// The agents the hub can write skills for, as picker items (the others marked).
    fn agent_items(&self) -> Vec<(String, String)> {
        self.agents()
            .iter()
            .map(|a| {
                let (kind, label) = (a.kind.as_str(), a.label.as_str());
                if a.supported {
                    (kind.to_string(), format!("{label}  {}", tilde(a.dir.as_deref().unwrap_or_default())))
                } else {
                    (format!("!{kind}"), format!("{label} — the hub doesn't know its skills folder"))
                }
            })
            .collect()
    }

    fn view(&mut self, ctx: &mut Ctx) {
        let Some(skill) = self.selected() else { return };
        let name = skill.name.clone();
        let agent = (self.col > 0).then(|| self.agents().get(self.col - 1).map(|a| a.kind.clone())).flatten();
        let agent = agent.filter(|a| skill.agents.get(a).is_some_and(Option::is_some));
        let project = self.project_id();
        self.viewer = Some(TextView::new(format!("SKILL.md · {name} (read-only)"), false));
        self.views += 1;
        let view = self.views;
        ctx.call(move |c| async move { c.skill(&name, agent.as_deref(), project.as_deref()).await }, move |r| Task::Viewed(view, r));
    }

    /// Enter on a cell: copy the skill to the agent, or move the agent's copy to the trash.
    fn toggle(&mut self, ctx: &mut Ctx) {
        if self.col == 0 {
            return self.view(ctx);
        }
        let (Some(skill), Some(agent)) = (self.selected(), self.agents().get(self.col - 1).cloned()) else { return };
        let (name, kind, label) = (skill.name.as_str(), agent.kind.as_str(), agent.label.as_str());
        let (n, k, project) = (name.to_string(), kind.to_string(), self.project_id());
        match skill.agents.get(kind).copied().flatten() {
            Some(scope @ (ExtensionScope::Project | ExtensionScope::Plugin)) => {
                let from = skill.entries.iter().find(|e| e.agent == kind && e.scope == scope).map(|e| tilde(&e.path)).unwrap_or_default();
                ctx.info(format!(
                    "{name} comes from {} ({from}) — read-only here",
                    if scope == ExtensionScope::Plugin { "a plugin" } else { "the project" }
                ));
            }
            Some(ExtensionScope::Unknown) => {
                ctx.info(format!("{name} is there for {label} in a way this TUI doesn't know: use the web app"))
            }
            Some(ExtensionScope::User) => {
                ctx.info(format!("moving {name} of {label} to the hub trash…"));
                ctx.call(move |c| async move { c.skill_disconnect(&n, &k, project.as_deref()).await }, self.changed());
            }
            None => {
                if !agent.supported {
                    return ctx.error(format!("{label}: the hub doesn't know where this agent keeps skills"));
                }
                ctx.info(format!("copying {name} to {label}…"));
                ctx.call(move |c| async move { c.skill_connect(&n, &k, project.as_deref()).await }, self.changed());
            }
        }
    }

    /// A write that may answer 409 (an existing different skill): kept to retry with `replace`.
    fn write(&mut self, w: Write, ctx: &mut Ctx) {
        self.retry = Some(w.clone());
        self.send_write(w, ctx);
    }

    fn send_write(&self, w: Write, ctx: &mut Ctx) {
        let project = self.project_id();
        let asked = project.clone();
        match w {
            Write::Create(input) => ctx.call(
                move |c| async move { c.skill_create(&input, project.as_deref()).await },
                move |result| Task::Written { imported: false, project: asked, result },
            ),
            Write::Import(input) => ctx.call(
                move |c| async move { c.skill_import(&input, project.as_deref()).await },
                move |result| Task::Written { imported: true, project: asked, result },
            ),
        }
    }

    // ---------- answers, by job ----------

    fn on_written(&mut self, imported: bool, project: Option<String>, result: anyhow::Result<SkillsResponse>, ctx: &mut Ctx) {
        match result {
            Ok(v) => {
                if project == self.project_id() {
                    self.data = Some(v);
                }
                self.retry = None;
                ctx.info(if imported { "skills imported" } else { "skill written" });
            }
            Err(e) if e.to_string().starts_with("409:") => {
                let msg = e.to_string().trim_start_matches("409:").trim().to_string();
                ctx.confirm(Reply::yes(Task::ConfirmReplace), "Replace skill", format!("{msg}\n\nReplace it?"), true);
            }
            Err(e) => ctx.error(e),
        }
    }

    fn on_viewed(&mut self, result: anyhow::Result<SkillContent>, ctx: &mut Ctx) {
        match result {
            Ok(v) => {
                let mut text = v.content;
                let files: Vec<String> = v.files.iter().map(|f| format!("  {} ({} B)", f.path, f.size)).collect();
                text.push_str(&format!("\n\n──── {} · {} · {}\n{}", v.agent, v.scope.as_str(), tilde(&v.path), files.join("\n")));
                if let Some(view) = &mut self.viewer {
                    view.set(text);
                }
            }
            Err(e) => {
                self.viewer = None;
                ctx.error(e);
            }
        }
    }

    /// Writing a new skill: name, description, instructions, agents.
    fn on_new(&mut self, step: NewStep, answer: String, ctx: &mut Ctx) {
        match step {
            NewStep::Name => {
                self.draft.name = answer.trim().to_string();
                if !self.draft.name.is_empty() {
                    ctx.prompt(new_step(NewStep::Description), "Description: what it does and when the agent should use it", "");
                }
            }
            NewStep::Description => {
                self.draft.description = answer.trim().to_string();
                ctx.prompt_multiline(new_step(NewStep::Body), "Instructions (markdown; Alt+Enter for a new line, Enter saves)", "");
            }
            NewStep::Body => {
                self.draft.body = answer;
                let items = self.agent_items();
                let chosen = items.iter().filter(|(k, _)| !k.starts_with('!')).map(|(k, _)| k.clone()).collect();
                self.pick_agents = MultiPick::new(new_step(NewStep::Agents), format!("Write {} for", self.draft.name), items, chosen);
                self.pick_agents.open(ctx, 0);
            }
            NewStep::Agents => {
                if self.pick_agents.answer(Some(answer), ctx) != Some(true) {
                    return;
                }
                let d = std::mem::take(&mut self.draft);
                ctx.info(format!("writing {}…", d.name));
                let input = SkillCreateInput {
                    name: d.name,
                    description: d.description,
                    body: d.body,
                    agents: self.pick_agents.chosen.clone(),
                    replace: None,
                };
                self.write(Write::Create(input), ctx);
            }
        }
    }

    /// Importing from git: the repository, then the skills and the agents.
    fn on_import(&mut self, step: ImportStep, answer: String, ctx: &mut Ctx) {
        match step {
            ImportStep::Url => {
                let url = answer.trim().to_string();
                if url.is_empty() {
                    return;
                }
                ctx.info(format!("cloning {url}…"));
                ctx.call(move |c| async move { c.skill_import_preview(&url).await }, Task::Previewed);
            }
            ImportStep::Skills => {
                if self.pick_skills.answer(Some(answer), ctx) != Some(true) {
                    return;
                }
                if self.pick_skills.chosen.is_empty() {
                    return ctx.error("no skill chosen");
                }
                let items = self.agent_items();
                let chosen = items.iter().filter(|(k, _)| !k.starts_with('!')).map(|(k, _)| k.clone()).collect();
                self.pick_agents = MultiPick::new(import_step(ImportStep::Agents), "Import for", items, chosen);
                self.pick_agents.open(ctx, 0);
            }
            ImportStep::Agents => {
                if self.pick_agents.answer(Some(answer), ctx) != Some(true) {
                    return;
                }
                let Some(preview) = &self.preview else { return };
                let input = SkillImportInput {
                    id: preview.id.clone(),
                    skills: self.pick_skills.chosen.clone(),
                    agents: self.pick_agents.chosen.clone(),
                    replace: None,
                };
                ctx.info("importing…");
                self.write(Write::Import(input), ctx);
            }
        }
    }

    fn on_previewed(&mut self, result: anyhow::Result<SkillImportPreview>, ctx: &mut Ctx) {
        let Some(v) = ctx.ok(result) else { return };
        let items: Vec<(String, String)> = v
            .skills
            .iter()
            .map(|sk| {
                let desc: String = sk.description.chars().take(70).collect();
                (sk.name.clone(), format!("{} — {desc}", sk.name))
            })
            .collect();
        ctx.info(format!("{} skills in {}", items.len(), v.url));
        self.pick_skills = MultiPick::new(import_step(ImportStep::Skills), "Skills to import", items, vec![]);
        self.preview = Some(v);
        self.pick_skills.open(ctx, 1);
    }

    fn cell(&self, skill: &SkillRow, agent: &SkillAgentInfo) -> (String, Style) {
        let t = Theme::get();
        match skill.agents.get(&agent.kind).copied().flatten() {
            Some(ExtensionScope::Project) => (format!("{} project", icon("\u{f07b}", "+")), t.accent_style()),
            Some(ExtensionScope::Plugin) => (format!("{} plugin", icon("\u{f12e}", "+")), t.accent_style()),
            Some(ExtensionScope::User) => (format!("{} on", icon("\u{f205}", "[x]")), Style::default().fg(t.ok)),
            Some(ExtensionScope::Unknown) => ("  ?".into(), t.muted_style()),
            None if !agent.supported => ("  n/a".into(), t.muted_style()),
            None => (format!("{} ·", icon("\u{f204}", "[ ]")), t.muted_style()),
        }
    }

    fn details(&self, skill: &SkillRow) -> Vec<Line<'static>> {
        let t = Theme::get();
        let desc = if skill.description.is_empty() { "(no description)" } else { skill.description.as_str() };
        let mut l = vec![Line::raw(format!(" {desc}"))];
        for e in &skill.entries {
            l.push(Line::styled(format!(" {:<12} {:<8} {}", e.agent, e.scope.as_str(), tilde(&e.path)), t.muted_style()));
        }
        l
    }
}

impl Screen for SkillsTab {
    fn title(&self) -> String {
        "Skills".into()
    }

    fn help(&self) -> Option<String> {
        Some("instructions the agent loads by itself when they fit the task".into())
    }

    fn on_show(&mut self, ctx: &mut Ctx) {
        self.load(ctx);
    }

    fn actions(&self) -> Vec<Action> {
        if self.viewer.is_some() {
            return vec![Action::new("Esc", "Close SKILL.md")];
        }
        let mut a = vec![
            Action::new("n", "New skill"),
            Action::new("i", "Import skills from a git repository"),
            Action::new("r", "Reload"),
            Action::new("P", "Show a project's skills too"),
            Action::new("[", "Previous column"),
            Action::new("]", "Next column"),
        ];
        if self.selected().is_some() {
            a.insert(0, Action::new("v", "View SKILL.md"));
            a.insert(3, Action::new("x", "Remove the skill from every agent (to the hub trash)"));
        }
        a
    }

    fn on_action(&mut self, key: &str, ctx: &mut Ctx) {
        match key {
            "v" => self.view(ctx),
            "n" => {
                self.draft = NewSkill::default();
                ctx.prompt(new_step(NewStep::Name), "Skill name (letters, digits, - and _)", "");
            }
            "i" => ctx.prompt(import_step(ImportStep::Url), "Git repository: https URL or owner/repo (e.g. anthropics/skills)", ""),
            "r" => self.load(ctx),
            "x" => {
                if let Some(skill) = self.selected() {
                    let name = skill.name.clone();
                    ctx.confirm(
                        Reply::yes(move |yes| Task::ConfirmDelete(name.clone(), yes)),
                        "Remove skill",
                        format!("Move {} of every agent into the hub trash? Project and plugin copies stay.", skill.name),
                        true,
                    );
                }
            }
            "P" => {
                let mut items = vec![("".to_string(), "No project — user folders only".to_string())];
                items.extend(
                    ctx.shared
                        .projects
                        .iter()
                        .filter(|p| p["kind"] == "normal")
                        .map(|p| (format!("{}\u{1f}{}", s(&p["id"], ""), s(&p["name"], "")), s(&p["name"], "").to_string())),
                );
                ctx.pick(Reply::text(Task::Project), "Show a project's skills too", items);
            }
            "[" => self.move_col(-1),
            "]" => self.move_col(1),
            _ => {}
        }
    }

    fn on_key(&mut self, k: KeyEvent, ctx: &mut Ctx) -> Handled {
        if let Some(v) = &mut self.viewer {
            if v.key(&k) == Some(false) {
                self.viewer = None;
            }
            return Handled::Yes;
        }
        let n = self.skills().len();
        if self.nav.key(&k, n) {
            return Handled::Yes;
        }
        match k.code {
            KeyCode::Left | KeyCode::BackTab => self.move_col(-1),
            KeyCode::Right | KeyCode::Tab => self.move_col(1),
            KeyCode::Enter => self.toggle(ctx),
            KeyCode::Delete => self.on_action("x", ctx),
            _ => return Handled::No,
        }
        Handled::Yes
    }

    fn on_click(&mut self, id: &str, ctx: &mut Ctx) {
        if let Some(rest) = id.strip_prefix("cell:")
            && let Some((r, c)) = rest.split_once(':')
            && let (Ok(r), Ok(c)) = (r.parse::<usize>(), c.parse::<usize>())
        {
            let again = self.nav.selected() == Some(r) && self.col == c;
            self.nav.state.select(Some(r));
            self.col = c;
            if again {
                self.toggle(ctx);
            }
        } else if let Some(c) = id.strip_prefix("col:").and_then(|c| c.parse().ok()) {
            self.col = c;
        } else if let Some(i) = clicked_row(id, "rows") {
            click_select(&mut self.nav.state, i);
        }
    }

    fn on_msg(&mut self, msg: Msg, ctx: &mut Ctx) {
        let Ok(task) = msg.take::<Task>() else { return };
        match task {
            // the matrix of a project picked before the current one is not this one's
            Task::Loaded(project, _) if project != self.project_id() => {}
            Task::Loaded(_, Ok(v)) => {
                self.data = Some(v);
                self.error = None;
            }
            Task::Loaded(_, Err(e)) => self.error = Some(e.to_string()),
            Task::Changed(project, result) => {
                if let Some(v) = ctx.ok(result) {
                    ctx.info("saved to the agents' skills folders");
                    if project == self.project_id() {
                        self.data = Some(v);
                    }
                }
            }
            Task::Written { imported, project, result } => self.on_written(imported, project, result, ctx),
            Task::ConfirmReplace(yes) => {
                if yes && let Some(w) = self.retry.take() {
                    let w = match w {
                        Write::Create(input) => Write::Create(SkillCreateInput { replace: Some(true), ..input }),
                        Write::Import(input) => Write::Import(SkillImportInput { replace: Some(true), ..input }),
                    };
                    self.send_write(w, ctx);
                }
            }
            // SKILL.md of a skill opened before the one on display
            Task::Viewed(view, _) if view != self.views => {}
            Task::Viewed(_, result) => self.on_viewed(result, ctx),
            Task::Project(Some(id)) => {
                self.project = id.split_once('\u{1f}').map(|(i, n)| (i.to_string(), n.to_string()));
                self.load(ctx);
            }
            Task::Project(None) => {}
            Task::ConfirmDelete(name, yes) => {
                if yes {
                    let project = self.project_id();
                    ctx.call(move |c| async move { c.skill_delete(&name, project.as_deref()).await }, self.changed());
                }
            }
            Task::New(step, Some(answer)) => self.on_new(step, answer, ctx),
            Task::Import(step, Some(answer)) => self.on_import(step, answer, ctx),
            // a cancelled prompt of the new skill or the import
            Task::New(_, None) | Task::Import(_, None) => {}
            Task::Previewed(result) => self.on_previewed(result, ctx),
        }
    }

    fn draw(&mut self, f: &mut Frame, area: Rect, ctx: &Ctx) {
        let t = Theme::get();
        let skills = self.skills().to_vec();
        let agents = self.agents().to_vec();
        let [hint, head, body, detail] =
            Layout::vertical([Constraint::Length(2), Constraint::Length(1), Constraint::Min(4), Constraint::Length(8)]).areas(area);
        let project = self.project.as_ref().map(|(_, n)| format!("   project: {n}")).unwrap_or_default();
        f.render_widget(Paragraph::new(Line::styled(format!(" {SKILLS_HELP}{project}"), t.muted_style())).wrap(Wrap { trim: false }), hint);
        if let Some(v) = &mut self.viewer {
            let [_, rest] = Layout::vertical([Constraint::Length(2), Constraint::Min(3)]).areas(area);
            v.draw(f, rest, "Esc closes");
            return;
        }
        if self.data.is_none() {
            let msg = self.error.clone().unwrap_or_else(|| "Loading…".into());
            f.render_widget(Paragraph::new(msg).wrap(Wrap { trim: false }).block(block("Skills", true)), body);
            return;
        }
        self.col = self.col.min(agents.len());
        let name_style = if self.col == 0 { t.key_style() } else { t.dim_style() };
        let mut spans = vec![Span::raw(" "), Span::styled(format!("{:<NAME_W$}", "skill"), name_style)];
        ctx.click(Rect { x: head.x + 1, y: head.y, width: NAME_W as u16, height: 1 }, Hit::Click("col:0".into()));
        let mut x = head.x + 1 + NAME_W as u16;
        for (i, a) in agents.iter().enumerate() {
            let label: String = a.label.chars().take(CELL_W - 1).collect();
            let style = if i + 1 == self.col { t.key_style() } else { t.dim_style() };
            spans.push(Span::styled(format!("{label:<w$}", w = CELL_W - 1), style));
            spans.push(Span::raw(" "));
            ctx.click(
                Rect { x, y: head.y, width: (CELL_W as u16).min((head.x + head.width).saturating_sub(x)), height: 1 },
                Hit::Click(format!("col:{}", i + 1)),
            );
            x += CELL_W as u16;
        }
        f.render_widget(Paragraph::new(Line::from(spans)), head);

        self.nav.clamp(skills.len());
        let selected = self.nav.selected();
        let items: Vec<ListItem> = skills
            .iter()
            .enumerate()
            .map(|(r, sk)| {
                let name: String = sk.name.chars().take(NAME_W - 1).collect();
                let mut style = t.bold();
                if selected == Some(r) && self.col == 0 {
                    style = style.add_modifier(Modifier::REVERSED);
                }
                let mut spans = vec![Span::styled(format!("{name:<NAME_W$}"), style)];
                for (c, a) in agents.iter().enumerate() {
                    let (text, mut style) = self.cell(sk, a);
                    if selected == Some(r) && c + 1 == self.col {
                        style = style.add_modifier(Modifier::REVERSED);
                    }
                    spans.push(Span::styled(format!("{text:<w$}", w = CELL_W - 1), style));
                    spans.push(Span::raw(" "));
                }
                ListItem::new(Line::from(spans))
            })
            .collect();
        let title = "Skills — Enter toggle / view · [ ] column · v view · n new · i import · x remove · P project";
        let b = block(title, true);
        let inner = b.inner(body);
        if skills.is_empty() {
            f.render_widget(
                Paragraph::new(Line::styled(" No skills yet — n writes one, i imports some from a git repository.", t.muted_style()))
                    .block(b),
                body,
            );
        } else {
            f.render_stateful_widget(
                List::new(items).block(b).highlight_style(Style::default().bg(t.selection)),
                body,
                &mut self.nav.state,
            );
            click_items(ctx, "rows", body, true, &self.nav.state, &vec![1; skills.len()]);
            for row in 0..(inner.height as usize).min(skills.len().saturating_sub(self.nav.state.offset())) {
                let r = self.nav.state.offset() + row;
                for c in 0..=agents.len() {
                    let (cx, w) = if c == 0 {
                        (inner.x, NAME_W as u16)
                    } else {
                        (inner.x + NAME_W as u16 + ((c - 1) * CELL_W) as u16, CELL_W as u16)
                    };
                    if cx >= inner.x + inner.width {
                        break;
                    }
                    let w = w.min(inner.x + inner.width - cx);
                    ctx.click(Rect { x: cx, y: inner.y + row as u16, width: w, height: 1 }, Hit::Click(format!("cell:{r}:{c}")));
                }
            }
        }

        let mut lines = selected.and_then(|i| skills.get(i)).map(|sk| self.details(sk)).unwrap_or_default();
        if let Some(a) = self.col.checked_sub(1).and_then(|c| agents.get(c)) {
            lines.push(Line::styled(format!(" {} skills folder: {}", a.label, tilde(a.dir.as_deref().unwrap_or("—"))), t.muted_style()));
        }
        f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }).block(block("details", false)), detail);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::test_ctx;
    use serde_json::json;

    fn matrix(skill: &str, scope: &str) -> SkillsResponse {
        serde_json::from_value(json!({
            "skills": [{ "name": skill, "description": "", "agents": { "codex": scope },
                "entries": [{ "agent": "codex", "scope": scope, "path": "/s" }] }],
            "agents": [{ "kind": "codex", "label": "Codex", "supported": true, "dir": "/s" }]
        }))
        .expect("a matrix")
    }

    fn content(text: &str) -> SkillContent {
        serde_json::from_value(json!({ "name": "x", "agent": "codex", "scope": "user", "path": "/s/x", "content": text, "files": [] }))
            .expect("SKILL.md")
    }

    #[test]
    fn an_answer_for_another_project_is_dropped() {
        let mut ctx = test_ctx();
        let mut tab = SkillsTab::new();
        tab.project = Some(("b".into(), "B".into()));
        tab.on_msg(Msg::new("", Task::Loaded(Some("b".into()), Ok(matrix("of-b", "user")))), &mut ctx);
        // project A was picked first; its matrix comes back last
        tab.on_msg(Msg::new("", Task::Loaded(Some("a".into()), Ok(matrix("of-a", "user")))), &mut ctx);
        tab.on_msg(Msg::new("", Task::Changed(None, Ok(matrix("of-none", "user")))), &mut ctx);
        tab.on_msg(
            Msg::new("", Task::Written { imported: false, project: Some("a".into()), result: Ok(matrix("of-a", "user")) }),
            &mut ctx,
        );
        assert_eq!(tab.skills()[0].name, "of-b");
        tab.on_msg(Msg::new("", Task::Loaded(None, Err(anyhow::anyhow!("gone")))), &mut ctx);
        assert!(tab.error.is_none());
    }

    #[tokio::test]
    async fn skill_md_of_an_earlier_view_is_dropped() {
        let mut ctx = test_ctx();
        let mut tab = SkillsTab::new();
        tab.on_msg(Msg::new("", Task::Loaded(None, Ok(matrix("a", "user")))), &mut ctx);
        tab.nav.clamp(1);
        // v on the skill, Esc, v again: the first answer comes after the second
        tab.view(&mut ctx);
        tab.viewer = None;
        tab.view(&mut ctx);
        assert_eq!(tab.views, 2);
        tab.on_msg(Msg::new("", Task::Viewed(2, Ok(content("second")))), &mut ctx);
        tab.on_msg(Msg::new("", Task::Viewed(1, Ok(content("first")))), &mut ctx);
        assert!(tab.viewer.as_ref().and_then(|v| v.text.as_deref()).is_some_and(|t| t.starts_with("second")));
        // nor does its error close the view on display
        tab.on_msg(Msg::new("", Task::Viewed(1, Err(anyhow::anyhow!("gone")))), &mut ctx);
        assert!(tab.viewer.is_some());
    }

    #[test]
    fn a_scope_of_a_newer_hub_keeps_the_matrix() {
        let m = matrix("x", "managed");
        let tab = SkillsTab { data: Some(m.clone()), ..Default::default() };
        assert_eq!(tab.cell(&m.skills[0], &m.agents[0]).0, "  ?");
        assert_eq!(m.skills[0].entries[0].scope.as_str(), "unknown");
    }
}
