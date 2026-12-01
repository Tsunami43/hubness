//! Harness → MCP (the web app's MCP page): MCP servers × agents, read from each agent's own
//! config file. Enter toggles the agent column under the cursor (connect copies the server's
//! definition from another agent, disconnect removes it from that agent's user config), `a`
//! adds a server through prompts, `c` installs one from the catalog (the MCP Registry, or a
//! built-in list of popular servers for an empty search), `x` removes it from every agent.
//! Project servers and the hub's built-in server are read-only.

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{List, ListItem, Paragraph, Wrap};
use std::collections::BTreeMap;

use hubness_core::{
    McpAgentInfo, McpAgentScope, McpCatalogEntry, McpCatalogResponse, McpCatalogVar, McpInstallKind, McpInstallOption, McpResponse,
    McpServerInfo, McpServerInput, McpTransport,
};

use super::harness_ext::tilde;
use super::kit::{MultiPick, Nav, click_items, click_select, clicked_row, s};
use crate::core::Modal;
use crate::core::{Action, Ctx, Handled, Hit, Msg, Reply, Screen};
use crate::ui::theme::icon;
use crate::ui::{Theme, block};

/// A server being added through prompts.
#[derive(Default, Clone)]
struct Draft {
    name: String,
    transport: Option<McpTransport>,
    command: String,
    args: Vec<String>,
    pairs: BTreeMap<String, String>,
    url: String,
}

/// A catalog entry being installed: the chosen option and the values asked so far.
#[derive(Default, Clone)]
struct Install {
    name: String,
    option: Option<McpInstallOption>,
    args: Vec<String>,
    url: String,
    /// The variables (env for a local command, headers for a remote) and the next one to ask.
    vars: Vec<McpCatalogVar>,
    next: usize,
    values: BTreeMap<String, String>,
}

impl Install {
    fn transport(&self) -> McpTransport {
        self.option.as_ref().map_or(McpTransport::Stdio, |o| o.transport)
    }
}

/// The body of `POST /harness/mcp`.
fn input(
    name: String,
    transport: McpTransport,
    command: Option<String>,
    args: Vec<String>,
    url: String,
    pairs: BTreeMap<String, String>,
    agents: Vec<String>,
) -> McpServerInput {
    let stdio = transport == McpTransport::Stdio;
    McpServerInput {
        name,
        transport,
        command: command.filter(|_| stdio),
        args: stdio.then_some(args),
        env: stdio.then(|| pairs.clone()),
        url: (!stdio).then_some(url),
        headers: (!stdio).then_some(pairs),
        agents,
    }
}

/// What comes back to the tab, by job: the server list and its changes, the catalog install
/// and the add-by-hand prompts.
enum Task {
    /// The matrix read with this project picked (`None` — user configs only).
    Loaded(Option<String>, anyhow::Result<McpResponse>),
    /// Connect, disconnect, add or delete: the matrix after the change, for the project it
    /// was asked with.
    Changed(Option<String>, anyhow::Result<McpResponse>),
    /// The picked project (`<id>\u{1f}<name>`, `""` for none).
    Project(Option<String>),
    ConfirmDelete(String, bool),
    Catalog(CatalogTask),
    /// An answer of the catalog install's prompts.
    Install(InstallStep, Option<String>),
    /// An answer of the add-by-hand prompts.
    Add(AddStep, Option<String>),
}

enum CatalogTask {
    Query(Option<String>),
    /// A page of results: the first one (`more == false`) or the next.
    Found {
        more: bool,
        result: anyhow::Result<McpCatalogResponse>,
    },
    /// The picked entry (its index or `more`).
    Entry(Option<String>),
    /// The picked install option (`<entry>:<option>`).
    Option(Option<String>),
}

#[derive(Clone, Copy)]
enum InstallStep {
    Name,
    Args,
    Url,
    Var,
    Agents,
}

#[derive(Clone, Copy)]
enum AddStep {
    Name,
    Transport,
    Command,
    Url,
    Pairs,
    Agents,
}

fn install(step: InstallStep) -> Reply {
    Reply::text(move |a| Task::Install(step, a))
}

fn add(step: AddStep) -> Reply {
    Reply::text(move |a| Task::Add(step, a))
}

fn catalog(wrap: fn(Option<String>) -> CatalogTask) -> Reply {
    Reply::text(move |a| Task::Catalog(wrap(a)))
}

/// What the tab is, in plain words (the line under the tab bar).
pub const MCP_HELP: &str = "Tools and data sources the agent calls itself (browser, GitHub, docs…). Written into each agent's own config, so it works outside the hub too; applies to new sessions. Secret values stay in the agent config and are never shown.";

#[derive(Default)]
pub struct McpTab {
    data: Option<McpResponse>,
    error: Option<String>,
    nav: Nav,
    /// The agent column under the cursor.
    col: usize,
    /// A project whose own config is shown too: (id, name).
    project: Option<(String, String)>,
    draft: Draft,
    /// The catalog: the last search, its entries and the next page.
    query: String,
    catalog: Vec<McpCatalogEntry>,
    cursor: Option<String>,
    install: Install,
    pick_agents: MultiPick,
}

const NAME_W: usize = 26;
const CELL_W: usize = 13;

impl McpTab {
    pub fn new() -> Self {
        Self::default()
    }

    fn project_id(&self) -> Option<String> {
        self.project.as_ref().map(|(id, _)| id.clone())
    }

    fn load(&self, ctx: &Ctx) {
        let project = self.project_id();
        let asked = project.clone();
        ctx.call(move |c| async move { c.mcp(project.as_deref()).await }, move |r| Task::Loaded(asked, r));
    }

    /// The message of a change's answer: the matrix of the project picked when it was asked.
    fn changed(&self) -> impl FnOnce(anyhow::Result<McpResponse>) -> Task + Send + 'static {
        let asked = self.project_id();
        move |r| Task::Changed(asked, r)
    }

    fn servers(&self) -> &[McpServerInfo] {
        self.data.as_ref().map_or(&[], |d| &d.servers)
    }

    fn agents(&self) -> &[McpAgentInfo] {
        self.data.as_ref().map_or(&[], |d| &d.agents)
    }

    fn selected(&self) -> Option<McpServerInfo> {
        self.nav.selected().and_then(|i| self.servers().get(i).cloned())
    }

    fn move_col(&mut self, d: isize) {
        let n = self.agents().len();
        if n > 0 {
            self.col = (self.col as isize + d).rem_euclid(n as isize) as usize;
        }
    }

    /// Connect or disconnect the server under the cursor in the agent column under the cursor.
    fn toggle(&mut self, ctx: &mut Ctx) {
        let (Some(server), Some(agent)) = (self.selected(), self.agents().get(self.col).cloned()) else { return };
        let (name, kind, label) = (server.name.as_str(), agent.kind.as_str(), agent.label.as_str());
        let (n, k, project) = (name.to_string(), kind.to_string(), self.project_id());
        match server.agents.get(kind).copied().flatten() {
            Some(McpAgentScope::Builtin) => ctx.info("the hub attaches its built-in server to every hub session by itself"),
            Some(McpAgentScope::Project) => {
                let src = server.entries.iter().find(|e| e.agent == kind).map(|e| e.source.as_str()).unwrap_or("");
                ctx.info(format!("{name} comes from the project config {src} — edit that file"));
            }
            Some(McpAgentScope::Unknown) => ctx.info(format!("{name} is set for {label} in a way this TUI doesn't know: use the web app")),
            Some(McpAgentScope::User) => {
                ctx.info(format!("disconnecting {name} from {label}…"));
                ctx.call(move |c| async move { c.mcp_disconnect(&n, &k, project.as_deref()).await }, self.changed());
            }
            None => {
                if let Some(e) = &agent.error {
                    return ctx.error(e.clone());
                }
                ctx.info(format!("connecting {name} to {label}…"));
                ctx.call(move |c| async move { c.mcp_connect(&n, &k, project.as_deref()).await }, self.changed());
            }
        }
    }

    fn submit(&mut self, kinds: Vec<String>, ctx: &mut Ctx) {
        let d = std::mem::take(&mut self.draft);
        ctx.info(format!("adding {}…", d.name));
        let transport = d.transport.unwrap_or(McpTransport::Stdio);
        let body = input(d.name, transport, Some(d.command), d.args, d.url, d.pairs, kinds);
        self.add_server(body, ctx);
    }

    fn add_server(&self, body: McpServerInput, ctx: &mut Ctx) {
        let project = self.project_id();
        ctx.call(move |c| async move { c.mcp_add(&body, project.as_deref()).await }, self.changed());
    }

    // ---------- the catalog ----------

    fn search(&mut self, cursor: Option<&str>, ctx: &mut Ctx) {
        let (q, cursor) = (self.query.clone(), cursor.map(String::from));
        let more = cursor.is_some();
        ctx.info(if self.query.is_empty() {
            "loading popular servers…".to_string()
        } else {
            format!("searching the MCP Registry for “{}”…", self.query)
        });
        ctx.call(
            move |c| async move { c.mcp_catalog(&q, cursor.as_deref()).await },
            move |result| Task::Catalog(CatalogTask::Found { more, result }),
        );
    }

    fn pick_entry(&self, ctx: &mut Ctx) {
        let mut items: Vec<(String, String)> = self
            .catalog
            .iter()
            .enumerate()
            .map(|(i, e)| {
                let how = if e.options.is_empty() { "  (no install option)" } else { "" };
                let desc: String = e.description.chars().take(70).collect();
                (i.to_string(), format!("{} — {desc}{how}", e.title))
            })
            .collect();
        if self.cursor.is_some() {
            items.push(("more".into(), "More results…".into()));
        }
        let title = if self.query.is_empty() {
            "Popular MCP servers (c again to search the registry)".to_string()
        } else {
            format!("MCP Registry: {}", self.query)
        };
        ctx.pick(catalog(CatalogTask::Entry), title, items);
    }

    fn option_label(o: &McpInstallOption) -> String {
        let kind = match o.kind {
            McpInstallKind::Remote => {
                return format!("remote {} · {}", o.transport.as_str().to_uppercase(), o.url.as_deref().unwrap_or_default());
            }
            McpInstallKind::Npm => "npm",
            McpInstallKind::Pypi => "pypi",
            McpInstallKind::Docker => "docker",
            McpInstallKind::Unknown => "other",
        };
        let mut parts = vec![o.command.clone().unwrap_or_default()];
        parts.extend(o.args.iter().cloned());
        format!("{kind} · {}", parts.join(" "))
    }

    fn choose_option(&mut self, entry: &McpCatalogEntry, option: McpInstallOption, ctx: &mut Ctx) {
        let remote = option.transport != McpTransport::Stdio;
        self.install = Install {
            args: option.args.clone(),
            url: option.url.clone().unwrap_or_default(),
            vars: if remote { option.headers.clone() } else { option.env.clone() },
            option: Some(option),
            ..Default::default()
        };
        ctx.prompt(install(InstallStep::Name), "MCP server name (letters, digits, - and _)", entry.suggested_name.clone());
    }

    /// The next question of the install: placeholders in the command or URL, then each variable,
    /// then the agents.
    fn ask_next(&mut self, ctx: &mut Ctx) {
        let placeholder = |t: &str| t.contains('<') || t.contains('{');
        if self.install.next == 0 {
            self.install.next = 1;
            let inst = &self.install;
            let stdio = inst.transport() == McpTransport::Stdio;
            if stdio && inst.args.iter().any(|a| placeholder(a)) {
                let cmd = inst.option.as_ref().and_then(|o| o.command.clone()).unwrap_or_default();
                return ctx.prompt(
                    install(InstallStep::Args),
                    format!("Arguments for {cmd}: replace the <…> parts (split on spaces)"),
                    inst.args.join(" "),
                );
            }
            if !stdio && placeholder(&inst.url) {
                return ctx.prompt(install(InstallStep::Url), "URL: replace the {…} parts", inst.url.clone());
            }
        }
        let i = self.install.next - 1;
        if let Some(v) = self.install.vars.get(i) {
            let what = if self.install.transport() == McpTransport::Stdio { "env" } else { "header" };
            let mut notes = vec![];
            if v.required {
                notes.push("required");
            }
            if v.secret {
                notes.push("secret");
            }
            if !v.required {
                notes.push("optional");
            }
            let desc = &v.description;
            let title =
                format!("{what} {} ({}){}", v.name, notes.join(", "), if desc.is_empty() { String::new() } else { format!(": {desc}") });
            let value = v.value.clone().unwrap_or_default();
            return ctx.modal(Modal::Input { title, value, key: install(InstallStep::Var), secret: v.secret, multiline: false });
        }
        let transport = self.install.transport();
        let mut chosen = vec![];
        let items: Vec<(String, String)> = self
            .agents()
            .iter()
            .map(|a| {
                let (kind, label) = (a.kind.as_str(), a.label.as_str());
                if !a.supported || a.error.is_some() {
                    (format!("!{kind}"), format!("{label} — {}", a.error.as_deref().unwrap_or("not supported")))
                } else if !a.transports.contains(&transport) {
                    (format!("!{kind}"), format!("{label} — no {} MCP servers", transport.as_str().to_uppercase()))
                } else {
                    chosen.push(kind.to_string());
                    (kind.to_string(), label.to_string())
                }
            })
            .collect();
        self.pick_agents = MultiPick::new(install(InstallStep::Agents), format!("Install {} for", self.install.name), items, chosen);
        self.pick_agents.open(ctx, 0);
    }

    fn install_submit(&mut self, ctx: &mut Ctx) {
        let inst = std::mem::take(&mut self.install);
        let kinds = self.pick_agents.chosen.clone();
        if kinds.is_empty() {
            return ctx.error("pick at least one agent");
        }
        let Some(o) = inst.option else { return };
        ctx.info(format!("installing {}…", inst.name));
        let body = input(inst.name, o.transport, o.command, inst.args, inst.url, inst.values, kinds);
        self.add_server(body, ctx);
    }

    // ---------- answers, by job ----------

    /// The catalog: the search, its pages, the picked entry and install option.
    fn on_catalog(&mut self, task: CatalogTask, ctx: &mut Ctx) {
        match task {
            CatalogTask::Query(q) => {
                let Some(q) = q else { return };
                self.query = q.trim().to_string();
                self.search(None, ctx);
            }
            CatalogTask::Found { more, result } => {
                let Some(v) = ctx.ok(result) else { return };
                if more {
                    self.catalog.extend(v.entries);
                } else {
                    self.catalog = v.entries;
                }
                self.cursor = v.next_cursor;
                if self.catalog.is_empty() {
                    return ctx.info(format!("nothing found for “{}”", self.query));
                }
                ctx.info(format!("{} servers", self.catalog.len()));
                self.pick_entry(ctx);
            }
            CatalogTask::Entry(id) => {
                let Some(id) = id else { return };
                if id == "more" {
                    let c = self.cursor.clone();
                    return self.search(c.as_deref(), ctx);
                }
                let Some(entry) = id.parse::<usize>().ok().and_then(|i| self.catalog.get(i).cloned()) else { return };
                match entry.options.len() {
                    0 => ctx.error(format!(
                        "{} has no install option the hub knows — see {}",
                        entry.title,
                        entry.repository.as_deref().or(entry.website.as_deref()).unwrap_or("its page")
                    )),
                    1 => self.choose_option(&entry, entry.options[0].clone(), ctx),
                    _ => {
                        let items = entry.options.iter().enumerate().map(|(i, o)| (format!("{id}:{i}"), Self::option_label(o))).collect();
                        ctx.pick(catalog(CatalogTask::Option), format!("{}: how to run it", entry.title), items);
                    }
                }
            }
            CatalogTask::Option(id) => {
                let Some(id) = id else { return };
                let Some((e, o)) = id.split_once(':').and_then(|(e, o)| Some((e.parse::<usize>().ok()?, o.parse::<usize>().ok()?))) else {
                    return;
                };
                let Some(entry) = self.catalog.get(e).cloned() else { return };
                if let Some(option) = entry.options.get(o).cloned() {
                    self.choose_option(&entry, option, ctx);
                }
            }
        }
    }

    /// The catalog install's questions: the name, placeholders, variables, the agents.
    fn on_install(&mut self, step: InstallStep, answer: String, ctx: &mut Ctx) {
        match step {
            InstallStep::Name => {
                let name = answer.trim().to_string();
                if name.is_empty() {
                    return;
                }
                self.install.name = name;
                self.install.next = 0;
            }
            InstallStep::Args => self.install.args = answer.split_whitespace().map(String::from).collect(),
            InstallStep::Url => self.install.url = answer.trim().to_string(),
            InstallStep::Var => {
                let i = self.install.next.saturating_sub(1);
                let Some(v) = self.install.vars.get(i).cloned() else { return };
                let value = answer.trim().to_string();
                if value.is_empty() && v.required {
                    ctx.error(format!("{} is required", v.name));
                } else {
                    if !value.is_empty() {
                        self.install.values.insert(v.name, value);
                    }
                    self.install.next += 1;
                }
            }
            InstallStep::Agents => {
                if self.pick_agents.answer(Some(answer), ctx) == Some(true) {
                    self.install_submit(ctx);
                }
                return;
            }
        }
        self.ask_next(ctx);
    }

    /// Adding a server by hand: name, transport, command or URL, env or headers, agents.
    fn on_add(&mut self, step: AddStep, answer: String, ctx: &mut Ctx) {
        match step {
            AddStep::Name => {
                let name = answer.trim().to_string();
                if name.is_empty() {
                    return;
                }
                self.draft.name = name;
                let items = vec![
                    ("stdio".to_string(), "stdio — a local command".to_string()),
                    ("http".to_string(), "HTTP — a remote server (streamable HTTP)".to_string()),
                    ("sse".to_string(), "SSE — a remote server (server-sent events)".to_string()),
                ];
                ctx.pick(add(AddStep::Transport), format!("{} — transport", self.draft.name), items);
            }
            AddStep::Transport => {
                let transport = McpTransport::ALL.into_iter().find(|t| t.as_str() == answer).unwrap_or(McpTransport::Stdio);
                self.draft.transport = Some(transport);
                if transport == McpTransport::Stdio {
                    ctx.prompt(add(AddStep::Command), "Command and arguments (split on spaces)", "");
                } else {
                    ctx.prompt(add(AddStep::Url), "URL (https://…)", "");
                }
            }
            AddStep::Command => {
                let mut words = answer.split_whitespace().map(String::from);
                self.draft.command = words.next().unwrap_or_default();
                self.draft.args = words.collect();
                ctx.prompt(add(AddStep::Pairs), "Environment: KEY=value; KEY2=value (optional)", "");
            }
            AddStep::Url => {
                self.draft.url = answer.trim().to_string();
                ctx.prompt(add(AddStep::Pairs), "Headers: Name: value; Name2: value (optional)", "");
            }
            AddStep::Pairs => {
                let transport = self.draft.transport.unwrap_or(McpTransport::Stdio);
                match Self::pairs(&answer, if transport == McpTransport::Stdio { '=' } else { ':' }) {
                    Ok(p) => self.draft.pairs = p,
                    Err(e) => return ctx.error(e),
                }
                let usable: Vec<String> = self
                    .agents()
                    .iter()
                    .filter(|a| a.supported && a.error.is_none() && a.transports.contains(&transport))
                    .map(|a| a.kind.clone())
                    .collect();
                ctx.prompt(add(AddStep::Agents), "Add to agents (comma-separated)", usable.join(", "));
            }
            AddStep::Agents => {
                let kinds: Vec<String> = answer.split([',', ' ']).map(str::trim).filter(|k| !k.is_empty()).map(String::from).collect();
                self.submit(kinds, ctx);
            }
        }
    }

    /// `KEY=value` / `Name: value` pairs separated by `;`.
    fn pairs(text: &str, sep: char) -> Result<BTreeMap<String, String>, String> {
        let mut out = BTreeMap::new();
        for part in text.split(';').map(str::trim).filter(|p| !p.is_empty()) {
            let (k, v) = part.split_once(sep).ok_or_else(|| format!("not a pair: {part}"))?;
            out.insert(k.trim().to_string(), v.trim().to_string());
        }
        Ok(out)
    }

    fn cell(&self, server: &McpServerInfo, agent: &McpAgentInfo) -> (String, Style) {
        let t = Theme::get();
        let entry = server.entries.iter().find(|e| e.agent == agent.kind);
        match server.agents.get(&agent.kind).copied().flatten() {
            Some(McpAgentScope::Builtin) => (format!("{} built in", icon("\u{f0e7}", "*")), t.muted_style()),
            Some(McpAgentScope::Project) => (format!("{} project", icon("\u{f07b}", "+")), t.accent_style()),
            Some(McpAgentScope::Unknown) => ("  ?".into(), t.muted_style()),
            Some(_) if entry.is_some_and(|e| !e.enabled) => (format!("{} off", icon("\u{f205}", "[x]")), Style::default().fg(t.warn)),
            Some(_) => (format!("{} on", icon("\u{f205}", "[x]")), Style::default().fg(t.ok)),
            None if !agent.transports.contains(&server.transport) => ("  n/a".into(), t.muted_style()),
            None => (format!("{} ·", icon("\u{f204}", "[ ]")), t.muted_style()),
        }
    }

    fn details(&self, server: &McpServerInfo) -> Vec<Line<'static>> {
        let t = Theme::get();
        let mut l = vec![];
        if server.built_in {
            l.push(Line::raw(" The hub's own server (open_pane, close_pane), attached to every hub session by the hub."));
            return l;
        }
        let stdio = server.transport == McpTransport::Stdio;
        let target = if stdio {
            let mut parts = vec![server.command.clone().unwrap_or_default()];
            parts.extend(server.args.iter().cloned());
            parts.join(" ")
        } else {
            server.url.clone().unwrap_or_default()
        };
        l.push(Line::from(vec![
            Span::styled(format!(" {} ", server.transport.as_str().to_uppercase()), t.muted_style()),
            Span::raw(target),
        ]));
        let keys = if stdio { &server.env } else { &server.headers };
        if !keys.is_empty() {
            l.push(Line::styled(
                format!(" {}: {} (values stay on the server)", if stdio { "env" } else { "headers" }, keys.join(", ")),
                t.muted_style(),
            ));
        }
        for e in &server.entries {
            let off = if e.enabled { "" } else { "  (turned off)" };
            let scope = match e.scope {
                hubness_core::McpScope::User => "user",
                hubness_core::McpScope::Project => "project",
                hubness_core::McpScope::Unknown => "?",
            };
            l.push(Line::styled(format!(" {:<12} {:<8} {}{off}", e.agent, scope, tilde(&e.source)), t.muted_style()));
        }
        l
    }
}

impl Screen for McpTab {
    fn title(&self) -> String {
        "MCP".into()
    }

    fn help(&self) -> Option<String> {
        Some("tools the agent calls itself; new sessions pick them up".into())
    }

    fn on_show(&mut self, ctx: &mut Ctx) {
        self.load(ctx);
    }

    fn actions(&self) -> Vec<Action> {
        let mut a = vec![
            Action::new("c", "Catalog: find and install a server"),
            Action::new("a", "Add an MCP server by hand"),
            Action::new("r", "Reload"),
            Action::new("P", "Show a project's servers too"),
            Action::new("[", "Previous agent column"),
            Action::new("]", "Next agent column"),
        ];
        if self.selected().is_some_and(|s| !s.built_in) {
            a.insert(1, Action::new("x", "Remove the server from every agent"));
        }
        a
    }

    fn on_action(&mut self, key: &str, ctx: &mut Ctx) {
        match key {
            "a" => {
                self.draft = Draft::default();
                ctx.prompt(add(AddStep::Name), "MCP server name (letters, digits, - and _)", "");
            }
            "c" => ctx.prompt(catalog(CatalogTask::Query), "Search the MCP Registry (empty: popular servers)", self.query.clone()),
            "r" => self.load(ctx),
            "x" => {
                if let Some(srv) = self.selected().filter(|s| !s.built_in) {
                    let name = srv.name.clone();
                    ctx.confirm(
                        Reply::yes(move |yes| Task::ConfirmDelete(name.clone(), yes)),
                        "Remove MCP server",
                        format!("Remove {} from every agent's user config?", srv.name),
                        true,
                    );
                }
            }
            "P" => {
                let mut items = vec![("".to_string(), "No project — user configs only".to_string())];
                items.extend(
                    ctx.shared
                        .projects
                        .iter()
                        .filter(|p| p["kind"] == "normal")
                        .map(|p| (format!("{}\u{1f}{}", s(&p["id"], ""), s(&p["name"], "")), s(&p["name"], "").to_string())),
                );
                ctx.pick(Reply::text(Task::Project), "Show a project's MCP servers too", items);
            }
            "[" => self.move_col(-1),
            "]" => self.move_col(1),
            _ => {}
        }
    }

    fn on_key(&mut self, k: KeyEvent, ctx: &mut Ctx) -> Handled {
        let n = self.servers().len();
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
                    ctx.info("saved to the agents' config files");
                    if project == self.project_id() {
                        self.data = Some(v);
                    }
                }
            }
            Task::Project(Some(id)) => {
                self.project = id.split_once('\u{1f}').map(|(i, n)| (i.to_string(), n.to_string()));
                self.load(ctx);
            }
            Task::Project(None) => {}
            Task::ConfirmDelete(name, yes) => {
                if yes {
                    let project = self.project_id();
                    ctx.call(move |c| async move { c.mcp_delete(&name, project.as_deref()).await }, self.changed());
                }
            }
            Task::Catalog(t) => self.on_catalog(t, ctx),
            Task::Install(step, Some(answer)) => self.on_install(step, answer, ctx),
            Task::Add(step, Some(answer)) => self.on_add(step, answer, ctx),
            // a cancelled prompt of the install or the add
            Task::Install(_, None) | Task::Add(_, None) => {}
        }
    }

    fn draw(&mut self, f: &mut Frame, area: Rect, ctx: &Ctx) {
        let t = Theme::get();
        let servers = self.servers().to_vec();
        let agents = self.agents().to_vec();
        let [hint, head, body, detail] =
            Layout::vertical([Constraint::Length(2), Constraint::Length(1), Constraint::Min(4), Constraint::Length(10)]).areas(area);
        let project = self.project.as_ref().map(|(_, n)| format!("   project: {n}")).unwrap_or_default();
        f.render_widget(Paragraph::new(Line::styled(format!(" {MCP_HELP}{project}"), t.muted_style())).wrap(Wrap { trim: false }), hint);
        if self.data.is_none() {
            let msg = self.error.clone().unwrap_or_else(|| "Loading…".into());
            f.render_widget(Paragraph::new(msg).wrap(Wrap { trim: false }).block(block("MCP servers", true)), body);
            return;
        }
        self.col = self.col.min(agents.len().saturating_sub(1));
        // the column header: agent names, the one under the cursor highlighted
        let mut spans = vec![Span::raw(format!(" {:<NAME_W$}", "server"))];
        let mut x = head.x + 1 + NAME_W as u16;
        for (i, a) in agents.iter().enumerate() {
            let label: String = a.label.chars().take(CELL_W - 1).collect();
            let style = if i == self.col {
                t.key_style()
            } else if a.error.is_none() {
                t.dim_style()
            } else {
                Style::default().fg(t.danger)
            };
            spans.push(Span::styled(format!("{label:<w$}", w = CELL_W - 1), style));
            spans.push(Span::raw(" "));
            ctx.click(
                Rect { x, y: head.y, width: (CELL_W as u16).min((head.x + head.width).saturating_sub(x)), height: 1 },
                Hit::Click(format!("col:{i}")),
            );
            x += CELL_W as u16;
        }
        f.render_widget(Paragraph::new(Line::from(spans)), head);

        self.nav.clamp(servers.len());
        let selected = self.nav.selected();
        let items: Vec<ListItem> = servers
            .iter()
            .enumerate()
            .map(|(r, srv)| {
                let name = if srv.built_in { "hubness (built in)".to_string() } else { srv.name.clone() };
                let name: String = name.chars().take(NAME_W - 1).collect();
                let mut spans = vec![Span::styled(format!("{name:<NAME_W$}"), t.bold())];
                for (c, a) in agents.iter().enumerate() {
                    let (text, mut style) = self.cell(srv, a);
                    if selected == Some(r) && c == self.col {
                        style = style.add_modifier(Modifier::REVERSED);
                    }
                    spans.push(Span::styled(format!("{text:<w$}", w = CELL_W - 1), style));
                    spans.push(Span::raw(" "));
                }
                ListItem::new(Line::from(spans))
            })
            .collect();
        let title = "MCP servers — Enter toggle · [ ] column · c catalog · a add · x remove · P project";
        let b = block(title, true);
        let inner = b.inner(body);
        f.render_stateful_widget(List::new(items).block(b).highlight_style(Style::default().bg(t.selection)), body, &mut self.nav.state);
        click_items(ctx, "rows", body, true, &self.nav.state, &vec![1; servers.len()]);
        // cells: a click picks the cell, a second click toggles it
        for row in 0..(inner.height as usize).min(servers.len().saturating_sub(self.nav.state.offset())) {
            let r = self.nav.state.offset() + row;
            for c in 0..agents.len() {
                let cx = inner.x + NAME_W as u16 + (c * CELL_W) as u16;
                if cx >= inner.x + inner.width {
                    break;
                }
                let w = (CELL_W as u16).min(inner.x + inner.width - cx);
                ctx.click(Rect { x: cx, y: inner.y + row as u16, width: w, height: 1 }, Hit::Click(format!("cell:{r}:{c}")));
            }
        }

        let mut lines = selected.and_then(|i| servers.get(i)).map(|srv| self.details(srv)).unwrap_or_default();
        for a in &agents {
            if let Some(e) = &a.error {
                lines.push(Line::styled(format!(" {}: {e}", a.label), Style::default().fg(t.danger)));
            }
        }
        if let Some(a) = agents.get(self.col) {
            lines.push(Line::styled(format!(" {} config: {}", a.label, tilde(a.config_path.as_deref().unwrap_or("—"))), t.muted_style()));
        }
        f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }).block(block("details", false)), detail);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{last_modal, test_ctx};
    use serde_json::Value;

    /// Answer the last modal the tab asked for, as the app would; the next modal's title.
    fn answer(tab: &mut McpTab, ctx: &mut Ctx, value: Value) -> Option<String> {
        let (_, reply) = last_modal(ctx).expect("a modal");
        ctx.requests.clear();
        tab.on_msg(reply.msg(value).expect("a typed reply"), ctx);
        last_modal(ctx).map(|(title, _)| title)
    }

    #[test]
    fn adding_by_hand_asks_step_by_step() {
        let mut ctx = test_ctx();
        let mut tab = McpTab::new();
        tab.on_action("a", &mut ctx);
        let text = |s: &str| Value::String(s.into());
        assert_eq!(answer(&mut tab, &mut ctx, text("docs")).as_deref(), Some("docs — transport"));
        assert_eq!(answer(&mut tab, &mut ctx, text("http")).as_deref(), Some("URL (https://…)"));
        assert_eq!(answer(&mut tab, &mut ctx, text(" https://d ")).as_deref(), Some("Headers: Name: value; Name2: value (optional)"));
        assert_eq!(answer(&mut tab, &mut ctx, text("X-Key: 1")).as_deref(), Some("Add to agents (comma-separated)"));
        assert_eq!((tab.draft.url.as_str(), tab.draft.transport), ("https://d", Some(McpTransport::Http)));
        assert_eq!(tab.draft.pairs.get("X-Key").map(String::as_str), Some("1"));
        // a cancelled prompt asks nothing more and keeps the draft
        assert_eq!(answer(&mut tab, &mut ctx, Value::Null), None);
        assert_eq!(tab.draft.name, "docs");
    }

    #[test]
    fn an_answer_for_another_project_is_dropped() {
        let mut ctx = test_ctx();
        let mut tab = McpTab::new();
        let matrix = |name: &str| -> McpResponse {
            serde_json::from_value(serde_json::json!({
                "servers": [{ "name": name, "transport": "stdio", "command": "x", "args": [], "env": [], "url": null, "headers": [],
                    "builtIn": false, "agents": {}, "entries": [] }],
                "agents": []
            }))
            .expect("a matrix")
        };
        // P picks project A, then B before A's matrix is back: A's answer comes last
        tab.project = Some(("b".into(), "B".into()));
        tab.on_msg(Msg::new("", Task::Loaded(Some("b".into()), Ok(matrix("of-b")))), &mut ctx);
        tab.on_msg(Msg::new("", Task::Loaded(Some("a".into()), Ok(matrix("of-a")))), &mut ctx);
        assert_eq!(tab.servers()[0].name, "of-b");
        tab.on_msg(Msg::new("", Task::Changed(None, Ok(matrix("of-none")))), &mut ctx);
        assert_eq!(tab.servers()[0].name, "of-b", "a change asked without the project doesn't replace its matrix");
        tab.on_msg(Msg::new("", Task::Loaded(Some("a".into()), Err(anyhow::anyhow!("gone")))), &mut ctx);
        assert!(tab.error.is_none(), "nor does its error");
    }

    #[test]
    fn a_transport_of_a_newer_hub_keeps_the_matrix() {
        let m: McpResponse = serde_json::from_value(serde_json::json!({
            "servers": [{ "name": "live", "transport": "ws", "command": null, "args": [], "env": [], "url": "wss://x", "headers": [],
                "builtIn": false, "agents": { "codex": "managed" }, "entries": [{ "agent": "codex", "scope": "managed", "source": "/x", "enabled": true }] }],
            "agents": [{ "kind": "codex", "label": "Codex", "supported": true, "configPath": "/c", "transports": ["stdio", "ws"], "error": null }]
        }))
        .expect("the matrix is read");
        let tab = McpTab { data: Some(m.clone()), ..Default::default() };
        assert_eq!(tab.cell(&m.servers[0], &m.agents[0]).0, "  ?");
        assert!(!tab.details(&m.servers[0]).is_empty());
    }

    #[test]
    fn pairs_parse() {
        let m = McpTab::pairs("A=1; B = two", '=').expect("pairs");
        assert_eq!(m["A"], "1");
        assert_eq!(m["B"], "two");
        assert!(McpTab::pairs("", ':').expect("empty").is_empty());
        assert!(McpTab::pairs("nope", ':').is_err());
    }

    #[test]
    fn add_bodies() {
        let pairs = McpTab::pairs("K=v", '=').expect("pairs");
        let stdio = serde_json::to_value(input(
            "gh".into(),
            McpTransport::Stdio,
            Some("gh-mcp".into()),
            vec!["-x".into()],
            String::new(),
            pairs,
            vec!["codex".into()],
        ))
        .expect("json");
        assert_eq!(
            stdio,
            serde_json::json!({ "name": "gh", "transport": "stdio", "command": "gh-mcp", "args": ["-x"], "env": { "K": "v" }, "agents": ["codex"] })
        );
        let http = input("d".into(), McpTransport::Http, Some(String::new()), vec![], "https://d".into(), BTreeMap::new(), vec![]);
        let http = serde_json::to_value(http).expect("json");
        assert_eq!(http, serde_json::json!({ "name": "d", "transport": "http", "url": "https://d", "headers": {}, "agents": [] }));
    }
}
