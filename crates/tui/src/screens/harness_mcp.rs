//! Harness → MCP (the web app's MCP page): MCP servers × agents, read from each agent's own
//! config file. Enter toggles the agent column under the cursor (connect copies the server's
//! definition from another agent, disconnect removes it from that agent's user config), `a`
//! adds a server through prompts, `c` installs one from the catalog (the MCP Registry, or a
//! built-in list of popular servers for an empty search), `x` removes it from every agent.
//! Project servers and the hub's built-in server are read-only.

use crossterm::event::{KeyCode, KeyEvent};
use hubness_client::Method;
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
use serde_json::Value;

use super::harness_ext::tilde;
use super::kit::{MultiPick, Nav, click_items, click_select, clicked_row, s};
use super::session::enc;
use crate::core::Modal;
use crate::core::{Action, Ctx, Handled, Hit, Screen, decode};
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
) -> Value {
    let stdio = transport == McpTransport::Stdio;
    let input = McpServerInput {
        name,
        transport,
        command: command.filter(|_| stdio),
        args: stdio.then_some(args),
        env: stdio.then(|| pairs.clone()),
        url: (!stdio).then_some(url),
        headers: (!stdio).then_some(pairs),
        agents,
    };
    serde_json::to_value(input).unwrap_or_default()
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

    fn query(&self) -> String {
        self.project.as_ref().map(|(id, _)| format!("?project={}", enc(id))).unwrap_or_default()
    }

    fn load(&self, ctx: &Ctx) {
        ctx.get("mcp", format!("/harness/mcp{}", self.query()));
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
        match server.agents.get(kind).copied().flatten() {
            Some(McpAgentScope::Builtin) => ctx.info("the hub attaches its built-in server to every hub session by itself"),
            Some(McpAgentScope::Project) => {
                let src = server.entries.iter().find(|e| e.agent == kind).map(|e| e.source.as_str()).unwrap_or("");
                ctx.info(format!("{name} comes from the project config {src} — edit that file"));
            }
            Some(McpAgentScope::User) => {
                ctx.info(format!("disconnecting {name} from {label}…"));
                ctx.send(
                    "changed",
                    Method::DELETE,
                    format!("/harness/mcp/{}/agents/{}{}", enc(name), enc(kind), self.query()),
                    Value::Null,
                );
            }
            None => {
                if let Some(e) = &agent.error {
                    return ctx.error(e.clone());
                }
                ctx.info(format!("connecting {name} to {label}…"));
                ctx.send("changed", Method::PUT, format!("/harness/mcp/{}/agents/{}{}", enc(name), enc(kind), self.query()), Value::Null);
            }
        }
    }

    fn submit(&mut self, kinds: Vec<String>, ctx: &mut Ctx) {
        let d = std::mem::take(&mut self.draft);
        ctx.info(format!("adding {}…", d.name));
        let transport = d.transport.unwrap_or(McpTransport::Stdio);
        let body = input(d.name, transport, Some(d.command), d.args, d.url, d.pairs, kinds);
        ctx.send("changed", Method::POST, format!("/harness/mcp{}", self.query()), body);
    }

    // ---------- the catalog ----------

    fn search(&mut self, cursor: Option<&str>, ctx: &mut Ctx) {
        let mut path = format!("/harness/mcp/catalog?q={}", enc(&self.query));
        if let Some(c) = cursor {
            path.push_str(&format!("&cursor={}", enc(c)));
        }
        ctx.info(if self.query.is_empty() {
            "loading popular servers…".to_string()
        } else {
            format!("searching the MCP Registry for “{}”…", self.query)
        });
        ctx.get(if cursor.is_some() { "catalog-more" } else { "catalog" }, path);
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
        ctx.pick("cat-entry", title, items);
    }

    fn option_label(o: &McpInstallOption) -> String {
        let kind = match o.kind {
            McpInstallKind::Remote => {
                return format!("remote {} · {}", o.transport.as_str().to_uppercase(), o.url.as_deref().unwrap_or_default());
            }
            McpInstallKind::Npm => "npm",
            McpInstallKind::Pypi => "pypi",
            McpInstallKind::Docker => "docker",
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
        ctx.prompt("cat-name", "MCP server name (letters, digits, - and _)", entry.suggested_name.clone());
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
                    "cat-args",
                    format!("Arguments for {cmd}: replace the <…> parts (split on spaces)"),
                    inst.args.join(" "),
                );
            }
            if !stdio && placeholder(&inst.url) {
                return ctx.prompt("cat-url", "URL: replace the {…} parts", inst.url.clone());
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
            return ctx.modal(Modal::Input { title, value, key: "cat-var".into(), secret: v.secret, multiline: false });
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
        self.pick_agents = MultiPick::new("cat-agents", format!("Install {} for", self.install.name), items, chosen);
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
        ctx.send("changed", Method::POST, format!("/harness/mcp{}", self.query()), body);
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
            let scope = if e.scope == hubness_core::McpScope::User { "user" } else { "project" };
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
                ctx.prompt("add-name", "MCP server name (letters, digits, - and _)", "");
            }
            "c" => ctx.prompt("cat-query", "Search the MCP Registry (empty: popular servers)", self.query.clone()),
            "r" => self.load(ctx),
            "x" => {
                if let Some(srv) = self.selected().filter(|s| !s.built_in) {
                    let name = srv.name;
                    ctx.confirm(
                        &format!("delete:{name}"),
                        "Remove MCP server",
                        format!("Remove {name} from every agent's user config?"),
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
                ctx.pick("project", "Show a project's MCP servers too", items);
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

    fn on_task(&mut self, key: &str, result: anyhow::Result<Value>, ctx: &mut Ctx) {
        match key {
            "mcp" => match decode::<McpResponse>(result) {
                Ok(v) => {
                    self.data = Some(v);
                    self.error = None;
                }
                Err(e) => self.error = Some(e.to_string()),
            },
            "changed" => {
                if let Some(v) = ctx.parse::<McpResponse>(result) {
                    self.data = Some(v);
                    ctx.info("saved to the agents' config files");
                }
            }
            "project" => {
                if let Ok(Value::String(id)) = result {
                    self.project = id.split_once('\u{1f}').map(|(i, n)| (i.to_string(), n.to_string()));
                    self.load(ctx);
                }
            }
            k if k.starts_with("delete:") => {
                if matches!(result, Ok(Value::Bool(true))) {
                    let name = &k["delete:".len()..];
                    ctx.send("changed", Method::DELETE, format!("/harness/mcp/{}{}", enc(name), self.query()), Value::Null);
                }
            }
            "cat-query" => {
                let Ok(Value::String(q)) = result else { return };
                self.query = q.trim().to_string();
                self.search(None, ctx);
            }
            "catalog" | "catalog-more" => {
                let Some(v) = ctx.parse::<McpCatalogResponse>(result) else { return };
                if key == "catalog" {
                    self.catalog = v.entries;
                } else {
                    self.catalog.extend(v.entries);
                }
                self.cursor = v.next_cursor;
                if self.catalog.is_empty() {
                    return ctx.info(format!("nothing found for “{}”", self.query));
                }
                ctx.info(format!("{} servers", self.catalog.len()));
                self.pick_entry(ctx);
            }
            "cat-entry" => {
                let Ok(Value::String(id)) = result else { return };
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
                        ctx.pick("cat-option", format!("{}: how to run it", entry.title), items);
                    }
                }
            }
            "cat-option" => {
                let Ok(Value::String(id)) = result else { return };
                let Some((e, o)) = id.split_once(':').and_then(|(e, o)| Some((e.parse::<usize>().ok()?, o.parse::<usize>().ok()?))) else {
                    return;
                };
                let Some(entry) = self.catalog.get(e).cloned() else { return };
                if let Some(option) = entry.options.get(o).cloned() {
                    self.choose_option(&entry, option, ctx);
                }
            }
            "cat-name" => {
                let Ok(Value::String(name)) = result else { return };
                let name = name.trim().to_string();
                if name.is_empty() {
                    return;
                }
                self.install.name = name;
                self.install.next = 0;
                self.ask_next(ctx);
            }
            "cat-args" => {
                let Ok(Value::String(text)) = result else { return };
                self.install.args = text.split_whitespace().map(String::from).collect();
                self.ask_next(ctx);
            }
            "cat-url" => {
                let Ok(Value::String(url)) = result else { return };
                self.install.url = url.trim().to_string();
                self.ask_next(ctx);
            }
            "cat-var" => {
                let Ok(Value::String(value)) = result else { return };
                let i = self.install.next.saturating_sub(1);
                let Some(v) = self.install.vars.get(i).cloned() else { return };
                let value = value.trim().to_string();
                if value.is_empty() && v.required {
                    ctx.error(format!("{} is required", v.name));
                } else {
                    if !value.is_empty() {
                        self.install.values.insert(v.name, value);
                    }
                    self.install.next += 1;
                }
                self.ask_next(ctx);
            }
            "cat-agents" => {
                if self.pick_agents.answer(&result, ctx) == Some(true) {
                    self.install_submit(ctx);
                }
            }
            "add-name" => {
                let Ok(Value::String(name)) = result else { return };
                let name = name.trim().to_string();
                if name.is_empty() {
                    return;
                }
                self.draft.name = name;
                let items = vec![
                    ("stdio".to_string(), "stdio — a local command".to_string()),
                    ("http".to_string(), "HTTP — a remote server (streamable HTTP)".to_string()),
                    ("sse".to_string(), "SSE — a remote server (server-sent events)".to_string()),
                ];
                ctx.pick("add-transport", format!("{} — transport", self.draft.name), items);
            }
            "add-transport" => {
                let Ok(Value::String(tr)) = result else { return };
                let transport = McpTransport::ALL.into_iter().find(|t| t.as_str() == tr).unwrap_or(McpTransport::Stdio);
                self.draft.transport = Some(transport);
                if transport == McpTransport::Stdio {
                    ctx.prompt("add-command", "Command and arguments (split on spaces)", "");
                } else {
                    ctx.prompt("add-url", "URL (https://…)", "");
                }
            }
            "add-command" => {
                let Ok(Value::String(cmd)) = result else { return };
                let mut words = cmd.split_whitespace().map(String::from);
                self.draft.command = words.next().unwrap_or_default();
                self.draft.args = words.collect();
                ctx.prompt("add-pairs", "Environment: KEY=value; KEY2=value (optional)", "");
            }
            "add-url" => {
                let Ok(Value::String(url)) = result else { return };
                self.draft.url = url.trim().to_string();
                ctx.prompt("add-pairs", "Headers: Name: value; Name2: value (optional)", "");
            }
            "add-pairs" => {
                let Ok(Value::String(text)) = result else { return };
                let transport = self.draft.transport.unwrap_or(McpTransport::Stdio);
                match Self::pairs(&text, if transport == McpTransport::Stdio { '=' } else { ':' }) {
                    Ok(p) => self.draft.pairs = p,
                    Err(e) => return ctx.error(e),
                }
                let usable: Vec<String> = self
                    .agents()
                    .iter()
                    .filter(|a| a.supported && a.error.is_none() && a.transports.contains(&transport))
                    .map(|a| a.kind.clone())
                    .collect();
                ctx.prompt("add-agents", "Add to agents (comma-separated)", usable.join(", "));
            }
            "add-agents" => {
                let Ok(Value::String(text)) = result else { return };
                let kinds: Vec<String> = text.split([',', ' ']).map(str::trim).filter(|k| !k.is_empty()).map(String::from).collect();
                self.submit(kinds, ctx);
            }
            _ => {}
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
        let stdio =
            input("gh".into(), McpTransport::Stdio, Some("gh-mcp".into()), vec!["-x".into()], String::new(), pairs, vec!["codex".into()]);
        assert_eq!(
            stdio,
            serde_json::json!({ "name": "gh", "transport": "stdio", "command": "gh-mcp", "args": ["-x"], "env": { "K": "v" }, "agents": ["codex"] })
        );
        let http = input("d".into(), McpTransport::Http, Some(String::new()), vec![], "https://d".into(), BTreeMap::new(), vec![]);
        assert_eq!(http, serde_json::json!({ "name": "d", "transport": "http", "url": "https://d", "headers": {}, "agents": [] }));
    }
}
