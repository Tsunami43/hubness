//! The Git access tab of a project or group: which of the hub's git logins it uses for each
//! host — for fetch, pull and push from the Git tab and as the commits' author — and whether
//! its agents may push with it (the web app's Git access tab). Hosts come from the remotes
//! (of the members, for a group) and from the bindings. Without a login of its own a project
//! takes its group's, else the host's default (System → Git access, Settings → Git access here).
use crossterm::event::{KeyCode, KeyEvent};
use hubness_client::Method;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{List, ListItem, Paragraph, Wrap};
use serde_json::{Value, json};

use crate::core::{Action, Ctx, Handled, Screen};
use crate::screens::kit::{Nav, s};
use crate::screens::session::enc;
use crate::ui::{Theme, block};

/// The picker's choice "no login of its own here".
const INHERIT: &str = "-";

/// What a login is called in lists: its own name, else who it is on the host, else the username.
pub fn login_label(l: &Value) -> String {
    [&l["name"], &l["account"], &l["username"]].iter().find_map(|v| v.as_str().filter(|x| !x.is_empty())).unwrap_or("?").to_string()
}

/// The bindings with the one for `host` replaced (`None`: none of its own, it inherits); the
/// others stay, sorted by host — what `PUT …/git-logins` takes.
pub fn with_binding(bindings: &[Value], host: &str, login: Option<&str>, agents: bool) -> Vec<Value> {
    let mut out: Vec<Value> = bindings.iter().filter(|b| b["host"] != host).cloned().collect();
    if let Some(id) = login {
        out.push(json!({ "host": host, "loginId": id, "agents": agents }));
    }
    out.sort_by(|a, b| s(&a["host"], "").cmp(s(&b["host"], "")));
    out
}

/// Where the login a host uses comes from, in words.
fn source_text(source: &str) -> &'static str {
    match source {
        "project" => "own",
        "group" => "from the group",
        "default" => "host default",
        _ => "no login",
    }
}

pub struct GitLogins {
    /// `projects/<id>` or `groups/<id>`.
    base: String,
    group: bool,
    nav: Nav,
    /// `GitLoginsOf`: `bindings` and, per host, the `effective` choice.
    of: Value,
    logins: Vec<Value>,
    /// Hosts added here that have no binding yet (a login is being picked for them).
    extra: Vec<String>,
    loaded: bool,
}

impl GitLogins {
    pub fn project(id: &str) -> Self {
        Self::new(format!("projects/{}", enc(id)), false)
    }

    pub fn group(id: &str) -> Self {
        Self::new(format!("groups/{}", enc(id)), true)
    }

    fn new(base: String, group: bool) -> Self {
        Self { base, group, nav: Nav::default(), of: Value::Null, logins: vec![], extra: vec![], loaded: false }
    }

    fn reload(&self, ctx: &mut Ctx) {
        ctx.get("of", format!("/{}/git-logins", self.base));
        ctx.get("logins", "/git-logins");
    }

    fn bindings(&self) -> Vec<Value> {
        self.of["bindings"].as_array().cloned().unwrap_or_default()
    }

    fn effective(&self, host: &str) -> Option<&Value> {
        self.of["effective"].as_array()?.iter().find(|c| c["host"] == host)
    }

    /// The rows: every host the hub reports, then the ones added here.
    fn hosts(&self) -> Vec<String> {
        let mut hosts: Vec<String> =
            self.of["effective"].as_array().into_iter().flatten().filter_map(|c| c["host"].as_str().map(str::to_string)).collect();
        for h in &self.extra {
            if !hosts.contains(h) {
                hosts.push(h.clone());
            }
        }
        hosts
    }

    fn selected_host(&self) -> Option<String> {
        self.nav.selected().and_then(|i| self.hosts().get(i).cloned())
    }

    fn login(&self, id: &str) -> Option<&Value> {
        self.logins.iter().find(|l| l["id"] == id)
    }

    fn save(&mut self, bindings: Vec<Value>, ctx: &mut Ctx) {
        // the hub takes the whole list: one made before the stored bindings are known would
        // silently drop the logins picked for the other hosts
        if !self.loaded {
            ctx.error("The logins of this project are still being read — try again in a moment");
            self.reload(ctx);
            return;
        }
        let body: Vec<Value> = bindings.iter().map(|b| json!({ "loginId": b["loginId"], "agents": b["agents"] == true })).collect();
        // shown at once; the hub's answer (with what is used now) replaces it
        self.of["bindings"] = Value::Array(bindings);
        ctx.send("saved", Method::PUT, format!("/{}/git-logins", self.base), json!({ "bindings": body }));
    }

    /// Pick the login for a host: its logins, or nothing of its own.
    fn pick(&self, host: &str, ctx: &mut Ctx) {
        let mut items: Vec<(String, String)> = vec![(
            INHERIT.into(),
            if self.group {
                "No login of its own (the host's default)".into()
            } else {
                "No login of its own (the group's, else the host's default)".into()
            },
        )];
        items.extend(self.logins.iter().filter(|l| l["host"] == host).map(|l| {
            let mark = if l["isDefault"] == true { "  (default)" } else { "" };
            (s(&l["id"], "").to_string(), format!("{} · {}{mark}", login_label(l), s(&l["username"], "")))
        }));
        if items.len() == 1 {
            ctx.info(format!("No login for {host} yet — add one in Settings → Git access"));
            return;
        }
        ctx.pick(format!("pick:{host}"), format!("Which login git uses for {host} here"), items);
    }
}

impl Screen for GitLogins {
    fn title(&self) -> String {
        "Git access".into()
    }

    fn on_show(&mut self, ctx: &mut Ctx) {
        self.reload(ctx);
    }

    fn actions(&self) -> Vec<Action> {
        let mut a = vec![];
        if let Some(host) = self.selected_host() {
            a.push(Action::new("e", "Pick the login for the selected host (also Enter)"));
            if self.bindings().iter().any(|b| b["host"] == host.as_str()) {
                a.push(Action::new("s", "Let agents push with it, or stop them"));
                a.push(Action::new("x", "Use no login of its own for the host"));
            }
        }
        a.push(Action::new("a", "Add a host"));
        a.push(Action::new("r", "Reload"));
        a
    }

    fn on_action(&mut self, key: &str, ctx: &mut Ctx) {
        match key {
            "e" => {
                if let Some(host) = self.selected_host() {
                    self.pick(&host, ctx);
                }
            }
            "s" => {
                let Some(host) = self.selected_host() else { return };
                let bindings = self.bindings();
                if let Some(b) = bindings.iter().find(|b| b["host"] == host.as_str()) {
                    let next = with_binding(&bindings, &host, b["loginId"].as_str(), b["agents"] != true);
                    if b["agents"] != true {
                        ctx.info(format!("Agents here may push to {host} with this login — and so can read its token"));
                    }
                    self.save(next, ctx);
                }
            }
            "x" => {
                if let Some(host) = self.selected_host() {
                    let next = with_binding(&self.bindings(), &host, None, false);
                    self.save(next, ctx);
                }
            }
            "a" => {
                let hosts = self.hosts();
                let mut items: Vec<(String, String)> = vec![];
                for l in &self.logins {
                    let h = s(&l["host"], "").to_string();
                    if !hosts.contains(&h) && !items.iter().any(|(x, _)| *x == h) {
                        items.push((h.clone(), h));
                    }
                }
                if items.is_empty() {
                    ctx.info(if self.logins.is_empty() {
                        "No git logins yet — add one in Settings → Git access"
                    } else {
                        "Every host with a login is listed already"
                    });
                } else {
                    ctx.pick("addhost", "Add a host", items);
                }
            }
            "r" => self.reload(ctx),
            _ => {}
        }
    }

    fn on_key(&mut self, k: KeyEvent, ctx: &mut Ctx) -> Handled {
        let n = self.hosts().len();
        if k.code == KeyCode::Enter {
            self.on_action(if n > 0 { "e" } else { "a" }, ctx);
            return Handled::Yes;
        }
        if self.nav.key(&k, n) { Handled::Yes } else { Handled::No }
    }

    fn on_task(&mut self, key: &str, result: anyhow::Result<Value>, ctx: &mut Ctx) {
        if key == "saved" && result.is_err() {
            // what is shown was never saved: back to what the hub has
            self.reload(ctx);
        }
        let Some(v) = ctx.ok(result) else { return };
        match key {
            "of" | "saved" => {
                self.of = v;
                self.loaded = true;
                self.extra.retain(|h| !self.of["effective"].as_array().into_iter().flatten().any(|c| c["host"] == h.as_str()));
                self.nav.clamp(self.hosts().len());
                if key == "saved" {
                    ctx.info("saved");
                }
            }
            "logins" => self.logins = v.as_array().cloned().unwrap_or_default(),
            "addhost" => {
                let Some(host) = v.as_str().map(str::to_string) else { return };
                if !self.extra.contains(&host) {
                    self.extra.push(host.clone());
                }
                if let Some(i) = self.hosts().iter().position(|h| *h == host) {
                    self.nav.state.select(Some(i));
                }
                self.pick(&host, ctx);
            }
            k if k.starts_with("pick:") => {
                let host = k[5..].to_string();
                let Some(id) = v.as_str() else { return };
                let bindings = self.bindings();
                let agents = bindings.iter().find(|b| b["host"] == host.as_str()).is_some_and(|b| b["agents"] == true);
                let next = with_binding(&bindings, &host, (id != INHERIT).then_some(id), agents);
                self.save(next, ctx);
            }
            _ => {}
        }
    }

    fn draw(&mut self, f: &mut Frame, area: Rect, _ctx: &Ctx) {
        let t = Theme::get();
        let [hint, list] = Layout::vertical([Constraint::Length(2), Constraint::Min(3)]).areas(area);
        let text = if self.group {
            " Which login the group's projects use for each host (fetch, pull, push, the commits' author), unless a project picked its own."
        } else {
            " Which login git uses here for each host: fetch, pull and push, and the commits' author. Without its own: the group's, else the host's default."
        };
        f.render_widget(Paragraph::new(Span::styled(text, t.muted_style())).wrap(Wrap { trim: true }), hint);
        let hosts = self.hosts();
        let title = "Git access — Enter pick a login · s agents · x none of its own · a add a host";
        if hosts.is_empty() {
            let msg = if self.loaded {
                "No remotes and no logins yet — a adds a host (logins: Settings → Git access)."
            } else {
                "loading…"
            };
            f.render_widget(Paragraph::new(Span::styled(msg, t.muted_style())).block(block(title, true)), list);
            return;
        }
        let bindings = self.bindings();
        let rows: Vec<ListItem> = hosts
            .iter()
            .map(|host| {
                let own = bindings.iter().find(|b| b["host"] == host.as_str());
                // a choice saved but not answered yet counts as the project's own
                let (login_id, source) = match (own, self.effective(host)) {
                    (Some(b), _) => (b["loginId"].as_str().map(str::to_string), "project"),
                    (None, Some(c)) if c["source"] != "project" => (c["loginId"].as_str().map(str::to_string), s(&c["source"], "none")),
                    _ => (None, "none"),
                };
                let source = if source == "project" && self.group { "own" } else { source_text(source) };
                let login = login_id.as_deref().and_then(|id| self.login(id));
                let mut first = vec![Span::styled(" ⚿ ", t.accent_style()), Span::styled(host.clone(), t.bold())];
                first.push(Span::raw(format!("  {}", login.map(login_label).unwrap_or_else(|| "—".into()))));
                if let Some(l) = login {
                    first.push(Span::styled(format!(" · {}", s(&l["username"], "")), t.muted_style()));
                }
                first.push(Span::styled(format!("  {source}"), t.muted_style()));
                let mut lines = vec![Line::from(first)];
                let mut second = vec![];
                if own.is_some_and(|b| b["agents"] == true) {
                    second.push(Span::styled("   agents may push with it", Style::default().fg(t.warn)));
                }
                if let Some(l) = login.filter(|l| !s(&l["authorEmail"], "").is_empty() || !s(&l["authorName"], "").is_empty()) {
                    second.push(Span::styled(
                        format!("   commits as {} <{}>", s(&l["authorName"], "?"), s(&l["authorEmail"], "")),
                        t.muted_style(),
                    ));
                }
                if !second.is_empty() {
                    lines.push(Line::from(second));
                }
                ListItem::new(lines)
            })
            .collect();
        f.render_stateful_widget(List::new(rows).block(block(title, true)).highlight_style(t.selected()), list, &mut self.nav.state);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_and_bindings() {
        assert_eq!(login_label(&json!({ "name": "Work", "account": "octo", "username": "u" })), "Work");
        assert_eq!(login_label(&json!({ "name": "", "account": "octo", "username": "u" })), "octo");
        assert_eq!(login_label(&json!({ "name": "", "account": "", "username": "u" })), "u");
        let list = vec![json!({ "host": "gitlab.com", "loginId": "c", "agents": true })];
        assert_eq!(
            with_binding(&list, "github.com", Some("a"), false),
            vec![json!({ "host": "github.com", "loginId": "a", "agents": false }), list[0].clone()],
            "sorted by host"
        );
        assert_eq!(
            with_binding(&list, "gitlab.com", Some("x"), true),
            vec![json!({ "host": "gitlab.com", "loginId": "x", "agents": true })]
        );
        assert_eq!(with_binding(&list, "gitlab.com", None, false), Vec::<Value>::new());
    }

    #[tokio::test]
    async fn nothing_is_saved_before_the_bindings_are_read() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut ctx = crate::core::test_ctx();
        ctx.tx = tx;
        let mut g = GitLogins::project("p1");
        // the logins are back, the project's own bindings are not: `a` → a host → a login
        g.on_task("logins", Ok(json!([{ "id": "c", "host": "gitlab.com", "username": "me" }])), &mut ctx);
        g.on_task("addhost", Ok(json!("gitlab.com")), &mut ctx);
        g.on_task("pick:gitlab.com", Ok(json!("c")), &mut ctx);
        assert!(g.bindings().is_empty(), "nothing is shown as saved");
        assert!(matches!(&ctx.status, Some((_, true))), "said why");
        // only the reload was sent (two reads), no PUT that would drop the other hosts' logins
        let mut keys = vec![];
        while let Ok(Some(crate::core::AppEvent::Task { key, .. })) =
            tokio::time::timeout(std::time::Duration::from_millis(300), rx.recv()).await
        {
            keys.push(key);
        }
        keys.sort();
        assert_eq!(keys, ["logins", "of"]);
    }

    #[test]
    fn a_pick_saves_and_keeps_the_agents_choice() {
        let mut ctx = crate::core::test_ctx();
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let _guard = rt.enter();
        let mut g = GitLogins::project("p1");
        g.on_task(
            "of",
            Ok(json!({
                "bindings": [{ "host": "github.com", "loginId": "a", "agents": true }],
                "effective": [{ "host": "github.com", "loginId": "a", "agents": true, "source": "project", "groupId": null }]
            })),
            &mut ctx,
        );
        g.on_task("pick:github.com", Ok(json!("b")), &mut ctx);
        assert_eq!(g.bindings(), vec![json!({ "host": "github.com", "loginId": "b", "agents": true })]);
        g.on_task("pick:github.com", Ok(json!(INHERIT)), &mut ctx);
        assert!(g.bindings().is_empty(), "no login of its own");
        // a host added here is a row until the hub lists it
        g.on_task("logins", Ok(json!([{ "id": "c", "host": "gitlab.com", "username": "me" }])), &mut ctx);
        g.on_task("addhost", Ok(json!("gitlab.com")), &mut ctx);
        assert_eq!(g.hosts(), vec!["github.com".to_string(), "gitlab.com".to_string()]);
        assert_eq!(g.selected_host().as_deref(), Some("gitlab.com"));
    }
}
