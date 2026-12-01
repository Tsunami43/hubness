//! The MCP tab of a project or group: which of the MCP servers the hub keeps its agent
//! sessions get for each turn, and what each is for here (the note goes to the agent with the
//! server's description) — the web app's MCP tab. The servers themselves are added in
//! Harness → MCP → For projects.
use crossterm::event::{KeyCode, KeyEvent};
use hubness_client::Method;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{List, ListItem, Paragraph, Wrap};
use serde_json::{Value, json};

use crate::core::{Action, Ctx, Handled, Screen};
use crate::screens::kit::{Nav, s};
use crate::screens::session::enc;
use crate::ui::{Theme, block};

/// How a server runs, in one line: its command, or its address.
pub fn how_run(server: &Value) -> String {
    if s(&server["transport"], "stdio") == "stdio" {
        let mut parts = vec![s(&server["command"], "").to_string()];
        parts.extend(server["args"].as_array().into_iter().flatten().filter_map(|a| a.as_str().map(str::to_string)));
        parts.retain(|p| !p.is_empty());
        parts.join(" ")
    } else {
        s(&server["url"], "").to_string()
    }
}

/// The bindings as `(server id, note)` with one replaced, added or removed.
pub fn with_note(current: &[(String, String)], id: &str, note: Option<&str>) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = current.iter().filter(|(x, _)| x != id).cloned().collect();
    if let Some(n) = note {
        match current.iter().position(|(x, _)| x == id) {
            Some(i) => out.insert(i.min(out.len()), (id.to_string(), n.to_string())),
            None => out.push((id.to_string(), n.to_string())),
        }
    }
    out
}

pub struct McpBindings {
    /// `projects/<id>` or `groups/<id>`.
    base: String,
    nav: Nav,
    bindings: Vec<Value>,
    all: Vec<Value>,
    loaded: bool,
    /// The server being attached, waiting for its note.
    adding: Option<String>,
}

impl McpBindings {
    pub fn project(id: &str) -> Self {
        Self::new(format!("projects/{}", enc(id)))
    }

    pub fn group(id: &str) -> Self {
        Self::new(format!("groups/{}", enc(id)))
    }

    fn new(base: String) -> Self {
        Self { base, nav: Nav::default(), bindings: vec![], all: vec![], loaded: false, adding: None }
    }

    fn reload(&self, ctx: &mut Ctx) {
        ctx.get("bindings", format!("/{}/mcp-servers", self.base));
        ctx.get("all", "/mcp-servers");
    }

    fn current(&self) -> Vec<(String, String)> {
        self.bindings.iter().map(|b| (s(&b["server"]["id"], "").to_string(), s(&b["note"], "").to_string())).collect()
    }

    fn save(&mut self, list: Vec<(String, String)>, ctx: &mut Ctx) {
        let body: Vec<Value> = list.iter().map(|(id, note)| json!({ "serverId": id, "note": note })).collect();
        ctx.send("saved", Method::PUT, format!("/{}/mcp-servers", self.base), json!({ "bindings": body }));
    }

    fn selected(&self) -> Option<&Value> {
        self.nav.selected().and_then(|i| self.bindings.get(i))
    }
}

impl Screen for McpBindings {
    fn title(&self) -> String {
        "MCP".into()
    }

    fn on_show(&mut self, ctx: &mut Ctx) {
        self.reload(ctx);
    }

    fn actions(&self) -> Vec<Action> {
        let mut a = vec![Action::new("a", "Attach an MCP server")];
        if self.selected().is_some() {
            a.push(Action::new("e", "Edit the note of the selected server"));
            a.push(Action::new("x", "Detach the selected server"));
        }
        a.push(Action::new("r", "Reload"));
        a
    }

    fn on_action(&mut self, key: &str, ctx: &mut Ctx) {
        match key {
            "a" => {
                let bound = self.current();
                let items: Vec<(String, String)> = self
                    .all
                    .iter()
                    .filter(|x| !bound.iter().any(|(id, _)| x["id"].as_str() == Some(id)))
                    .map(|x| (s(&x["id"], "").to_string(), format!("{} — {}", s(&x["name"], ""), how_run(x))))
                    .collect();
                if items.is_empty() {
                    ctx.info(if self.all.is_empty() {
                        "No MCP servers for projects yet — add them in Harness → MCP."
                    } else {
                        "Every MCP server is attached already."
                    });
                } else {
                    ctx.pick("attach", "Attach an MCP server", items);
                }
            }
            "e" => {
                if let Some(b) = self.selected() {
                    let id = s(&b["server"]["id"], "").to_string();
                    let title = format!("What {} is for here (agents read it)", s(&b["server"]["name"], ""));
                    ctx.prompt(format!("note:{id}"), title, s(&b["note"], ""));
                }
            }
            "x" => {
                if let Some(id) = self.selected().map(|b| s(&b["server"]["id"], "").to_string()) {
                    let list = with_note(&self.current(), &id, None);
                    self.save(list, ctx);
                }
            }
            "r" => self.reload(ctx),
            _ => {}
        }
    }

    fn on_key(&mut self, k: KeyEvent, ctx: &mut Ctx) -> Handled {
        let n = self.bindings.len();
        if k.code == KeyCode::Enter {
            self.on_action(if n > 0 { "e" } else { "a" }, ctx);
            return Handled::Yes;
        }
        if self.nav.key(&k, n) { Handled::Yes } else { Handled::No }
    }

    fn on_task(&mut self, key: &str, result: anyhow::Result<Value>, ctx: &mut Ctx) {
        if key == "saved" && result.is_err() {
            self.reload(ctx);
        }
        let Some(v) = ctx.ok(result) else { return };
        match key {
            "bindings" | "saved" => {
                self.bindings = v.as_array().cloned().unwrap_or_default();
                self.loaded = true;
                self.nav.clamp(self.bindings.len());
                if key == "saved" {
                    ctx.get("all", "/mcp-servers");
                }
            }
            "all" => self.all = v.as_array().cloned().unwrap_or_default(),
            "attach" => {
                let Some(id) = v.as_str() else { return };
                self.adding = Some(id.to_string());
                let name = self.all.iter().find(|x| x["id"] == id).map(|x| s(&x["name"], "").to_string()).unwrap_or_default();
                ctx.prompt("addnote", format!("What {name} is for here, e.g. \"production logs\" (optional)"), "");
            }
            "addnote" => {
                let Some(id) = self.adding.take() else { return };
                if v.is_null() {
                    return;
                }
                let list = with_note(&self.current(), &id, Some(v.as_str().unwrap_or_default().trim()));
                self.save(list, ctx);
            }
            k if k.starts_with("note:") => {
                let Some(note) = v.as_str() else { return };
                let list = with_note(&self.current(), &k[5..], Some(note.trim()));
                self.save(list, ctx);
            }
            _ => {}
        }
    }

    fn draw(&mut self, f: &mut Frame, area: Rect, _ctx: &Ctx) {
        let t = Theme::get();
        let [hint, list] = Layout::vertical([Constraint::Length(2), Constraint::Min(3)]).areas(area);
        f.render_widget(
            Paragraph::new(Span::styled(
                " Agent sessions here get these MCP servers for each turn (tools mcp__<name>__…), with each one's description and your note. Add servers in Harness → MCP.",
                t.muted_style(),
            ))
            .wrap(Wrap { trim: true }),
            hint,
        );
        let title = format!("MCP servers ({}) — a attach · e note · x detach", self.bindings.len());
        if self.bindings.is_empty() {
            let msg = if self.loaded { "None attached — a attaches one (create them in Harness → MCP)." } else { "loading…" };
            f.render_widget(Paragraph::new(Span::styled(msg, t.muted_style())).block(block(title, true)), list);
            return;
        }
        let rows: Vec<ListItem> = self
            .bindings
            .iter()
            .map(|b| {
                let x = &b["server"];
                let first = Line::from(vec![
                    Span::styled(" ◆ ", t.accent_style()),
                    Span::raw(s(&x["name"], "").to_string()),
                    Span::styled(format!("  {}", how_run(x)), t.muted_style()),
                ]);
                let note = s(&b["note"], "");
                let desc = s(&x["description"], "");
                let second = match (desc.is_empty(), note.is_empty()) {
                    (true, true) => "   no note".to_string(),
                    (false, true) => format!("   {desc}"),
                    (true, false) => format!("   here: {note}"),
                    (false, false) => format!("   {desc} — here: {note}"),
                };
                ListItem::new(vec![first, Line::from(Span::styled(second, t.muted_style()))])
            })
            .collect();
        f.render_stateful_widget(List::new(rows).block(block(title, true)).highlight_style(t.selected()), list, &mut self.nav.state);
    }
}

// ---------- Harness → MCP · projects ----------

/// A server being added by hand: the answers so far and the variable whose value is asked.
#[derive(Default)]
struct Draft {
    name: String,
    transport: String,
    command: String,
    args: Vec<String>,
    url: String,
    description: String,
    env: serde_json::Map<String, Value>,
    var: Option<String>,
}

/// Harness → MCP · projects: the MCP servers the hub keeps for projects and groups (attached in
/// a project's or group's MCP tab). Values of their variables are never shown.
#[derive(Default)]
pub struct ProjectServers {
    nav: Nav,
    list: Vec<Value>,
    loaded: bool,
    draft: Option<Draft>,
}

impl ProjectServers {
    fn selected(&self) -> Option<&Value> {
        self.nav.selected().and_then(|i| self.list.get(i))
    }

    fn create(&mut self, ctx: &mut Ctx) {
        let Some(d) = self.draft.take() else { return };
        let body = if d.transport == "stdio" {
            json!({ "name": d.name, "transport": "stdio", "command": d.command, "args": d.args, "env": d.env, "description": d.description })
        } else {
            json!({ "name": d.name, "transport": d.transport, "url": d.url, "description": d.description })
        };
        ctx.send("created", Method::POST, "/mcp-servers", body);
    }
}

impl Screen for ProjectServers {
    fn title(&self) -> String {
        "MCP · projects".into()
    }

    fn on_show(&mut self, ctx: &mut Ctx) {
        ctx.get("list", "/mcp-servers");
    }

    fn actions(&self) -> Vec<Action> {
        let mut a = vec![Action::new("n", "Add an MCP server for projects by hand")];
        if self.selected().is_some() {
            a.push(Action::new("x", "Remove the selected server from the hub"));
        }
        a.push(Action::new("r", "Reload"));
        a
    }

    fn on_action(&mut self, key: &str, ctx: &mut Ctx) {
        match key {
            "n" => {
                self.draft = Some(Draft::default());
                ctx.prompt("d-name", "Name — its tools appear as mcp__<name>__… (letters, digits, - _)", "");
            }
            "x" => {
                if let Some(x) = self.selected() {
                    let n = x["projectIds"].as_array().map_or(0, Vec::len) + x["groupIds"].as_array().map_or(0, Vec::len);
                    let msg = if n > 0 {
                        format!("Remove {}? It is attached to {n} project(s) / group(s): they lose it.", s(&x["name"], ""))
                    } else {
                        format!("Remove {}?", s(&x["name"], ""))
                    };
                    ctx.confirm(format!("delete:{}", s(&x["id"], "")), "Remove the MCP server", msg, true);
                }
            }
            "r" => ctx.get("list", "/mcp-servers"),
            _ => {}
        }
    }

    fn on_key(&mut self, k: KeyEvent, _ctx: &mut Ctx) -> Handled {
        if self.nav.key(&k, self.list.len()) { Handled::Yes } else { Handled::No }
    }

    fn on_task(&mut self, key: &str, result: anyhow::Result<Value>, ctx: &mut Ctx) {
        // the steps of a new server: Esc at any of them drops the draft — nothing is created
        // (an empty variable name, typed and confirmed, is what finishes the variables)
        if let Some(step) = key.strip_prefix("d-") {
            let answer = result.ok().and_then(|v| v.as_str().map(|x| x.trim().to_string()));
            let Some(d) = self.draft.as_mut() else { return };
            let Some(answer) = answer else {
                self.draft = None;
                ctx.info("Cancelled: no MCP server was added");
                return;
            };
            match step {
                "name" => {
                    d.name = answer;
                    ctx.pick(
                        "d-transport",
                        "How it runs",
                        vec![
                            ("stdio".into(), "stdio — a command the agent starts".into()),
                            ("http".into(), "http — an address it connects to".into()),
                        ],
                    );
                }
                "transport" => {
                    d.transport = answer;
                    if d.transport == "stdio" {
                        ctx.prompt("d-command", "Command (e.g. npx)", "");
                    } else {
                        ctx.prompt("d-url", "URL (https://…)", "");
                    }
                }
                "command" => {
                    d.command = answer;
                    ctx.prompt("d-args", "Arguments, separated by spaces (e.g. -y @grafana/mcp-grafana)", "");
                }
                "args" => {
                    d.args = answer.split_whitespace().map(str::to_string).collect();
                    ctx.prompt("d-description", "What it is and what it reaches (agents read it)", "");
                }
                "url" => {
                    d.url = answer;
                    ctx.prompt("d-description", "What it is and what it reaches (agents read it)", "");
                }
                "description" => {
                    d.description = answer;
                    if d.transport == "stdio" {
                        ctx.prompt("d-var", "A variable it needs, e.g. GRAFANA_URL (empty — done, Esc — cancel)", "");
                    } else {
                        self.create(ctx);
                    }
                }
                "var" => {
                    if answer.is_empty() {
                        return self.create(ctx);
                    }
                    d.var = Some(answer.clone());
                    ctx.prompt_secret("d-value", format!("Value of {answer} (kept encrypted, never shown again)"));
                }
                "value" => {
                    if let Some(var) = d.var.take() {
                        d.env.insert(var, json!(answer));
                    }
                    ctx.prompt("d-var", "Another variable (empty — done, Esc — cancel)", "");
                }
                _ => {}
            }
            return;
        }
        if let Some(id) = key.strip_prefix("delete:") {
            if matches!(result, Ok(Value::Bool(true))) {
                ctx.send("deleted", Method::DELETE, format!("/mcp-servers/{}", enc(id)), Value::Null);
            }
            return;
        }
        let Some(v) = ctx.ok(result) else { return };
        match key {
            "list" => {
                self.list = v.as_array().cloned().unwrap_or_default();
                self.loaded = true;
                self.nav.clamp(self.list.len());
            }
            "created" | "deleted" => {
                if key == "created" {
                    ctx.info(format!("Added {} — attach it in a project's MCP tab", s(&v["name"], "")));
                }
                ctx.get("list", "/mcp-servers");
            }
            _ => {}
        }
    }

    fn draw(&mut self, f: &mut Frame, area: Rect, _ctx: &Ctx) {
        let t = Theme::get();
        let [hint, list] = Layout::vertical([Constraint::Length(2), Constraint::Min(3)]).areas(area);
        f.render_widget(
            Paragraph::new(Span::styled(
                " MCP servers the hub keeps for projects: attach them in a project's or group's MCP tab, and agent sessions there get them for each turn. Values stay encrypted in the hub.",
                t.muted_style(),
            ))
            .wrap(Wrap { trim: true }),
            hint,
        );
        let title = format!("For projects ({}) — n add · x remove", self.list.len());
        if self.list.is_empty() {
            let msg = if self.loaded { "None yet — n adds one (or ask an agent: hub_mcp_add)." } else { "loading…" };
            f.render_widget(Paragraph::new(Span::styled(msg, t.muted_style())).block(block(title, true)), list);
            return;
        }
        let rows: Vec<ListItem> = self
            .list
            .iter()
            .map(|x| {
                let n = x["projectIds"].as_array().map_or(0, Vec::len) + x["groupIds"].as_array().map_or(0, Vec::len);
                let first = Line::from(vec![
                    Span::styled(" ◆ ", t.accent_style()),
                    Span::raw(s(&x["name"], "").to_string()),
                    Span::styled(format!("  {}", how_run(x)), t.muted_style()),
                ]);
                let vars: Vec<&str> = x["env"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                let mut second = format!("   attached to {n}");
                if !vars.is_empty() {
                    second.push_str(&format!(" · variables: {}", vars.join(", ")));
                }
                if !s(&x["description"], "").is_empty() {
                    second.push_str(&format!(" · {}", s(&x["description"], "")));
                }
                ListItem::new(vec![first, Line::from(Span::styled(second, t.muted_style()))])
            })
            .collect();
        f.render_stateful_widget(List::new(rows).block(block(title, true)).highlight_style(t.selected()), list, &mut self.nav.state);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{AppEvent, test_ctx};

    /// The wizard up to the first variable, answered the way the app answers prompts.
    fn wizard(ctx: &mut Ctx) -> ProjectServers {
        let mut tab = ProjectServers::default();
        tab.on_action("n", ctx);
        for (step, answer) in
            [("d-name", "grafana"), ("d-transport", "stdio"), ("d-command", "npx"), ("d-args", "-y pkg"), ("d-description", "")]
        {
            tab.on_task(step, Ok(json!(answer)), ctx);
        }
        assert!(tab.draft.is_some());
        tab
    }

    /// Did the tab send a request (its answer comes back as a task)?
    async fn sent(rx: &mut tokio::sync::mpsc::UnboundedReceiver<AppEvent>) -> Option<String> {
        match tokio::time::timeout(std::time::Duration::from_millis(300), rx.recv()).await {
            Ok(Some(AppEvent::Task { key, .. })) => Some(key),
            _ => None,
        }
    }

    #[tokio::test]
    async fn esc_in_the_wizard_adds_nothing() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut ctx = test_ctx();
        ctx.tx = tx;
        // Esc where a variable's name is asked
        let mut tab = wizard(&mut ctx);
        tab.on_task("d-var", Ok(Value::Null), &mut ctx);
        assert!(tab.draft.is_none());
        assert_eq!(sent(&mut rx).await, None, "nothing was sent to the hub");
        // Esc where its secret value is asked: not a server without the variable
        let mut tab = wizard(&mut ctx);
        tab.on_task("d-var", Ok(json!("GRAFANA_TOKEN")), &mut ctx);
        tab.on_task("d-value", Ok(Value::Null), &mut ctx);
        assert!(tab.draft.is_none());
        assert_eq!(sent(&mut rx).await, None);
        // an empty name, confirmed, is what finishes the variables
        let mut tab = wizard(&mut ctx);
        tab.on_task("d-var", Ok(json!("GRAFANA_TOKEN")), &mut ctx);
        tab.on_task("d-value", Ok(json!("glsa_x")), &mut ctx);
        tab.on_task("d-var", Ok(json!("")), &mut ctx);
        assert!(tab.draft.is_none());
        assert_eq!(sent(&mut rx).await.as_deref(), Some("created"), "the server is sent to the hub");
    }

    #[test]
    fn notes_and_commands() {
        let cur = vec![("a".to_string(), "x".to_string()), ("b".to_string(), "".to_string())];
        assert_eq!(
            with_note(&cur, "a", Some("y")),
            vec![("a".to_string(), "y".to_string()), ("b".to_string(), "".to_string())],
            "kept in place"
        );
        assert_eq!(with_note(&cur, "c", Some("")).len(), 3);
        assert_eq!(with_note(&cur, "a", None), vec![("b".to_string(), "".to_string())]);
        assert_eq!(how_run(&json!({ "transport": "stdio", "command": "npx", "args": ["-y", "pkg"] })), "npx -y pkg");
        assert_eq!(how_run(&json!({ "transport": "http", "url": "https://x/mcp" })), "https://x/mcp");
    }
}
