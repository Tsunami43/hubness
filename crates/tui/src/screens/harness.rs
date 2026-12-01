//! Harness (the web app's Harness page): a tab per agent CLI — version and updates, sign-in
//! and plan, provider accounts, limits, models and the default model, usage. Install, update,
//! sign in and sign out run as terminal jobs inside the TUI (interactive, so device codes and
//! prompts work); commands that need root are only shown and copied. The first tabs are MCP
//! servers and skills across the agents; each agent tab also lists its skills, rules, subagents,
//! commands and plugins (`[` / `]` switch the section).

use crossterm::event::{KeyCode, KeyEvent};
use hubness_client::Method;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};
use serde_json::{Value, json};

use hubness_core::{
    AccountMode, AccountOpResult, AgentsResponse, HarnessAction, HarnessActionId as Id, HarnessInfo, HarnessOneResponse, HarnessProtocol,
    LimitWindow, ModelOption, ModelStyle, VersionStatus,
};

use super::harness_ext::{ExtTask, ExtView, SECTIONS};
use super::harness_mcp::McpTab;
use super::harness_skills::SkillsTab;
use super::kit::{bar_with, copy, report, report_output, row, since, until};
use super::tabs::{Tab, Tabs};
use crate::core::{Action, Ctx, Handled, Hit, Msg, Reply, Screen};
use crate::ui::term::JobTerm;
use crate::ui::{Theme, block};

// ---------- the screen: one tab per agent ----------

pub struct HarnessScreen {
    initial: Option<String>,
    tabs: Option<Tabs>,
    /// Why there are no tabs: the agent list could not be read (shown instead of "Loading").
    error: Option<String>,
}

/// The screen's own job: the agent list its tabs are made of.
struct AgentsLoaded(anyhow::Result<AgentsResponse>);

impl HarnessScreen {
    pub fn new(kind: Option<&str>) -> Self {
        Self { initial: kind.map(String::from), tabs: None, error: None }
    }

    /// Build the tabs from the agent list (`GET /api/agents`, in the server's order).
    fn build(&mut self, agents: &AgentsResponse, ctx: &mut Ctx) {
        if agents.agents.is_empty() {
            return;
        }
        let mut tabs: Vec<Tab> = vec![
            Tab::new("mcp", "MCP", Box::new(McpTab::new())),
            Tab::new("mcp-projects", "MCP · projects", Box::new(crate::screens::project_mcp::ProjectServers::default())),
            Tab::new("skills", "Skills", Box::new(SkillsTab::new())),
        ];
        tabs.extend(agents.agents.iter().map(|a| Tab::new(a.kind.clone(), a.label.clone(), Box::new(AgentTab::new(&a.kind)))));
        let mut tabs = Tabs::new(tabs);
        if let Some(i) = self.initial.as_deref().and_then(|k| tabs.tabs.iter().position(|t| t.id == k)) {
            tabs.active = i;
        }
        tabs.on_show(ctx);
        self.tabs = Some(tabs);
    }
}

impl Screen for HarnessScreen {
    fn title(&self) -> String {
        match &self.tabs {
            Some(t) => format!("Harness · {}", t.tabs[t.active].label),
            None => "Harness".into(),
        }
    }

    fn on_show(&mut self, ctx: &mut Ctx) {
        match &mut self.tabs {
            Some(t) => t.on_show(ctx),
            None if !ctx.shared.agent_list().is_empty() => {
                if let Some(agents) = ctx.shared.agents.clone() {
                    self.build(&agents, ctx);
                }
            }
            None => {
                self.error = None;
                ctx.call(|c| async move { c.agents().await }, AgentsLoaded)
            }
        }
    }

    fn draw(&mut self, f: &mut Frame, area: Rect, ctx: &Ctx) {
        match &mut self.tabs {
            Some(t) => t.draw(f, area, ctx),
            None => {
                let text = match &self.error {
                    Some(e) => format!("The hub's agents can't be read: {e}\n\nr tries again."),
                    None => "Loading the agents…".to_string(),
                };
                f.render_widget(Paragraph::new(text).wrap(Wrap { trim: false }).block(block("Harness", false)), area)
            }
        }
    }

    fn on_key(&mut self, k: KeyEvent, ctx: &mut Ctx) -> Handled {
        match &mut self.tabs {
            Some(t) => t.on_key(k, ctx),
            None => Handled::No,
        }
    }

    fn on_msg(&mut self, msg: Msg, ctx: &mut Ctx) {
        let msg = match &mut self.tabs {
            Some(t) => match t.on_msg(msg, ctx) {
                Some(m) => m,
                None => return,
            },
            None => msg,
        };
        let Ok(AgentsLoaded(result)) = msg.take() else { return };
        match result {
            Ok(agents) => {
                if self.tabs.is_none() {
                    self.build(&agents, ctx);
                }
                self.error = self.tabs.is_none().then(|| "the hub lists no agents".to_string());
                ctx.shared.agents = Some(agents);
            }
            // a hub of another version, or one that doesn't answer: said here, not "Loading" for good
            Err(e) => self.error = Some(e.to_string()),
        }
    }

    /// Answers of the tabs' own requests (`ctx.get` / `send`, keyed per tab): the MCP · projects
    /// tab and the prompts of its forms.
    fn on_task(&mut self, key: &str, result: anyhow::Result<Value>, ctx: &mut Ctx) {
        if let Some(t) = &mut self.tabs {
            t.on_task(key, result, ctx);
        }
    }

    fn on_stream(&mut self, key: &str, msg: Value, ctx: &mut Ctx) {
        if let Some(t) = &mut self.tabs {
            t.on_stream(key, msg, ctx);
        }
    }

    fn actions(&self) -> Vec<Action> {
        match &self.tabs {
            Some(t) => t.actions(),
            None if self.error.is_some() => vec![Action::new("r", "Read the agents again")],
            None => vec![],
        }
    }

    fn tab_names(&self) -> Vec<String> {
        self.tabs.as_ref().map(|t| t.names()).unwrap_or_default()
    }

    fn help(&self) -> Option<String> {
        self.tabs.as_ref().and_then(|t| t.help())
    }

    fn on_click(&mut self, id: &str, ctx: &mut Ctx) {
        if let Some(t) = &mut self.tabs {
            t.on_click(id, ctx);
        }
    }

    fn on_mouse(&mut self, m: crossterm::event::MouseEvent, ctx: &mut Ctx) -> Handled {
        self.tabs.as_mut().map(|t| t.on_mouse(m, ctx)).unwrap_or(Handled::No)
    }

    fn hints(&self) -> Vec<(String, String)> {
        self.tabs.as_ref().map(|t| t.hints()).unwrap_or_default()
    }

    fn on_action(&mut self, key: &str, ctx: &mut Ctx) {
        match &mut self.tabs {
            Some(t) => t.on_action(key, ctx),
            None if key == "r" && self.error.is_some() => self.on_show(ctx),
            None => {}
        }
    }

    fn captures_text(&self) -> bool {
        self.tabs.as_ref().is_some_and(|t| t.captures_text())
    }

    fn mode(&self) -> Option<&'static str> {
        self.tabs.as_ref().and_then(|t| t.mode())
    }

    fn on_paste(&mut self, text: &str, ctx: &mut Ctx) {
        if let Some(t) = &mut self.tabs {
            t.on_paste(text, ctx);
        }
    }
}

// ---------- labels ----------

/// «Weekly · all models», «Weekly · Fable», «Session (5 h)», «Daily»… as /usage names them.
pub fn limit_label(w: &LimitWindow) -> String {
    if let Some(g) = w.group.as_ref().and_then(|g| g.as_deref()) {
        let base = match g {
            "session" => "Session (5 h)".to_string(),
            "daily" => "Daily".into(),
            "weekly" => "Weekly".into(),
            "monthly" => "Monthly".into(),
            other => other.to_string(),
        };
        return match w.scope.as_ref().and_then(|s| s.as_deref()) {
            Some(scope) => format!("{base} · {scope}"),
            None if g == "weekly" => format!("{base} · all models"),
            None => base,
        };
    }
    match w.id.as_str() {
        "five_hour" => "5-hour window".into(),
        "seven_day" => "Weekly".into(),
        "seven_day_opus" => "Weekly · Opus".into(),
        "seven_day_sonnet" => "Weekly · Sonnet".into(),
        id => id.replace('_', " "),
    }
}

/// Green below 70 %, yellow below 90 %, red above (the web app's limit bars).
fn limit_color(pct: f64) -> Color {
    let t = Theme::get();
    if pct >= 90.0 {
        t.danger
    } else if pct >= 70.0 {
        t.warn
    } else {
        t.ok
    }
}

/// A percentage as the web app prints it: whole numbers without decimals.
fn pct_text(pct: f64) -> String {
    if pct.fract() == 0.0 { format!("{}", pct as i64) } else { format!("{pct:.1}") }
}

/// The version badge: text and color.
fn badge(status: VersionStatus) -> (&'static str, Color) {
    let t = Theme::get();
    match status {
        VersionStatus::UpToDate => ("✓ Up to date", t.ok),
        VersionStatus::UpdateAvailable => ("↑ Update", t.warn),
        VersionStatus::NotInstalled => ("✗ Not installed", t.danger),
        VersionStatus::Unknown => ("? Unknown", t.muted),
    }
}

/// What an action is called in the UI.
fn action_label(id: Id) -> &'static str {
    match id {
        Id::Install => "Install",
        Id::Update => "Update",
        Id::Login => "Sign in",
        Id::LoginConsole => "Sign in with an API key",
        Id::Logout => "Sign out",
        // an action of a newer hub: shown with its command, never run from here
        Id::Unknown => "Action",
    }
}

/// The key of an action.
fn action_key(id: Id) -> &'static str {
    match id {
        Id::Install => "i",
        Id::Update => "U",
        Id::Login => "L",
        Id::LoginConsole => "K",
        Id::Logout => "o",
        Id::Unknown => "",
    }
}

/// A model of the `options` list is the current default (`default` stands for none set).
fn is_current(m: &ModelOption, current: Option<&str>) -> bool {
    match current {
        Some(c) => m.id == c || m.resolved.as_deref() == Some(c),
        None => m.id == "default",
    }
}

/// The last http(s) link in a terminal screen (a sign-in page).
pub fn last_link(text: &str) -> Option<String> {
    let joined = text.replace('\n', " ");
    joined
        .split_whitespace()
        .filter(|w| w.starts_with("https://") || w.starts_with("http://"))
        .map(|w| w.trim_end_matches(['.', ',', ')', '"', '\'', '>']).to_string())
        .next_back()
}

// ---------- one agent ----------

struct Job {
    term: JobTerm,
    action: Id,
    /// Typed input not sent yet: one request at a time keeps keystrokes in order.
    pending: String,
    sending: bool,
    /// Keys go to the terminal (INSERT); Ctrl+] leaves it for NORMAL and the screen's keys.
    focused: bool,
}

/// What comes back to an agent tab: its loads and jobs, and the answers of its prompts.
// a message is boxed once on its way (`Msg`): a large variant costs nothing
#[allow(clippy::large_enum_variant)]
enum Task {
    Info(anyhow::Result<HarnessOneResponse>),
    Agents(anyhow::Result<AgentsResponse>),
    /// Typed input reached the terminal job.
    Input(anyhow::Result<Value>),
    Killed(anyhow::Result<Value>),
    ConfirmLogout(bool),
    /// An action started: a terminal job, or `{ok, output}` when it finished at once.
    Started(Id, anyhow::Result<Value>),
    Copy(Option<String>),
    /// A provider account picked (`<provider>\u{1f}<account>`).
    Account(Option<String>),
    /// What to do with the picked account (`switch` / `logout`).
    AccountOp(Option<String>),
    ConfirmAccountLogout(bool),
    AccountDone(anyhow::Result<AccountOpResult>),
    /// A model picked (an id, `__custom` or `__clear`).
    Model(Option<String>),
    ModelId(Option<String>),
    ModelSaved(anyhow::Result<()>),
}

impl Job {
    fn input(&mut self, data: &str, ctx: &mut Ctx) {
        self.pending.push_str(data);
        self.flush(ctx);
    }

    fn flush(&mut self, ctx: &mut Ctx) {
        if self.sending || self.pending.is_empty() || !self.term.running {
            return;
        }
        self.sending = true;
        let data = std::mem::take(&mut self.pending);
        ctx.request(Method::POST, format!("/jobs/{}/input", self.term.id), json!({ "data": data }), Task::Input);
    }
}

pub struct AgentTab {
    kind: String,
    data: Option<HarnessOneResponse>,
    error: Option<String>,
    refreshing: bool,
    scroll: usize,
    max_scroll: usize,
    job: Option<Job>,
    /// The area the terminal gets (to start a job with the right size).
    area: Rect,
    /// A provider account picked for an operation: (provider, account id).
    account: Option<(String, String)>,
    /// 0 — the overview; 1… — a section of SECTIONS (skills, rules…).
    view: usize,
    ext: ExtView,
}

impl AgentTab {
    fn new(kind: &str) -> Self {
        Self {
            kind: kind.to_string(),
            data: None,
            error: None,
            refreshing: false,
            scroll: 0,
            max_scroll: 0,
            job: None,
            area: Rect::new(0, 0, 100, 30),
            account: None,
            view: 0,
            ext: ExtView::new(kind),
        }
    }

    fn info(&self) -> Option<&HarnessInfo> {
        self.data.as_ref().map(|d| &d.info)
    }

    /// The agent's name: its label once the harness is read.
    fn label(&self) -> String {
        self.info().map_or_else(|| self.kind.clone(), |i| i.label.clone())
    }

    fn load(&mut self, ctx: &Ctx, refresh: bool) {
        self.refreshing = refresh;
        let kind = self.kind.clone();
        ctx.call(move |c| async move { c.harness(&kind, refresh).await }, Task::Info);
    }

    /// The action `id`; a runnable one first (install may come as a script and a root
    /// package command).
    fn action(&self, id: Id) -> Option<&HarnessAction> {
        let all = &self.info()?.actions;
        all.iter().find(|a| a.id == id && a.runnable).or_else(|| all.iter().find(|a| a.id == id))
    }

    fn installed(&self) -> bool {
        self.info().is_some_and(|i| i.version.status != VersionStatus::NotInstalled)
    }

    fn providers(&self) -> bool {
        self.info().is_some_and(|i| i.account_mode == AccountMode::Providers)
    }

    /// The actions the card offers now (as the web app shows them).
    fn offered(&self) -> Vec<Id> {
        let Some(info) = self.info() else { return vec![] };
        let signed_in = info.auth.as_ref().is_some_and(|a| a.logged_in);
        let providers = self.providers();
        let mut out = vec![];
        if !self.installed() && self.action(Id::Install).is_some() {
            out.push(Id::Install);
        }
        if self.installed() {
            if info.version.status == VersionStatus::UpdateAvailable && self.action(Id::Update).is_some() {
                out.push(Id::Update);
            }
            if self.action(Id::Login).is_some() && (providers || !signed_in) {
                out.push(Id::Login);
            }
            if self.action(Id::LoginConsole).is_some() && !signed_in && !providers {
                out.push(Id::LoginConsole);
            }
            if self.action(Id::Logout).is_some() && signed_in && !providers {
                out.push(Id::Logout);
            }
        }
        out
    }

    fn run(&mut self, id: Id, ctx: &mut Ctx) {
        let Some(a) = self.action(id).cloned() else {
            ctx.error(format!("{}: not available", action_label(id)));
            return;
        };
        if !a.runnable {
            ctx.message(
                "Needs root",
                format!(
                    "The hub doesn’t run root commands. Run this in a terminal on the server:\n\n$ {}\n\n(c copies a command)",
                    a.command
                ),
            );
            return;
        }
        let (cols, rows) = JobTerm::size_for(self.area);
        ctx.info(format!("{} {}…", action_label(id), self.label()));
        // not `Client::harness_action`: an action may finish at once with `{ok, output}`
        let path = format!("/harness/{}/actions/{}", self.kind, id.as_str());
        ctx.request(Method::POST, path, json!({ "cols": cols, "rows": rows }), move |r| Task::Started(id, r));
    }

    fn close_job(&mut self, ctx: &mut Ctx) {
        if let Some(job) = self.job.take() {
            // a sign-in nobody finishes would hang forever: closing stops it (installs keep running)
            if job.term.running && matches!(job.action, Id::Login | Id::LoginConsole | Id::Logout) {
                ctx.request(Method::POST, format!("/jobs/{}/kill", job.term.id), Value::Null, Task::Killed);
            }
            ctx.close_stream("job");
            self.load(ctx, false);
        }
    }

    fn pick_model(&self, ctx: &mut Ctx) {
        let Some(info) = self.info() else { return };
        let current = info.default_model.as_deref();
        let models = &info.models;
        let mark = |on: bool| if on { "✓ " } else { "  " };
        let mut items: Vec<(String, String)> = vec![];
        match info.default_model_edit {
            Some(ModelStyle::Options) => {
                if let Some(c) = current.filter(|_| !models.iter().any(|m| is_current(m, current))) {
                    items.push((c.to_string(), format!("✓ {c}")));
                }
                for m in models {
                    let desc = m.description.as_deref().map(|d| format!(" — {d}")).unwrap_or_default();
                    let resolved = m.resolved.as_deref().map(|r| format!("  ({r})")).unwrap_or_default();
                    items.push((m.id.clone(), format!("{}{}{desc}{resolved}", mark(is_current(m, current)), m.label)));
                }
            }
            Some(ModelStyle::Search) => {
                items.push(("__clear".into(), format!("{}Agent default (no model set)", mark(current.is_none()))));
                items.push(("__custom".into(), "  Type a model id…".into()));
                for m in models {
                    items.push((m.id.clone(), format!("{}{}", mark(current == Some(m.id.as_str())), m.id)));
                }
            }
            Some(ModelStyle::Unknown) => {
                ctx.info("this hub sets the default model in a way this TUI doesn't know: use the web app, or a newer TUI");
                return;
            }
            None => {
                ctx.info("this agent's default model can't be set from the hub");
                return;
            }
        }
        ctx.pick(Reply::text(Task::Model), "Default model — used when a session has no model set", items);
    }

    fn set_model(&self, model: Option<&str>, ctx: &mut Ctx) {
        let (kind, model) = (self.kind.clone(), model.map(String::from));
        ctx.call(move |c| async move { c.set_default_model(&kind, model.as_deref()).await }, Task::ModelSaved);
    }

    fn lines(&self, ctx: &Ctx) -> Vec<Line<'static>> {
        let t = Theme::get();
        let mut l: Vec<Line<'static>> = vec![];
        let (Some(data), Some(info)) = (&self.data, self.info()) else { return l };
        let v = &info.version;
        let (btext, bcolor) = badge(v.status);
        let mut head = vec![Span::styled(info.label.clone(), t.bold())];
        if let Some(ver) = &v.installed {
            head.push(Span::styled(format!("  v{ver}"), t.muted_style()));
        }
        head.push(Span::styled(format!("   {btext}"), Style::default().fg(bcolor)));
        if let Some(latest) = &v.latest {
            head.push(Span::styled(format!("  (latest {latest})"), t.muted_style()));
        }
        l.push(Line::from(head));
        let checked = format!("   checked {}", since(&data.checked_at));
        let src = if self.installed() { format!("Installed via {}", v.source) } else { "Not installed".into() };
        l.push(Line::styled(format!("{src}{checked}{}", if self.refreshing { "   checking…" } else { "" }), t.muted_style()));
        let cmd = |a: &HarnessAction, key: Option<&str>| -> Line<'static> {
            let mut spans = vec![Span::styled("  $ ", t.muted_style()), Span::raw(a.command.clone())];
            if !a.runnable {
                spans.push(Span::styled("   [needs root — copy it into a terminal]", Style::default().fg(t.warn)));
            } else if let Some(k) = key {
                spans.push(Span::styled(format!("   {k} run"), t.accent_style()));
            }
            Line::from(spans)
        };

        if !self.installed() {
            let installs: Vec<&HarnessAction> = info.actions.iter().filter(|a| a.id == Id::Install).collect();
            if !installs.is_empty() {
                l.push(Line::raw(""));
                l.push(Line::raw("Not installed on this server. Install it here or copy the command into a terminal."));
                for a in installs {
                    l.push(cmd(a, Some("i")));
                }
            }
            return l;
        }
        if v.status == VersionStatus::UpdateAvailable
            && let Some(a) = self.action(Id::Update)
        {
            l.push(Line::raw(""));
            l.push(Line::styled(format!("Update available: {}", v.latest.as_deref().unwrap_or_default()), Style::default().fg(t.warn)));
            l.push(cmd(a, Some("U")));
        }
        if info.pinned {
            l.push(Line::styled("Adapter version is pinned", t.muted_style()));
        }

        // stats
        let auth = info.auth.as_ref();
        let signed_in = auth.is_some_and(|a| a.logged_in);
        let as_of = info.limits_as_of.as_deref().map(|x| format!("as of {}", since(x)));
        l.push(Line::raw(""));
        l.push(Line::styled("Overview", t.accent_style()));
        const W: usize = 18;
        if let Some(a) = auth {
            // a detail left out is one the agent doesn't report; null — unknown
            if signed_in && let Some(plan) = &a.plan {
                let detail = a.plan_detail.clone().flatten().map(|d| format!("  ({d})")).unwrap_or_default();
                l.push(row("Plan", format!("{}{detail}", plan.as_deref().unwrap_or("—")), W));
            }
            let value = if signed_in { a.method.clone().unwrap_or_else(|| "on".into()) } else { "No".into() };
            let until_ = a
                .expires_at
                .clone()
                .flatten()
                .filter(|_| signed_in)
                .map(|e| format!("  until {}", e.chars().take(10).collect::<String>()))
                .unwrap_or_default();
            l.push(row("Signed in", format!("{value}{until_}"), W));
        }
        if self.providers() {
            let mut provs: Vec<&str> = info.accounts.iter().filter_map(|x| x.provider.as_deref()).collect();
            provs.sort();
            provs.dedup();
            let names: Vec<&str> = info.accounts.iter().filter_map(|x| x.provider_name.as_deref()).collect();
            l.push(row("Providers", format!("{}  {}", provs.len(), names.join(", ")), W));
        }
        let models = &info.models;
        let def = info.default_model.as_deref().map(|m| format!("  default: {}", m.rsplit('/').next().unwrap_or(m))).unwrap_or_default();
        let models_value =
            if models.is_empty() { "—  Listed after the first session".to_string() } else { format!("{}{def}", models.len()) };
        l.push(row("Models", models_value, W));
        if let Some(u) = &info.usage {
            let tokens = u.tokens.as_deref().map(|x| format!("{x} tokens")).unwrap_or("—".into());
            let n = |x: Option<i64>| x.map_or_else(|| "—".to_string(), |v| v.to_string());
            l.push(row("Usage this year", format!("{tokens} · {} sessions · {} prompts", n(u.sessions), n(u.prompts)), W));
        }
        let pinned = if info.pinned { "  (adapter version is pinned)" } else { "" };
        let protocol = match info.protocol {
            HarnessProtocol::Acp => "ACP",
            HarnessProtocol::Cli => "CLI",
            HarnessProtocol::Unknown => "?",
        };
        l.push(row("Protocol", format!("{protocol}{pinned}"), W));

        // account(s)
        let accounts = &info.accounts;
        if self.providers() {
            l.push(Line::raw(""));
            l.push(Line::from(vec![
                Span::styled("Providers", t.accent_style()),
                Span::styled("  model provider accounts the agent can use — p switch / sign out · L connect", t.muted_style()),
            ]));
            if accounts.is_empty() {
                l.push(Line::styled("  No providers connected yet", t.muted_style()));
            }
            for acc in accounts {
                let many = accounts.iter().filter(|x| x.provider == acc.provider).count() > 1;
                let mut spans = vec![Span::raw(format!("  {}", acc.provider_name.as_deref().unwrap_or(&acc.label)))];
                if many && acc.active && acc.logged_in {
                    spans.push(Span::styled("  active", Style::default().fg(t.ok)));
                }
                if !acc.logged_in {
                    spans.push(Span::styled("  signed out", Style::default().fg(t.warn)));
                }
                let d = acc.detail.as_deref().unwrap_or_default();
                let detail = if many { format!("{} · {d}", acc.label) } else { d.to_string() };
                if !detail.is_empty() {
                    spans.push(Span::styled(format!("  {detail}"), t.muted_style()));
                }
                l.push(Line::from(spans));
            }
        } else if signed_in && let Some(a) = auth.filter(|a| a.email.is_some()) {
            l.push(Line::raw(""));
            l.push(Line::styled("Account", t.accent_style()));
            l.push(row("Email", a.email.clone().flatten().unwrap_or_else(|| "—".into()), W));
            if let Some(org) = a.org.clone().flatten() {
                l.push(row("Organization", org, W));
            }
            if let Some(x) = a.extra_usage.flatten() {
                l.push(row("Extra usage", if x { "on" } else { "off" }, W));
            }
            if self.action(Id::Logout).is_some() {
                l.push(Line::styled("  o sign out", t.accent_style()));
            }
        } else if !accounts.is_empty() {
            l.push(Line::raw(""));
            l.push(Line::styled("Account", t.accent_style()));
            for acc in accounts {
                let mut spans = vec![Span::raw(format!("  {}", acc.label))];
                if !acc.logged_in {
                    spans.push(Span::styled("  signed out", Style::default().fg(t.warn)));
                }
                if let Some(d) = &acc.detail {
                    spans.push(Span::styled(format!("  {d}"), t.muted_style()));
                }
                l.push(Line::from(spans));
            }
            if !signed_in && let Some(login) = self.action(Id::Login) {
                l.push(cmd(login, Some(action_key(Id::Login))));
                if self.action(Id::LoginConsole).is_some() {
                    l.push(Line::styled("  K sign in with an API key (pay per use) instead", t.accent_style()));
                }
            }
            if signed_in {
                l.push(Line::styled("  To switch accounts, sign out (o) and sign in with another one.", t.muted_style()));
            }
        }

        // limits
        if let Some(limits) = info.limits.as_ref().filter(|_| signed_in) {
            l.push(Line::raw(""));
            l.push(Line::from(vec![
                Span::styled("Usage limits", t.accent_style()),
                Span::styled(format!("  {}", as_of.unwrap_or_default()), t.muted_style()),
            ]));
            if limits.is_empty() {
                l.push(Line::styled("  No data yet — appears after the first run", t.muted_style()));
            }
            let now = super::kit::now_ms();
            for w in limits {
                let pct = w.utilization;
                let mut spans = vec![Span::raw(format!("  {:<28} ", limit_label(w)))];
                spans.extend(bar_with(pct, 30, limit_color(pct)));
                spans.push(Span::styled(format!(" {:>3}%", pct_text(pct)), t.bold()));
                if let Some(r) = &w.resets_at {
                    spans.push(Span::styled(format!("   resets {}", until(r, now)), t.muted_style()));
                }
                l.push(Line::from(spans));
            }
        }

        // default model / models (a way to set it this TUI doesn't know: shown, not offered)
        let edit = info.default_model_edit.filter(|e| *e != ModelStyle::Unknown);
        if edit.is_some() && (edit == Some(ModelStyle::Search) || !models.is_empty()) {
            l.push(Line::raw(""));
            let hint = if self.kind == "claude-code" {
                "written to ~/.claude/settings.json, like Enter in /model"
            } else {
                "used when a session has no model set"
            };
            l.push(Line::from(vec![
                Span::styled("Default model", t.accent_style()),
                Span::styled(format!("  {hint} — m change"), t.muted_style()),
            ]));
            let current = info.default_model.as_deref();
            if edit == Some(ModelStyle::Options) {
                if let Some(c) = current.filter(|_| !models.iter().any(|m| is_current(m, current))) {
                    l.push(Line::styled(format!("  ✓ {c}"), t.accent_style()));
                }
                for m in models {
                    let on = is_current(m, current);
                    let mut spans = vec![Span::styled(
                        format!("  {} {}", if on { "✓" } else { " " }, m.label),
                        if on { t.accent_style() } else { Style::default() },
                    )];
                    if let Some(d) = &m.description {
                        spans.push(Span::styled(format!("  {d}"), t.muted_style()));
                    }
                    if let Some(r) = &m.resolved {
                        spans.push(Span::styled(format!("  ({r})"), t.muted_style()));
                    }
                    l.push(Line::from(spans));
                }
            } else {
                l.push(Line::raw(format!("  {}", current.unwrap_or("— (the agent's own default)"))));
                l.push(Line::styled(format!("  {} models to pick from", models.len()), t.muted_style()));
            }
        } else if !models.is_empty() {
            l.push(Line::raw(""));
            l.push(Line::styled("Available models", t.accent_style()));
            let names: Vec<&str> = models.iter().map(|m| if m.label.is_empty() { m.id.as_str() } else { m.label.as_str() }).collect();
            l.push(Line::raw(format!("  {}", names.join(" · "))));
        }

        let _ = ctx;
        l
    }
}

impl AgentTab {
    /// One arm per job; the longer ones are the methods below.
    fn on_agent_task(&mut self, task: Task, ctx: &mut Ctx) {
        match task {
            Task::Info(result) => self.on_info(result),
            Task::Agents(result) => {
                if let Ok(v) = result {
                    ctx.shared.agents = Some(v);
                }
                if self.job.is_none() {
                    self.load(ctx, false);
                }
            }
            Task::Input(result) => {
                ctx.ok(result);
                if let Some(job) = &mut self.job {
                    job.sending = false;
                    job.flush(ctx);
                }
            }
            Task::Killed(result) => {
                ctx.ok(result);
            }
            Task::ConfirmLogout(yes) => {
                if yes {
                    self.run(Id::Logout, ctx);
                }
            }
            Task::Started(action, result) => self.on_started(action, result, ctx),
            Task::Copy(cmd) => {
                if let Some(cmd) = cmd {
                    copy(ctx, &cmd);
                }
            }
            Task::Account(id) => self.on_account_picked(id, ctx),
            Task::AccountOp(op) => self.on_account_op(op, ctx),
            Task::ConfirmAccountLogout(yes) => {
                if yes && let Some((p, a)) = self.account.clone() {
                    self.account_op(&p, &a, "logout", ctx);
                }
            }
            Task::AccountDone(result) => {
                self.account = None;
                match result {
                    Ok(v) => report_output(ctx, "account", v.ok, &v.output),
                    Err(e) => ctx.error(e),
                }
                self.load(ctx, false);
            }
            Task::Model(id) => self.on_model_picked(id, ctx),
            Task::ModelId(m) => {
                if let Some(m) = m {
                    let m = m.trim().to_string();
                    self.set_model((!m.is_empty()).then_some(m.as_str()), ctx);
                }
            }
            Task::ModelSaved(result) => {
                if ctx.ok(result).is_some() {
                    ctx.info("default model saved");
                }
                self.load(ctx, false);
            }
        }
    }

    fn on_info(&mut self, result: anyhow::Result<HarnessOneResponse>) {
        self.refreshing = false;
        match result {
            Ok(v) => {
                self.data = Some(v);
                self.error = None;
            }
            Err(e) => self.error = Some(e.to_string()),
        }
    }

    /// An action started: its terminal opens, or (finished at once) its result is reported.
    fn on_started(&mut self, action: Id, result: anyhow::Result<Value>, ctx: &mut Ctx) {
        let Some(v) = ctx.ok(result) else { return };
        if v["id"].is_string() {
            let term = JobTerm::new(&v);
            ctx.stream("job", term.stream_path());
            self.job = Some(Job { term, action, pending: String::new(), sending: false, focused: true });
            ctx.info("typing goes to the terminal · Ctrl+] leaves it (then w closes, x stops)");
        } else {
            // an action that finished at once: `{ok, output}`
            report(ctx, action_label(action), &v);
            self.load(ctx, false);
        }
    }

    fn on_account_picked(&mut self, id: Option<String>, ctx: &mut Ctx) {
        let Some((provider, account)) = id.as_deref().and_then(|id| id.split_once('\u{1f}')) else { return };
        self.account = Some((provider.to_string(), account.to_string()));
        let items = vec![("switch".to_string(), "Use this account".to_string()), ("logout".to_string(), "Sign out".to_string())];
        ctx.pick(Reply::text(Task::AccountOp), format!("{provider} · {account}"), items);
    }

    fn on_account_op(&mut self, op: Option<String>, ctx: &mut Ctx) {
        match (op, self.account.clone()) {
            (Some(op), Some((p, a))) if op == "logout" => {
                ctx.confirm(Reply::yes(Task::ConfirmAccountLogout), "Sign out", format!("Sign out of {p} ({a})?"), true);
            }
            (Some(op), Some((p, a))) => self.account_op(&p, &a, &op, ctx),
            _ => self.account = None,
        }
    }

    fn account_op(&self, provider: &str, account: &str, op: &str, ctx: &mut Ctx) {
        let (kind, provider, account, op) = (self.kind.clone(), provider.to_string(), account.to_string(), op.to_string());
        ctx.call(move |c| async move { c.account_op(&kind, &provider, &account, &op).await }, Task::AccountDone);
    }

    fn on_model_picked(&mut self, id: Option<String>, ctx: &mut Ctx) {
        match id.as_deref() {
            Some("__custom") => ctx.prompt(
                Reply::text(Task::ModelId),
                "Model id (provider/model)",
                self.info().and_then(|i| i.default_model.clone()).unwrap_or_default(),
            ),
            Some("__clear" | "default") => self.set_model(None, ctx),
            Some(m) => self.set_model(Some(m), ctx),
            None => {}
        }
    }

    fn set_view(&mut self, view: usize, ctx: &mut Ctx) {
        self.view = view % (SECTIONS.len() + 1);
        self.ext.reset_selection();
        if self.view > 0 && !self.ext.loaded {
            self.ext.load(ctx);
        }
    }

    /// The section pills: Overview, Skills 3, Rules 1… (clickable).
    fn draw_views(&self, f: &mut Frame, area: Rect, ctx: &Ctx) {
        let t = Theme::get();
        let mut spans = vec![Span::raw(" ")];
        let mut x = area.x + 1;
        let names = std::iter::once(("Overview".to_string(), 0)).chain(
            SECTIONS
                .iter()
                .enumerate()
                .map(|(i, (label, _))| (self.ext.count(i).map(|n| format!("{label} {n}")).unwrap_or(label.to_string()), i + 1)),
        );
        for (label, i) in names {
            let text = format!(" {label} ");
            let w = text.chars().count() as u16;
            ctx.click(
                Rect { x, y: area.y, width: w.min((area.x + area.width).saturating_sub(x)), height: 1 },
                Hit::Click(format!("view:{i}")),
            );
            spans.push(Span::styled(text, if i == self.view { t.key_style() } else { t.dim_style() }));
            spans.push(Span::raw(" "));
            x += w + 1;
        }
        spans.push(Span::styled("  [ ] switch", t.muted_style()));
        f.render_widget(Paragraph::new(Line::from(spans)), area);
    }
}

impl Screen for AgentTab {
    fn title(&self) -> String {
        self.kind.clone()
    }

    fn on_show(&mut self, ctx: &mut Ctx) {
        if self.job.is_none() {
            self.load(ctx, false);
        }
    }

    fn captures_text(&self) -> bool {
        self.job.as_ref().is_some_and(|j| j.term.running && j.focused) || self.ext.editing()
    }

    fn mode(&self) -> Option<&'static str> {
        self.ext.mode()
    }

    fn hints(&self) -> Vec<(String, String)> {
        self.ext.hints().unwrap_or_else(|| self.actions().into_iter().map(|a| (a.key.to_string(), a.label)).collect())
    }

    fn on_click(&mut self, id: &str, ctx: &mut Ctx) {
        if self.job.is_some() {
            return;
        }
        if let Some(v) = id.strip_prefix("view:").and_then(|v| v.parse().ok()) {
            if !self.ext.editing() {
                self.set_view(v, ctx);
            }
        } else if self.view > 0 {
            self.ext.on_click(id, self.view - 1, ctx);
        }
    }

    fn actions(&self) -> Vec<Action> {
        if let Some(job) = &self.job {
            let mut a = vec![Action::new("w", "Close the terminal")];
            if job.term.running {
                if !job.focused {
                    a.push(Action::new("i", "Type into the terminal"));
                }
                a.push(Action::new("x", "Stop the job"));
            }
            a.push(Action::new("O", "Open the link shown in the terminal"));
            return a;
        }
        if self.ext.editing() {
            return vec![];
        }
        let sections = [Action::new("[", "Previous section (overview, skills, rules…)"), Action::new("]", "Next section")];
        if self.view > 0 {
            let mut a = self.ext.actions(self.view - 1);
            a.extend(sections);
            return a;
        }
        let mut a = vec![Action::new("r", "Refresh (re-check version, update, sign-in)")];
        a.extend(sections);
        let Some(info) = self.info() else { return a };
        for id in self.offered() {
            let label = if id == Id::Login && self.providers() { "Connect provider" } else { action_label(id) };
            a.push(Action::new(action_key(id), label));
        }
        if self.providers() && !info.accounts.is_empty() {
            a.push(Action::new("p", "Provider account: use / sign out"));
        }
        let edit = info.default_model_edit;
        if edit == Some(ModelStyle::Search) || (edit == Some(ModelStyle::Options) && !info.models.is_empty()) {
            a.push(Action::new("m", "Default model"));
        }
        if !info.actions.is_empty() {
            a.push(Action::new("c", "Copy a command"));
        }
        a
    }

    fn on_action(&mut self, key: &str, ctx: &mut Ctx) {
        if self.job.is_some() {
            match key {
                "w" => self.close_job(ctx),
                "x" => {
                    if let Some(j) = &self.job {
                        ctx.request(Method::POST, format!("/jobs/{}/kill", j.term.id), Value::Null, Task::Killed);
                    }
                }
                "O" => match self.job.as_ref().and_then(|j| last_link(&j.term.contents())) {
                    Some(url) => ctx.open_url(url),
                    None => ctx.info("no link in the terminal yet"),
                },
                _ => {}
            }
            return;
        }
        if self.view > 0 && self.ext.on_action(key, self.view - 1, ctx) {
            return;
        }
        match key {
            "[" => return self.set_view(self.view + SECTIONS.len(), ctx),
            "]" => return self.set_view(self.view + 1, ctx),
            _ if self.view > 0 => return,
            _ => {}
        }
        match key {
            "r" => self.load(ctx, true),
            "o" => ctx.confirm(Reply::yes(Task::ConfirmLogout), "Sign out", format!("Sign out of {}?", self.label()), true),
            "p" => {
                let Some(info) = self.info() else { return };
                let items = info
                    .accounts
                    .iter()
                    .map(|a| {
                        let state = if a.active { " (active)" } else { "" };
                        let provider = a.provider.as_deref().unwrap_or_default();
                        (
                            format!("{provider}\u{1f}{}", a.id),
                            format!("{} — {}{state}", a.provider_name.as_deref().unwrap_or(provider), a.label),
                        )
                    })
                    .collect();
                ctx.pick(Reply::text(Task::Account), "Provider account", items);
            }
            "m" => self.pick_model(ctx),
            "c" => {
                let Some(info) = self.info() else { return };
                let items = info
                    .actions
                    .iter()
                    .map(|a| {
                        let root = if a.runnable { "" } else { "  [needs root]" };
                        (a.command.clone(), format!("{}: {}{root}", action_label(a.id), a.command))
                    })
                    .collect();
                ctx.pick(Reply::text(Task::Copy), "Copy a command", items);
            }
            k => {
                if let Some(id) = self.offered().into_iter().find(|id| action_key(*id) == k) {
                    self.run(id, ctx);
                }
            }
        }
    }

    fn on_key(&mut self, k: KeyEvent, ctx: &mut Ctx) -> Handled {
        if let Some(job) = &mut self.job {
            if job.term.running && job.focused {
                // Ctrl+] (some terminals report it as Ctrl+5) leaves the terminal
                let leave = k.modifiers.contains(crossterm::event::KeyModifiers::CONTROL)
                    && matches!(k.code, KeyCode::Char(']') | KeyCode::Char('5'));
                if leave {
                    job.focused = false;
                    ctx.info("left the terminal — i / Enter goes back in, w closes, x stops");
                } else if let Some(data) = JobTerm::key_bytes(k) {
                    job.input(&data, ctx);
                }
                return Handled::Yes;
            }
            if job.term.running {
                return match k.code {
                    KeyCode::Enter | KeyCode::Char('i') => {
                        job.focused = true;
                        Handled::Yes
                    }
                    _ => Handled::No,
                };
            }
            return match k.code {
                KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q') => {
                    self.close_job(ctx);
                    Handled::Yes
                }
                _ => Handled::No,
            };
        }
        if self.view > 0 {
            return self.ext.on_key(k, self.view - 1, ctx);
        }
        match k.code {
            KeyCode::Down | KeyCode::Char('j') => self.scroll = (self.scroll + 1).min(self.max_scroll),
            KeyCode::Up | KeyCode::Char('k') => self.scroll = self.scroll.saturating_sub(1),
            KeyCode::PageDown => self.scroll = (self.scroll + 10).min(self.max_scroll),
            KeyCode::PageUp => self.scroll = self.scroll.saturating_sub(10),
            KeyCode::Home | KeyCode::Char('g') => self.scroll = 0,
            KeyCode::End | KeyCode::Char('G') => self.scroll = self.max_scroll,
            _ => return Handled::No,
        }
        Handled::Yes
    }

    fn on_paste(&mut self, text: &str, ctx: &mut Ctx) {
        if let Some(job) = self.job.as_mut().filter(|j| j.term.running) {
            job.input(text, ctx);
        } else if self.ext.editing() {
            self.ext.on_paste(text);
        }
    }

    fn on_stream(&mut self, key: &str, msg: Value, ctx: &mut Ctx) {
        if key != "job" {
            return;
        }
        let Some(job) = &mut self.job else { return };
        if msg["type"] == "__ended" {
            return;
        }
        let was_running = job.term.running;
        job.term.on_stream(&msg);
        if was_running && !job.term.running {
            let ok = job.term.exit_code == Some(0);
            if ok {
                ctx.info(format!("{} finished — Esc closes the terminal", job.term.title));
            } else {
                ctx.error(format!(
                    "{} exited with code {} — Esc closes the terminal",
                    job.term.title,
                    job.term.exit_code.map_or("?".into(), |c| c.to_string())
                ));
            }
            // the hub drops its harness cache when the job exits: re-read it and the agent list
            ctx.call(|c| async move { c.agents().await }, Task::Agents);
        }
    }

    fn on_msg(&mut self, msg: Msg, ctx: &mut Ctx) {
        match msg.take::<Task>() {
            Ok(task) => self.on_agent_task(task, ctx),
            Err(msg) => {
                if let Ok(task) = msg.take::<ExtTask>() {
                    // the section on display (none on the overview): a file opened for a
                    // section the user has left is not put over what they look at now
                    self.ext.on_msg(task, self.view.checked_sub(1), ctx);
                }
            }
        }
    }

    fn draw(&mut self, f: &mut Frame, area: Rect, ctx: &Ctx) {
        let t = Theme::get();
        if let Some(job) = &mut self.job {
            let [hint, term] = Layout::vertical([Constraint::Length(1), Constraint::Min(5)]).areas(area);
            self.area = term;
            let state = match (job.term.running, job.term.exit_code) {
                (true, _) => "running — keys go to the terminal".to_string(),
                (false, Some(0)) => "done — Esc closes".to_string(),
                (false, Some(c)) => format!("failed (exit code {c}) — Esc closes"),
                (false, None) => "stopped — Esc closes".to_string(),
            };
            f.render_widget(
                Paragraph::new(Line::styled(
                    " Open the sign-in link (Ctrl+] then O), finish there, then paste the code here if asked.   Ctrl+] then w close · x stop",
                    t.muted_style(),
                )),
                hint,
            );
            let title = format!("{} — {state}", job.term.title);
            job.term.draw(f, term, block(title, job.term.running));
            return;
        }
        let [views, area] = Layout::vertical([Constraint::Length(1), Constraint::Min(3)]).areas(area);
        if !self.ext.editing() {
            self.draw_views(f, views, ctx);
        }
        if self.view > 0 {
            let body = if self.ext.editing() { Rect { y: views.y, height: area.height + 1, ..area } } else { area };
            self.ext.draw(f, body, self.view - 1, ctx);
            return;
        }
        self.area = area;
        if self.data.is_none() {
            let text = self.error.clone().unwrap_or_else(|| "Checking the harness…".into());
            f.render_widget(Paragraph::new(text).wrap(Wrap { trim: false }).block(block(self.kind.clone(), false)), area);
            return;
        }
        let mut lines = self.lines(ctx);
        if let Some(e) = &self.error {
            lines.insert(0, Line::styled(e.clone(), Style::default().fg(t.danger)));
        }
        let b = block(self.label(), true);
        let inner = b.inner(area);
        // wrap ourselves, so scrolling knows the real height
        let wrapped: Vec<Line> = lines.into_iter().flat_map(|l| crate::ui::wrap(l, inner.width as usize)).collect();
        self.max_scroll = wrapped.len().saturating_sub(inner.height as usize);
        self.scroll = self.scroll.min(self.max_scroll);
        f.render_widget(Paragraph::new(wrapped).scroll((self.scroll as u16, 0)).block(b), area);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_harness_screen_passes_its_tabs_answers_on() {
        crate::screens::tabs::forwarding::check(HarnessScreen::new(None), |s, tabs| s.tabs = Some(tabs));
    }

    #[tokio::test]
    async fn an_agent_list_that_cant_be_read_is_shown_not_loading_for_good() {
        let mut ctx = crate::core::test_ctx();
        let mut screen = HarnessScreen::new(None);
        screen.on_show(&mut ctx);
        assert!(screen.error.is_none() && screen.actions().is_empty());
        screen.on_msg(Msg::new("", AgentsLoaded(Err(anyhow::anyhow!("unexpected response (missing field `label`)")))), &mut ctx);
        assert!(screen.tabs.is_none());
        assert!(screen.error.as_deref().is_some_and(|e| e.contains("missing field")));
        assert_eq!(screen.actions().iter().map(|a| a.key).collect::<Vec<_>>(), ["r"], "r reads them again");
        screen.on_action("r", &mut ctx);
        assert!(screen.error.is_none(), "asked again");
        // a hub that lists no agents is not "loading" either
        let none = AgentsResponse { agents: vec![], default_kind: "claude-code".into() };
        screen.on_msg(Msg::new("", AgentsLoaded(Ok(none))), &mut ctx);
        assert!(screen.tabs.is_none() && screen.error.is_some());
        // an agent list with a model style of a newer hub still builds the tabs
        let newer: AgentsResponse = serde_json::from_value(json!({
            "agents": [{ "kind": "x", "label": "X", "available": true, "detail": "1", "modelStyle": "tree" }], "defaultKind": "x"
        }))
        .unwrap();
        screen.on_msg(Msg::new("", AgentsLoaded(Ok(newer))), &mut ctx);
        assert!(screen.tabs.is_some() && screen.error.is_none());
    }

    #[test]
    fn hints_name_the_keys_that_run() {
        // the sign-in line of the card names the key of the action, not `l` (that is "right")
        assert_eq!(action_key(Id::Login), "L");
        assert_eq!(action_key(Id::Unknown), "", "an action of a newer hub has no key here");
        assert_eq!(action_label(Id::Unknown), "Action");
    }

    fn window(v: Value) -> LimitWindow {
        let mut v = v;
        v["utilization"] = json!(0);
        v["resetsAt"] = Value::Null;
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn limit_labels() {
        assert_eq!(limit_label(&window(json!({ "id": "weekly_all", "group": "weekly", "scope": null }))), "Weekly · all models");
        assert_eq!(limit_label(&window(json!({ "id": "w", "group": "weekly", "scope": "Fable" }))), "Weekly · Fable");
        assert_eq!(limit_label(&window(json!({ "id": "session", "group": "session" }))), "Session (5 h)");
        assert_eq!(limit_label(&window(json!({ "id": "seven_day_opus" }))), "Weekly · Opus");
        assert_eq!(limit_label(&window(json!({ "id": "some_window" }))), "some window");
        assert_eq!((pct_text(40.0), pct_text(12.5)), ("40".to_string(), "12.5".to_string()));
    }

    #[test]
    fn links_in_terminal_text() {
        let text = "Open this page:\nhttps://example.com/device?code=AB-CD.\nthen paste the code";
        assert_eq!(last_link(text).as_deref(), Some("https://example.com/device?code=AB-CD"));
        assert_eq!(last_link("no link here"), None);
    }

    #[test]
    fn offered_actions_follow_the_state() {
        let info = |version: Value, actions: Value, auth: Value| -> Option<HarnessOneResponse> {
            let v = json!({ "checkedAt": "2026-01-01T00:00:00.000Z", "info": {
                "kind": "x", "label": "X", "protocol": "acp", "pinned": false,
                "version": version, "actions": actions, "accounts": [], "auth": auth, "accountMode": "single",
                "limits": null, "limitsAsOf": null, "models": [], "defaultModel": null, "defaultModelEdit": null, "usage": null,
            }});
            Some(serde_json::from_value(v).unwrap())
        };
        let action = |id: &str| json!({ "id": id, "command": "x", "runnable": true, "interactive": true });
        let mut tab = AgentTab::new("x");
        tab.data = info(
            json!({ "installed": null, "latest": null, "status": "not-installed", "source": "—", "updateCommand": null }),
            json!([action("install")]),
            Value::Null,
        );
        assert_eq!(tab.offered(), vec![Id::Install]);
        tab.data = info(
            json!({ "installed": "1", "latest": "2", "status": "update-available", "source": "npm", "updateCommand": "x" }),
            json!([action("update"), action("login"), action("logout")]),
            json!({ "loggedIn": true, "method": null }),
        );
        assert_eq!(tab.offered(), vec![Id::Update, Id::Logout]);
    }
}
