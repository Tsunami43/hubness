//! The app shell: sidebar (sections and sessions), the active screen, the footer, the
//! leader (which-key) panel and modals. Mirrors the web app's layout and leader keys.

mod draw;
mod help;

use std::collections::{HashMap, VecDeque};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Position, Rect};
use serde_json::Value;
use tokio::sync::mpsc;

use crate::core::{Action, AppEvent, Backoff, Ctx, Handled, Hit, Modal, Reply, Request, Route, Screen, ScreenId, Shared, next_screen_id};
use crate::keymap::{self, Cmd, Lookup};
use crate::login::{LoginEvent, LoginForm};
use crate::screens;
use crate::ui::input::{InputEvent, TextInput};

/// A popup over the screen that is not a modal.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Overlay {
    None,
    /// `Space` / Ctrl+g and its groups.
    Leader(Menu),
}

/// Menus of the leader (which-key groups).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Menu {
    Root,
    /// `Space a`: the actions of the current screen.
    Actions,
    /// `Space w`: moving between panes.
    Windows,
    /// `Space t`: tabs.
    Tabs,
}

/// A which-key entry.
struct Entry {
    key: String,
    label: String,
    /// Opens another menu (shown with `+`).
    group: bool,
}

impl Entry {
    fn cmd(key: &str, label: &str) -> Self {
        Self { key: key.into(), label: label.into(), group: false }
    }
    fn group(key: &str, label: &str) -> Self {
        Self { key: key.into(), label: label.into(), group: true }
    }
}

struct Slot {
    id: ScreenId,
    screen: Box<dyn Screen>,
}

pub struct App {
    ctx: Ctx,
    route: Route,
    history: Vec<Route>,
    screens: HashMap<Route, Slot>,
    /// Least recently used last; screens beyond the cache size are dropped.
    lru: Vec<Route>,
    overlay: Overlay,
    /// The `?` help over the screen (takes the keys while open).
    help: Option<help::Help>,
    /// The keys typed so far of a longer sequence (`g`, `C-w`), as `keymap` tokens.
    pending: Vec<String>,
    /// A count typed before a motion (`5j`).
    count: Option<usize>,
    modal: Option<(ScreenId, Modal, TextInput)>,
    /// Modals asked for while another one was open (an answer to a background request
    /// arrived mid-typing): shown one by one as the open one closes, never over it.
    queued: VecDeque<(ScreenId, Modal, TextInput)>,
    sidebar: bool,
    /// The sign-in screen of a hub with accounts (takes over the whole terminal).
    login: Option<LoginForm>,
    /// Who is signed in (`None` on a hub without accounts).
    user: Option<String>,
    pub quit: bool,
    /// Set with `quit` to open another hub instead of exiting.
    pub next: Option<Next>,
    /// This binary may be switched to a remote hub's version (no hub service here).
    follow: bool,
    /// The hub's version, once asked (after the sign-in: `/system/version` needs it).
    hub_version: Option<String>,
    /// Said once the hub is open (the last switch to its version failed: why).
    notice: Option<String>,
    /// The pause before the global stream is opened again.
    reconnect: Backoff,
}

/// Where to go after this hub (`Space H`, Settings → Connection).
pub enum Next {
    /// A saved hub by its URL.
    Hub(String),
    /// The connect screen, to add a hub.
    Add,
    /// Install this hubness version (the hub's) and open the TUI on this hub again.
    Follow(String),
}

/// What to say when the hub runs another hubness version than this TUI: screens whose API
/// changed between the two may fail, so the TUI follows the hub (never the other way round).
#[derive(Debug, PartialEq, Eq)]
enum VersionAdvice {
    /// Same version, or one that isn't a release (a dev build): nothing.
    None,
    /// A remote hub and nothing here to break: offer to switch this binary to its version.
    Follow,
    /// This machine's own hub, older than this TUI: the service still runs the binary from
    /// before the last update.
    Restart,
    /// This binary isn't switched from the TUI (it also runs this machine's hub, the hub is
    /// this machine's, or it is a cargo build): only say how.
    Manual,
    /// A remote hub on a release from before signing: `hubness update` can't install it, so
    /// it is never offered — only how to do it with the installer.
    Unsigned,
}

fn version_advice(hub: &str, tui: &str, follow: bool, local: bool) -> VersionAdvice {
    use hubness_core::version::{Version, compare};
    use std::cmp::Ordering;
    if Version::parse(hub).is_none() || Version::parse(tui).is_none() {
        return VersionAdvice::None;
    }
    match compare(hub, tui) {
        Ordering::Equal => VersionAdvice::None,
        // a hub on this machine may run this very binary: never switched from under it
        Ordering::Less if local => VersionAdvice::Restart,
        _ if follow && !local && !hubness_core::version::is_signed_release(hub) => VersionAdvice::Unsigned,
        _ if follow && !local => VersionAdvice::Follow,
        _ => VersionAdvice::Manual,
    }
}

/// The host of a hub URL (`[::1]` without the brackets) and its port, if it names one.
fn host_port(url: &str) -> (&str, Option<u16>) {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let host = rest.split('/').next().unwrap_or_default();
    match host.strip_prefix('[') {
        Some(v6) => {
            let (h, tail) = v6.split_once(']').unwrap_or((v6, ""));
            (h, tail.strip_prefix(':').and_then(|p| p.parse().ok()))
        }
        None => match host.rsplit_once(':') {
            Some((h, p)) => (h, p.parse().ok()),
            None => (host, None),
        },
    }
}

/// A hub on this machine by its name: `http://127.0.0.1:8787`, `http://localhost:9000`,
/// `http://[::1]:8787`.
fn is_local(url: &str) -> bool {
    matches!(host_port(url).0, "127.0.0.1" | "localhost" | "::1")
}

/// Is `ip` an address of this machine? A socket binds only to an address one of its own
/// interfaces has (a LAN address, the Tailscale one).
fn is_own_address(ip: std::net::IpAddr) -> bool {
    ip.is_loopback() || std::net::UdpSocket::bind((ip, 0)).is_ok()
}

/// Is the hub at `url` on this machine — also when it is opened by the machine's LAN address
/// or its Tailscale name (`https://box.tailnet.ts.net`)? Such a hub may run this very binary
/// (`hubness serve` in a terminal, a unit of its own): it is never switched from under it. A
/// name that can't be resolved in a moment counts as another machine.
async fn on_this_machine(url: &str) -> bool {
    if is_local(url) {
        return true;
    }
    let (host, port) = host_port(url);
    if host.is_empty() {
        return false;
    }
    let lookup = tokio::net::lookup_host((host.to_string(), port.unwrap_or(443)));
    match tokio::time::timeout(std::time::Duration::from_secs(3), lookup).await {
        Ok(Ok(addrs)) => addrs.into_iter().any(|a| is_own_address(a.ip())),
        _ => false,
    }
}

const CACHE: usize = 12;
const APP: ScreenId = 0;

/// The app's own jobs (screen `APP`): the sign-in and the hub-wide data of `Shared`.
enum AppTask {
    Login(anyhow::Result<hubness_core::LoginResponse>),
    LoggedOut,
    Agents(anyhow::Result<hubness_core::AgentsResponse>),
    Settings(anyhow::Result<Value>),
    Sessions(anyhow::Result<Vec<Value>>),
    Projects(anyhow::Result<Vec<Value>>),
    Groups(anyhow::Result<Vec<Value>>),
    /// `/system/version` and whether the hub is on this machine (`on_this_machine`).
    HubVersion(anyhow::Result<Value>, bool),
    /// The pause after the global stream ended is over: open it again.
    Reconnect,
}

impl App {
    pub fn new(
        client: hubness_client::Client,
        tx: mpsc::UnboundedSender<AppEvent>,
        login: Option<LoginForm>,
        user: Option<String>,
        follow: bool,
        notice: Option<String>,
    ) -> Self {
        let base_url = client.base().to_string();
        let ctx = Ctx {
            client,
            tx,
            screen: APP,
            requests: vec![],
            streams: HashMap::new(),
            status: None,
            prefix: String::new(),
            hits: Default::default(),
            draw_prefix: Default::default(),
            shared: Shared { base_url, ..Default::default() },
        };
        let mut app = Self {
            ctx,
            route: Route::Home,
            history: vec![],
            screens: HashMap::new(),
            lru: vec![],
            overlay: Overlay::None,
            help: None,
            pending: vec![],
            count: None,
            modal: None,
            queued: VecDeque::new(),
            sidebar: true,
            login,
            user,
            quit: false,
            next: None,
            follow,
            hub_version: None,
            notice,
            reconnect: Backoff::default(),
        };
        if app.login.is_none() {
            app.start();
        }
        app
    }

    /// Load the shared data, open the global stream and show the screen (again after a sign-in).
    fn start(&mut self) {
        self.refresh_shared();
        self.ask_version();
        self.ctx.screen = APP;
        self.ctx.stream("global", "/stream");
        if let Some(text) = self.notice.take() {
            self.open_modal(Modal::Message { title: "The hub's version was not installed".into(), text });
        }
        if self.screens.contains_key(&self.route) {
            self.with_screen(|s, ctx| s.on_show(ctx));
        } else {
            self.show(self.route.clone());
        }
    }

    /// Leave this hub: stop its live streams (the next hub gets a new app).
    pub fn shutdown(&mut self) {
        for (_, h) in self.ctx.streams.drain() {
            h.abort();
        }
    }

    /// Quit this hub and open another one (`None` — the connect screen).
    fn switch_hub(&mut self, url: Option<String>) {
        match url {
            Some(u) if crate::hubs::key(&u) == self.ctx.client.base() => self.ctx.info("Already on this hub"),
            Some(u) => {
                self.next = Some(Next::Hub(u));
                self.quit = true;
            }
            None => {
                self.next = Some(Next::Add);
                self.quit = true;
            }
        }
    }

    /// `Space H`: the saved hubs and "Add a hub…".
    fn open_hubs(&mut self) {
        let current = self.ctx.client.base().to_string();
        let mut items: Vec<(String, String)> = crate::hubs::Store::load()
            .hubs
            .into_iter()
            .map(|h| {
                let mut label = h.url.clone();
                if let Some(u) = &h.username {
                    label.push_str(&format!("  ({u})"));
                }
                if h.url == current {
                    label.push_str("  · current");
                }
                (format!("hub:{}", h.url), label)
            })
            .collect();
        items.push(("add".into(), "Add a hub…".into()));
        self.modal = Some((
            APP,
            Modal::Pick { title: "Switch hub".into(), items, filter: String::new(), selected: 0, key: Reply::from("hubs") },
            TextInput::default(),
        ));
    }

    /// The session is gone (401) or the user signed out: back to the sign-in screen.
    fn sign_out(&mut self, message: Option<String>) {
        let url = self.ctx.client.base().to_string();
        crate::hubs::remember(&url, None, None);
        self.ctx.client.set_token(None);
        self.ctx.screen = APP;
        self.ctx.close_stream("global");
        self.modal = None;
        self.queued.clear();
        self.overlay = Overlay::None;
        self.help = None;
        let user = self.user.take().or_else(|| crate::hubs::stored(&url).1);
        self.login = Some(LoginForm::new(user.as_deref(), message));
    }

    fn on_login_key(&mut self, k: KeyEvent) {
        let Some(form) = &mut self.login else { return };
        match form.on_key(k) {
            LoginEvent::Quit => self.quit = true,
            LoginEvent::OtherHub => self.switch_hub(None),
            LoginEvent::Submit { username, password } => {
                self.ctx.screen = APP;
                self.ctx.call(move |c| async move { c.login(&username, &password).await }, AppTask::Login);
            }
            LoginEvent::None => {}
        }
    }

    fn on_login_result(&mut self, result: anyhow::Result<hubness_core::LoginResponse>) {
        let Some(form) = &mut self.login else { return };
        match result {
            Ok(v) => {
                let user = Some(v.user.username).filter(|u| !u.is_empty()).unwrap_or_else(|| form.username());
                crate::hubs::remember(self.ctx.client.base(), Some(&v.token), Some(&user));
                self.user = Some(user);
                self.login = None;
                self.ctx.status = None;
                self.start();
            }
            Err(e) => {
                let msg = e.to_string();
                // "401: Wrong username or password" → the message
                let msg = msg.split_once(": ").filter(|(code, _)| code.parse::<u16>().is_ok()).map_or(msg.clone(), |(_, m)| m.to_string());
                form.failed(msg);
            }
        }
    }

    /// Ask the hub's version (at the start, and again whenever the global stream comes back:
    /// the hub may have restarted as another version). Read as plain JSON: its shape may
    /// differ between versions, `version` doesn't.
    fn ask_version(&mut self) {
        self.ctx.screen = APP;
        let (client, url) = (self.ctx.client.clone(), self.ctx.client.base().to_string());
        self.ctx.spawn(async move {
            let version = client.get::<Value>("/system/version").await;
            let local = version.is_ok() && on_this_machine(&url).await;
            AppTask::HubVersion(version, local)
        });
    }

    /// The global stream ended (the hub restarted or the network dropped): open it again
    /// after a pause that grows while the hub stays away.
    fn reconnect_later(&mut self) {
        let delay = self.reconnect.next_delay();
        self.ctx.screen = APP;
        self.ctx.spawn(async move {
            tokio::time::sleep(delay).await;
            AppTask::Reconnect
        });
    }

    /// Hub-wide data shared by the screens.
    fn refresh_shared(&mut self) {
        self.ctx.screen = APP;
        self.ctx.call(|c| async move { c.agents().await }, AppTask::Agents);
        self.ctx.fetch("/settings", AppTask::Settings);
        self.ctx.fetch("/sessions?all=1", AppTask::Sessions);
        self.ctx.fetch("/projects", AppTask::Projects);
        self.ctx.fetch("/groups", AppTask::Groups);
    }

    /// The app's own jobs; a failed load keeps what the app had.
    fn on_app_task(&mut self, task: AppTask) {
        let shared = &mut self.ctx.shared;
        match task {
            AppTask::Login(result) => self.on_login_result(result),
            AppTask::LoggedOut => self.sign_out(Some("Signed out".into())),
            AppTask::Reconnect => {
                self.ctx.screen = APP;
                self.ctx.stream("global", "/stream");
                self.refresh_shared();
                self.ask_version();
            }
            AppTask::Agents(Ok(v)) => {
                shared.agents = Some(v);
                // the hub answers again
                self.reconnect.reset();
            }
            AppTask::Settings(Ok(v)) => shared.settings = v,
            AppTask::Sessions(Ok(v)) => shared.sessions = v,
            AppTask::Projects(Ok(v)) => shared.projects = v,
            AppTask::Groups(Ok(v)) => shared.groups = v,
            AppTask::HubVersion(Ok(v), local) => {
                if let Some(version) = v["version"].as_str() {
                    self.on_hub_version(version.to_string(), local);
                }
            }
            // an older hub without the endpoint: nothing to compare
            AppTask::HubVersion(Err(_), _) => {}
            // the agent list is what the composer and the Harness screen are made of: a hub
            // whose answer can't be read (another version) must say so, not look empty
            AppTask::Agents(Err(e)) => {
                if shared.agents.is_none() {
                    self.ctx.error(format!("the hub's agents can't be read: {e}"));
                }
            }
            AppTask::Settings(Err(_)) | AppTask::Sessions(Err(_)) | AppTask::Projects(Err(_)) | AppTask::Groups(Err(_)) => {}
        }
    }

    /// The hub runs `version`: offer to match it once per hub version (see `VersionAdvice`).
    /// `local`: the hub is on this machine (`on_this_machine`).
    fn on_hub_version(&mut self, version: String, local: bool) {
        // asked again after every reconnect: only a hub that changed its version is news
        if self.hub_version.as_deref() == Some(version.as_str()) {
            return;
        }
        let url = self.ctx.client.base().to_string();
        let tui = env!("CARGO_PKG_VERSION");
        self.hub_version = Some(version.clone());
        let kept = crate::hubs::Store::load().get(&url).and_then(|h| h.keep_version.clone());
        if kept.as_deref() == Some(version.as_str()) {
            return;
        }
        let gap = format!("This hub runs hubness {version}, this TUI is {tui}: screens whose API changed between them may fail.");
        let how = crate::match_command(&version);
        let text = match version_advice(&version, tui, self.follow, local || is_local(&url)) {
            VersionAdvice::None => return,
            VersionAdvice::Follow => {
                let message = format!(
                    "{gap}\n\nInstall hubness {version} here and reopen the TUI on this hub?\n\ny: install it · n: keep {tui} for this hub version · Esc: decide later"
                );
                // `danger`: only `y` confirms — the question comes up by itself, a moment after the
                // start, and Enter typed for something else must not replace the binary
                let modal = Modal::Confirm { title: "Match the hub's version".into(), message, key: Reply::from("follow"), danger: true };
                self.open_modal(modal);
                return;
            }
            VersionAdvice::Restart => {
                format!("{gap}\n\nThe hub service still runs the binary from before the last update: hubness server restart")
            }
            VersionAdvice::Manual => format!(
                "{gap}\n\nThis binary isn't switched from the TUI: it also runs this machine's hub, or it is a cargo build. To match the hub:\n  \
                 {how}   (a hub service on this machine restarts on it too)"
            ),
            VersionAdvice::Unsigned => format!(
                "{gap}\n\nhubness {version} was released before releases were signed, so it isn't installed from the TUI. To match the hub:\n  {how}"
            ),
        };
        crate::hubs::keep_version(&url, &version);
        self.open_modal(Modal::Message { title: "Another hub version".into(), text });
    }

    /// The app's own modal, after the one already open (if any).
    fn open_modal(&mut self, modal: Modal) {
        if self.modal.is_some() {
            self.queued.push_back((APP, modal, TextInput::default()));
        } else {
            self.modal = Some((APP, modal, TextInput::default()));
        }
    }

    /// The answer to "Match the hub's version": `y` installs it, `n` keeps this TUI for this
    /// hub version (remembered), Esc (`None`) only closes — asked again at the next start.
    fn on_follow(&mut self, answer: Option<bool>) {
        let Some(version) = self.hub_version.clone() else { return };
        match answer {
            Some(true) => {
                self.next = Some(Next::Follow(version));
                self.quit = true;
            }
            Some(false) => {
                crate::hubs::keep_version(self.ctx.client.base(), &version);
                self.ctx.info(format!("Keeping this TUI's version on this hub (hubness {version})"));
            }
            None => self.ctx.info("Not decided: asked again at the next start"),
        }
    }

    /// The global stream keeps the session list live.
    fn on_global(&mut self, msg: &Value) {
        let sessions = &mut self.ctx.shared.sessions;
        match msg["type"].as_str() {
            Some("session") => {
                let s = msg["session"].clone();
                let id = s["id"].clone();
                sessions.retain(|x| x["id"] != id);
                if s["archivedAt"].is_null() {
                    sessions.insert(0, s);
                    sessions.sort_by(|a, b| b["updatedAt"].as_str().cmp(&a["updatedAt"].as_str()));
                }
            }
            Some("session-deleted") => sessions.retain(|x| x["id"] != msg["id"]),
            _ => {}
        }
    }

    fn show(&mut self, route: Route) {
        if !self.screens.contains_key(&route) {
            let id = next_screen_id();
            let screen = screens::make(&route);
            self.screens.insert(route.clone(), Slot { id, screen });
        }
        self.lru.retain(|r| r != &route);
        self.lru.insert(0, route.clone());
        while self.lru.len() > CACHE {
            if let Some(old) = self.lru.pop()
                && let Some(slot) = self.screens.remove(&old)
            {
                self.drop_streams(slot.id);
            }
        }
        self.route = route;
        self.with_screen(|s, ctx| s.on_show(ctx));
    }

    fn drop_streams(&mut self, id: ScreenId) {
        let keys: Vec<_> = self.ctx.streams.keys().filter(|(s, _)| *s == id).cloned().collect();
        for k in keys {
            if let Some(h) = self.ctx.streams.remove(&k) {
                h.abort();
            }
        }
    }

    fn go(&mut self, route: Route) {
        if route != self.route {
            self.history.push(self.route.clone());
            if self.history.len() > 50 {
                self.history.remove(0);
            }
            self.show(route);
        }
    }

    /// Run `f` on the active screen with the context pointed at it, then apply its requests.
    fn with_screen<R>(&mut self, f: impl FnOnce(&mut dyn Screen, &mut Ctx) -> R) -> Option<R> {
        let route = self.route.clone();
        let slot = self.screens.get_mut(&route)?;
        self.ctx.screen = slot.id;
        let r = f(slot.screen.as_mut(), &mut self.ctx);
        self.apply_requests();
        Some(r)
    }

    fn with_screen_id<R>(&mut self, id: ScreenId, f: impl FnOnce(&mut dyn Screen, &mut Ctx) -> R) -> Option<R> {
        let slot = self.screens.values_mut().find(|s| s.id == id)?;
        self.ctx.screen = id;
        let r = f(slot.screen.as_mut(), &mut self.ctx);
        self.apply_requests();
        Some(r)
    }

    /// Is the screen the one on display (the app itself always is)?
    fn visible(&self, id: ScreenId) -> bool {
        id == APP || self.screens.get(&self.route).is_some_and(|s| s.id == id)
    }

    /// A modal from a screen the user has left: a message becomes a status line, a question
    /// about something they are no longer looking at is dropped.
    fn modal_of_hidden(&mut self, m: Modal) {
        if let Modal::Message { title, text } = m {
            let first = text.lines().next().unwrap_or_default();
            self.ctx.info(if first.is_empty() { title } else { format!("{title}: {first}") });
        }
    }

    /// Show the next queued modal once nothing is open.
    fn next_modal(&mut self) {
        while self.modal.is_none() {
            let Some((owner, m, input)) = self.queued.pop_front() else { return };
            if self.visible(owner) {
                self.modal = Some((owner, m, input));
            } else {
                self.modal_of_hidden(m);
            }
        }
    }

    fn apply_requests(&mut self) {
        let requests = std::mem::take(&mut self.ctx.requests);
        let from = self.ctx.screen;
        for r in requests {
            // an answer to a background request may arrive after the user moved on: a screen
            // that is not on display neither navigates nor puts a popup over another screen
            let shown = self.visible(from);
            match r {
                Request::Go(_) | Request::Back if !shown => {}
                Request::Go(route) => self.go(route),
                Request::Back => {
                    if let Some(prev) = self.history.pop() {
                        self.show(prev);
                    }
                }
                Request::Modal(m) if !shown => self.modal_of_hidden(m),
                Request::Modal(m) => {
                    let input = match &m {
                        Modal::Input { value, secret, multiline, .. } => {
                            let mut i = TextInput::new(value);
                            i.secret = *secret;
                            i.multiline = *multiline;
                            i
                        }
                        _ => TextInput::default(),
                    };
                    // never over an open modal (what is typed there would be lost): it waits
                    if self.modal.is_some() {
                        self.queued.push_back((from, m, input));
                    } else {
                        self.modal = Some((from, m, input));
                    }
                }
                Request::OpenUrl(url) => open_url(&url, &mut self.ctx),
                Request::SwitchHub(url) => self.switch_hub(url),
                Request::LogOut => self.log_out(),
            }
        }
    }

    pub fn handle(&mut self, ev: AppEvent) {
        if self.login.is_some() {
            match ev {
                AppEvent::Input(Event::Key(k)) if k.kind != KeyEventKind::Release => self.on_login_key(k),
                AppEvent::Input(Event::Paste(text)) => {
                    if let Some(form) = &mut self.login {
                        form.paste(&text);
                    }
                }
                AppEvent::Msg { screen: APP, msg } => {
                    if let Ok(AppTask::Login(result)) = msg.take() {
                        self.on_login_result(result);
                    }
                }
                // answers to requests made before the session ended
                _ => {}
            }
            self.ctx.client.take_unauthorized();
            return;
        }
        self.handle_app(ev);
        if self.login.is_none() && self.ctx.client.take_unauthorized() {
            // no user: accounts were turned on while the TUI ran (the first one was just added)
            let msg =
                if self.user.is_some() { "Your session has ended: sign in again" } else { "The hub asks for an account now: sign in" };
            self.sign_out(Some(msg.into()));
        }
    }

    fn handle_app(&mut self, ev: AppEvent) {
        match ev {
            AppEvent::Input(Event::Key(k)) if k.kind != KeyEventKind::Release => self.on_key(k),
            AppEvent::Input(Event::Paste(text)) => self.on_paste(&text),
            AppEvent::Input(Event::Mouse(m)) => self.on_mouse(m),
            AppEvent::Input(_) => {}
            AppEvent::Task { screen: APP, .. } => {}
            AppEvent::Task { screen, key, result } => {
                self.with_screen_id(screen, |s, ctx| s.on_task(&key, result, ctx));
            }
            AppEvent::Msg { screen: APP, msg } => {
                if let Ok(task) = msg.take() {
                    self.on_app_task(task);
                }
            }
            AppEvent::Msg { screen, msg } => {
                self.with_screen_id(screen, |s, ctx| s.on_msg(msg, ctx));
            }
            AppEvent::Stream { screen: APP, msg, .. } => {
                self.reconnect.reset();
                self.on_global(&msg);
            }
            AppEvent::Stream { screen, key, msg } => {
                self.with_screen_id(screen, |s, ctx| s.on_stream(&key, msg, ctx));
            }
            // the hub restarted or the network dropped: reconnect and reload, after a pause
            AppEvent::StreamEnded { screen: APP, .. } => self.reconnect_later(),
            AppEvent::StreamEnded { screen, key, error, status } => {
                let ended = serde_json::json!({ "type": "__ended", "error": error, "status": status });
                self.with_screen_id(screen, |s, ctx| s.on_stream(&key, ended, ctx));
            }
            AppEvent::Global(msg) => self.on_global(&msg),
        }
    }

    /// Pasted text goes where the keys go: into the open prompt or the picker's filter, into
    /// the help's filter while it is typed — never to the screen under a popup.
    fn on_paste(&mut self, text: &str) {
        let one_line = || text.lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" ");
        match &mut self.modal {
            Some((_, Modal::Input { .. }, input)) => input.paste(text),
            Some((_, Modal::Pick { filter, selected, .. }, _)) => {
                filter.push_str(&one_line());
                *selected = 0;
            }
            Some(_) => {}
            None => {
                if let Some(h) = &mut self.help {
                    h.on_paste(&one_line());
                } else if matches!(self.overlay, Overlay::None) {
                    self.with_screen(|s, ctx| s.on_paste(text, ctx));
                }
            }
        }
    }

    /// Keys: popups first, then the overlays (leader / which-key), then Vim NORMAL-mode
    /// motions and globals, then the screen. See crates/tui/DESIGN.md.
    fn on_key(&mut self, k: KeyEvent) {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        if self.modal.is_some() {
            return self.on_modal_key(k);
        }
        if let Some(h) = &mut self.help {
            match h.on_key(k) {
                help::Outcome::Stay => {}
                help::Outcome::Close => self.help = None,
                help::Outcome::Run(key) => {
                    self.help = None;
                    self.run_action(&key);
                    self.apply_requests();
                }
            }
            return;
        }
        if let Overlay::Leader(menu) = self.overlay {
            self.overlay = Overlay::None;
            // Backspace goes up a level, Esc closes
            if k.code == KeyCode::Backspace && menu != Menu::Root {
                self.overlay = Overlay::Leader(Menu::Root);
                return;
            }
            return self.on_leader_key(menu, k);
        }
        if ctrl && k.code == KeyCode::Char('q') {
            self.quit = true;
            return;
        }
        // Ctrl+g opens the leader everywhere (also while typing)
        if ctrl && matches!(k.code, KeyCode::Char('g') | KeyCode::Char(' ')) {
            self.reset_pending();
            self.overlay = Overlay::Leader(Menu::Root);
            return;
        }
        let typing = self.typing();
        if typing {
            // INSERT: everything goes to the screen (Esc leaves the input there)
            self.with_screen(|s, ctx| s.on_key(k, ctx));
            return;
        }
        self.on_normal_key(k);
        self.apply_requests();
    }

    fn typing(&self) -> bool {
        self.screens.get(&self.route).is_some_and(|s| s.screen.captures_text())
    }

    fn reset_pending(&mut self) {
        self.pending.clear();
        self.count = None;
    }

    /// Send a key to the screen `n` times.
    fn send_key(&mut self, code: KeyCode, mods: KeyModifiers, n: usize) {
        let ev = KeyEvent::new(code, mods);
        for _ in 0..n.clamp(1, 500) {
            self.with_screen(|s, ctx| s.on_key(ev, ctx));
        }
    }

    /// NORMAL mode: counts, then the app keys of `keymap::NORMAL`, then the screen's keys
    /// and its single-letter actions.
    fn on_normal_key(&mut self, k: KeyEvent) {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        // counts: 5j, 10G
        if let KeyCode::Char(c @ '0'..='9') = k.code
            && k.modifiers.is_empty()
            && self.pending.is_empty()
            && (c != '0' || self.count.is_some())
        {
            self.count = Some(self.count.unwrap_or(0).saturating_mul(10).saturating_add(c as usize - '0' as usize));
            return;
        }
        let n = self.count.unwrap_or(1);
        let mut typed = std::mem::take(&mut self.pending);
        let in_sequence = !typed.is_empty();
        if let Some(tok) = keymap::token(&k) {
            typed.push(tok);
            match keymap::lookup(keymap::NORMAL, &typed) {
                Lookup::Prefix => {
                    self.pending = typed;
                    return;
                }
                Lookup::Run(b) => {
                    self.count = None;
                    if b.screen_first && !matches!(self.with_screen(|s, ctx| s.on_key(k, ctx)).unwrap_or(Handled::No), Handled::No) {
                        return;
                    }
                    return self.run_cmd(b.cmd, n);
                }
                Lookup::None => {}
            }
        }
        self.count = None;
        if in_sequence {
            // `g` or Ctrl+w followed by a key that ends no sequence: drop both
            return;
        }
        // the screen's own keys: Enter, Tab, `/`, `i`, actions…
        let handled = self.with_screen(|s, ctx| s.on_key(k, ctx)).unwrap_or(Handled::No);
        if matches!(handled, Handled::No)
            && let KeyCode::Char(c) = k.code
            && !ctrl
        {
            self.run_action(&c.to_string());
        }
    }

    /// Run an app command of the key table, `n` times where a count makes sense.
    fn run_cmd(&mut self, cmd: Cmd, n: usize) {
        let none = KeyModifiers::NONE;
        match cmd {
            Cmd::Down => self.send_key(KeyCode::Down, none, n),
            Cmd::Up => self.send_key(KeyCode::Up, none, n),
            Cmd::Left => self.send_key(KeyCode::Left, none, n),
            Cmd::Right => self.send_key(KeyCode::Right, none, n),
            Cmd::Top => self.send_key(KeyCode::Home, none, 1),
            Cmd::Bottom => self.send_key(KeyCode::End, none, 1),
            Cmd::HalfDown => self.send_key(KeyCode::PageDown, none, n),
            Cmd::HalfUp => self.send_key(KeyCode::PageUp, none, n),
            Cmd::PageDown => self.send_key(KeyCode::PageDown, none, 2 * n),
            Cmd::PageUp => self.send_key(KeyCode::PageUp, none, 2 * n),
            Cmd::PrevPane => self.focus_prev(),
            Cmd::NextPane => self.send_key(KeyCode::Tab, none, 1),
            Cmd::NextTab => self.next_tab(true, n),
            Cmd::PrevTab => self.next_tab(false, n),
            Cmd::Leader => self.overlay = Overlay::Leader(Menu::Root),
            Cmd::Help => self.open_help(),
            Cmd::Palette => self.open_palette(),
            Cmd::Jump => self.open_jump(),
            Cmd::Back => self.back_or_quit(),
            Cmd::BackSoft => self.back_or_quit_soft(),
            Cmd::Quit => self.quit = true,
        }
    }

    /// `?`: every key of the current screen.
    fn open_help(&mut self) {
        let actions = self.screen_actions();
        let title = self.screens.get(&self.route).map(|s| s.screen.title()).unwrap_or_default();
        let leader: Vec<(String, String)> = self
            .leader_entries(Menu::Root)
            .into_iter()
            .map(|e| (if e.key == "␣" { "Space".into() } else { e.key }, if e.group { format!("+{}", e.label) } else { e.label }))
            .collect();
        self.help = Some(help::Help::new(help::rows(&title, &actions, &leader)));
    }

    /// Focus the previous pane (Shift+Tab); screens with two panes may only know Tab.
    fn focus_prev(&mut self) {
        let ev = KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT);
        if matches!(self.with_screen(|s, ctx| s.on_key(ev, ctx)).unwrap_or(Handled::No), Handled::No) {
            self.send_key(KeyCode::Tab, KeyModifiers::NONE, 1);
        }
    }

    /// Next / previous tab of a tabbed screen (Alt+→ / Alt+← for it).
    fn next_tab(&mut self, forward: bool, n: usize) {
        let code = if forward { KeyCode::Right } else { KeyCode::Left };
        self.send_key(code, KeyModifiers::ALT, n);
    }

    fn back_or_quit(&mut self) {
        if self.history.is_empty() {
            self.quit = true;
        } else {
            self.ctx.back();
        }
    }

    /// Esc in NORMAL: back a screen (never quits).
    fn back_or_quit_soft(&mut self) {
        if !self.history.is_empty() {
            self.ctx.back();
        }
    }

    /// A region of the app's own chrome (sidebar, status line, which-key).
    fn hit(&self, area: Rect, hit: Hit) {
        self.ctx.hits.borrow_mut().push((area, APP, hit));
    }

    fn on_mouse(&mut self, m: MouseEvent) {
        let pos = Position { x: m.column, y: m.row };
        let up = match m.kind {
            MouseEventKind::ScrollUp => Some(true),
            MouseEventKind::ScrollDown => Some(false),
            _ => None,
        };
        if let Some(h) = &mut self.help {
            match (up, m.kind) {
                (Some(up), _) => h.wheel(up),
                // a click outside the help closes it
                (_, MouseEventKind::Down(_))
                    if self.ctx.hits.borrow().iter().rev().find(|(r, _, _)| r.contains(pos)).is_none_or(|(_, id, _)| *id != APP) =>
                {
                    self.help = None
                }
                _ => {}
            }
            return;
        }
        if self.modal.is_some() {
            // the wheel moves a picker; clicks stay inside the popup
            if let Some(up) = up {
                self.on_key(KeyEvent::new(if up { KeyCode::Up } else { KeyCode::Down }, KeyModifiers::NONE));
            }
            return;
        }
        let hit = self.ctx.hits.borrow().iter().rev().find(|(r, _, _)| r.contains(pos)).map(|(_, id, h)| (*id, h.clone()));
        if m.kind == MouseEventKind::Down(MouseButton::Left) {
            if let Some((APP, Hit::Key(k))) = hit
                && self.overlay != Overlay::None
            {
                if k.code == KeyCode::Null {
                    return;
                }
                // a which-key entry: as if its key was pressed
                return self.on_key(k);
            }
            self.overlay = Overlay::None;
            self.reset_pending();
            match hit {
                Some((_, Hit::Go(route))) => self.go(route),
                // status line: `? more`, `␣ leader` (work in INSERT too)
                Some((APP, Hit::Key(k))) => match k.code {
                    KeyCode::Char('?') => self.open_help(),
                    KeyCode::Char(' ') => self.overlay = Overlay::Leader(Menu::Root),
                    _ => self.on_key(k),
                },
                Some((id, Hit::Key(k))) => {
                    self.with_screen_id(id, |s, ctx| s.on_key(k, ctx));
                }
                // a status-line hint: the screen's own action (also editor hints such as `:w`)
                Some((APP, Hit::Action(a))) => {
                    self.with_screen(|s, ctx| s.on_action(&a, ctx));
                }
                Some((id, Hit::Action(a))) => {
                    self.with_screen_id(id, |s, ctx| s.on_action(&a, ctx));
                }
                Some((id, Hit::Click(c))) => {
                    self.with_screen_id(id, |s, ctx| s.on_click(&c, ctx));
                }
                None => {
                    self.with_screen(|s, ctx| s.on_mouse(m, ctx));
                }
            }
            return;
        }
        if let Some(up) = up {
            if matches!(hit, Some((APP, Hit::Go(_)))) {
                return; // the sidebar does not scroll
            }
            if self.with_screen(|s, ctx| s.on_mouse(m, ctx)).is_none_or(|h| matches!(h, Handled::No)) {
                self.send_key(if up { KeyCode::Up } else { KeyCode::Down }, KeyModifiers::NONE, 2);
            }
            return;
        }
        // drags and releases: an editor selects text with them
        self.with_screen(|s, ctx| s.on_mouse(m, ctx));
    }

    fn screen_actions(&self) -> Vec<Action> {
        self.screens.get(&self.route).map(|s| s.screen.actions()).unwrap_or_default()
    }

    /// Entries of a leader menu (LazyVim-style which-key; groups are marked `+`).
    fn leader_entries(&self, menu: Menu) -> Vec<Entry> {
        match menu {
            Menu::Root => vec![
                Entry::cmd("␣", "Go to… (Ctrl+p)"),
                Entry::cmd("c", "Chats"),
                Entry::cmd("p", "Projects"),
                Entry::cmd("s", "System"),
                Entry::cmd("h", "Harness (agents)"),
                Entry::cmd(",", "Settings"),
                Entry::group("a", "actions"),
                Entry::group("w", "windows"),
                Entry::group("t", "tabs"),
                Entry::cmd("e", "Sidebar"),
                Entry::cmd("r", "Reload"),
                Entry::cmd("H", "Switch hub"),
                Entry::cmd("L", "Log out"),
                Entry::cmd("q", "Quit"),
            ],
            Menu::Windows => vec![
                Entry::cmd("h", "Pane left"),
                Entry::cmd("j", "Pane below"),
                Entry::cmd("k", "Pane above"),
                Entry::cmd("l", "Pane right"),
                Entry::cmd("w", "Next pane"),
            ],
            Menu::Tabs => {
                let mut e = vec![Entry::cmd("n", "Next tab"), Entry::cmd("p", "Previous tab")];
                let names = self.screens.get(&self.route).map(|s| s.screen.tab_names()).unwrap_or_default();
                for (i, name) in names.into_iter().enumerate() {
                    if let Some(key) = tab_key(i) {
                        e.push(Entry { key: key.to_string(), label: name, group: false });
                    }
                }
                e
            }
            Menu::Actions => {
                self.screen_actions().into_iter().map(|a| Entry { key: a.key.to_string(), label: a.label, group: false }).collect()
            }
        }
    }

    fn on_leader_key(&mut self, menu: Menu, k: KeyEvent) {
        let KeyCode::Char(c) = k.code else { return };
        let key = c.to_string();
        match menu {
            Menu::Root => match key.as_str() {
                " " => self.open_jump(),
                "c" => self.go(Route::Home),
                "p" => self.go(Route::Projects),
                "s" => self.go(Route::System(None)),
                "h" => self.go(Route::Harness(None)),
                "," => self.go(Route::Settings(None)),
                "a" if self.screen_actions().is_empty() => self.ctx.info("No actions here: ? lists every key of this screen"),
                "a" => self.overlay = Overlay::Leader(Menu::Actions),
                "w" => self.overlay = Overlay::Leader(Menu::Windows),
                "t" => self.overlay = Overlay::Leader(Menu::Tabs),
                "e" => self.sidebar = !self.sidebar,
                "r" => {
                    self.refresh_shared();
                    self.with_screen(|s, ctx| s.on_show(ctx));
                }
                "H" => self.open_hubs(),
                "L" => self.log_out(),
                "q" => self.quit = true,
                _ => {}
            },
            Menu::Windows => match key.as_str() {
                "h" | "k" => self.focus_prev(),
                "l" | "j" | "w" => self.send_key(KeyCode::Tab, KeyModifiers::NONE, 1),
                _ => {}
            },
            Menu::Tabs => match key.as_str() {
                "n" => self.next_tab(true, 1),
                "p" => self.next_tab(false, 1),
                _ => {
                    // straight to the tab, also past the ninth and while its neighbour is typing
                    let count = self.screens.get(&self.route).map_or(0, |s| s.screen.tab_names().len());
                    if let Some(i) = (0..count).find(|i| tab_key(*i) == Some(c)) {
                        self.with_screen(|s, ctx| s.on_action(&format!("tab:{i}"), ctx));
                    }
                }
            },
            Menu::Actions => self.run_action(&key),
        }
        self.apply_requests();
    }

    /// End the session on the hub, then show the sign-in screen.
    fn log_out(&mut self) {
        if self.user.is_none() {
            self.ctx.info("This hub has no accounts: there is nothing to log out of");
            return;
        }
        self.ctx.screen = APP;
        // signed out here whatever the hub answers
        self.ctx.call(|c| async move { c.logout().await }, |_| AppTask::LoggedOut);
    }

    /// Run a screen action by its key.
    fn run_action(&mut self, key: &str) {
        if let Some(a) = self.screen_actions().into_iter().find(|a| a.key == key) {
            self.with_screen(|s, ctx| s.on_action(a.key, ctx));
        }
    }

    /// `Ctrl+p` / `Space Space`: go to a session, project, group or section, fuzzy-filtered.
    fn open_jump(&mut self) {
        let shared = &self.ctx.shared;
        let name = |v: &Value| v["name"].as_str().unwrap_or_default().to_string();
        let mut items: Vec<(String, String)> = shared
            .sessions
            .iter()
            .map(|s| (format!("session:{}", s["id"].as_str().unwrap_or_default()), session_label(s, shared)))
            .collect();
        items.extend(shared.projects.iter().map(|p| {
            (
                format!("project:{}", p["id"].as_str().unwrap_or_default()),
                format!("{}  · project · {}", name(p), p["path"].as_str().unwrap_or_default()),
            )
        }));
        items.extend(
            shared.groups.iter().map(|g| (format!("group:{}", g["id"].as_str().unwrap_or_default()), format!("{}  · group", name(g)))),
        );
        for (id, label) in SECTIONS {
            items.push((id.to_string(), format!("{label}  · section")));
        }
        self.modal = Some((
            APP,
            Modal::Pick { title: "Go to".into(), items, filter: String::new(), selected: 0, key: Reply::from("jump") },
            TextInput::default(),
        ));
    }

    /// Where a jump list entry goes.
    fn jump_route(&self, id: &str) -> Option<Route> {
        let (kind, rest) = id.split_once(':')?;
        Some(match kind {
            "session" => self.session_route(rest),
            "project" => Route::Project(rest.into()),
            "group" => Route::Group(rest.into()),
            "go" => section_route(rest)?,
            _ => return None,
        })
    }

    /// `:` — every screen action and global command, fuzzy-filtered.
    fn open_palette(&mut self) {
        let mut items: Vec<(String, String)> =
            self.screen_actions().into_iter().map(|a| (format!("action:{}", a.key), format!("{}   ({})", a.label, a.key))).collect();
        for (id, label) in [
            ("go:chats", "Go to chats"),
            ("go:projects", "Go to projects"),
            ("go:system", "Go to system"),
            ("go:harness", "Go to harness (agents)"),
            ("go:settings", "Go to settings"),
            ("cmd:jump", "Go to a session, project or group  (Ctrl+p)"),
            ("cmd:help", "Help: every key of this screen  (?)"),
            ("cmd:sidebar", "Toggle sidebar"),
            ("cmd:reload", "Reload"),
            ("cmd:back", "Back"),
            ("cmd:hub", "Switch hub"),
            ("cmd:logout", "Log out"),
            ("cmd:quit", "Quit  (:q)"),
        ] {
            items.push((id.into(), label.into()));
        }
        self.modal = Some((
            APP,
            Modal::Pick { title: ":".into(), items, filter: String::new(), selected: 0, key: Reply::from("palette") },
            TextInput::default(),
        ));
    }

    fn run_palette(&mut self, id: &str) {
        match id {
            go if go.starts_with("go:") => {
                if let Some(route) = section_route(&go[3..]) {
                    self.go(route);
                }
            }
            "cmd:jump" => self.open_jump(),
            "cmd:sidebar" => self.sidebar = !self.sidebar,
            "cmd:reload" => {
                self.refresh_shared();
                self.with_screen(|s, ctx| s.on_show(ctx));
            }
            "cmd:back" => self.ctx.back(),
            "cmd:help" => self.open_help(),
            "cmd:hub" => self.open_hubs(),
            "cmd:logout" => self.log_out(),
            "cmd:quit" => self.quit = true,
            other => {
                if let Some(key) = other.strip_prefix("action:")
                    && let Some(a) = self.screen_actions().into_iter().find(|a| a.key == key)
                {
                    self.with_screen(|s, ctx| s.on_action(a.key, ctx));
                }
            }
        }
        self.apply_requests();
    }

    fn on_modal_key(&mut self, k: KeyEvent) {
        self.modal_key(k);
        // the modal closed (and its answer opened no other): the next waiting one
        self.next_modal();
    }

    fn modal_key(&mut self, k: KeyEvent) {
        let Some((owner, modal, mut input)) = self.modal.take() else { return };
        let mut answer: Option<(Reply, Value)> = None;
        let mut keep = None;
        // a live filter's text so far, sent to its screen while the prompt stays open
        let mut live: Option<(Reply, String)> = None;
        match modal {
            Modal::Input { title, value, key, secret, multiline } => match input.on_key(k) {
                InputEvent::Submit => answer = Some((key, Value::String(input.value()))),
                // a live filter goes back to what it was
                InputEvent::Cancel if key.is_live() => answer = Some((key, Value::String(value))),
                InputEvent::Cancel => answer = Some((key, Value::Null)),
                InputEvent::Changed if key.is_live() => {
                    live = Some((key.clone(), input.value()));
                    keep = Some(Modal::Input { title, value, key, secret, multiline });
                }
                _ => keep = Some(Modal::Input { title, value, key, secret, multiline }),
            },
            Modal::Confirm { title, message, key, danger } => match k.code {
                // the version question: Esc only closes it, `n` is an answer that is remembered
                KeyCode::Esc if owner == APP && key == "follow" => answer = Some((key, Value::Null)),
                // Enter alone never confirms something that can't be undone
                KeyCode::Char('y') => answer = Some((key, Value::Bool(true))),
                KeyCode::Enter if !danger => answer = Some((key, Value::Bool(true))),
                KeyCode::Esc | KeyCode::Char('n') => answer = Some((key, Value::Bool(false))),
                _ => keep = Some(Modal::Confirm { title, message, key, danger }),
            },
            Modal::Message { title, text } => match k.code {
                KeyCode::Enter | KeyCode::Esc | KeyCode::Char('q') => {}
                _ => keep = Some(Modal::Message { title, text }),
            },
            Modal::Pick { title, items, mut filter, mut selected, key } => {
                let visible = filtered(&items, &filter);
                match k.code {
                    KeyCode::Esc => answer = Some((key.clone(), Value::Null)),
                    KeyCode::Enter => {
                        answer =
                            Some((key.clone(), visible.get(selected).map(|((id, _), _)| Value::String(id.clone())).unwrap_or(Value::Null)))
                    }
                    KeyCode::Down => selected = (selected + 1).min(visible.len().saturating_sub(1)),
                    KeyCode::Up => selected = selected.saturating_sub(1),
                    KeyCode::Home => selected = 0,
                    KeyCode::End => selected = visible.len().saturating_sub(1),
                    KeyCode::PageDown => selected = (selected + 10).min(visible.len().saturating_sub(1)),
                    KeyCode::PageUp => selected = selected.saturating_sub(10),
                    KeyCode::Char('n' | 'j') if k.modifiers.contains(KeyModifiers::CONTROL) => {
                        selected = (selected + 1).min(visible.len().saturating_sub(1))
                    }
                    KeyCode::Char('p' | 'k') if k.modifiers.contains(KeyModifiers::CONTROL) => selected = selected.saturating_sub(1),
                    KeyCode::Char('u') if k.modifiers.contains(KeyModifiers::CONTROL) => {
                        filter.clear();
                        selected = 0;
                    }
                    KeyCode::Char('w') if k.modifiers.contains(KeyModifiers::CONTROL) => {
                        let trimmed = filter.trim_end().len();
                        filter.truncate(filter[..trimmed].rfind(' ').map(|i| i + 1).unwrap_or(0));
                        selected = 0;
                    }
                    KeyCode::Char(_) if k.modifiers.contains(KeyModifiers::CONTROL) => {}
                    KeyCode::Backspace => {
                        filter.pop();
                        selected = 0;
                    }
                    KeyCode::Char(c) => {
                        filter.push(c);
                        selected = 0;
                    }
                    _ => {}
                }
                if answer.is_none() {
                    keep = Some(Modal::Pick { title, items, filter, selected, key });
                }
            }
        }
        if let Some(m) = keep {
            self.modal = Some((owner, m, input));
        }
        if let Some((key, text)) = live {
            self.answer(owner, &key, Value::String(text));
        }
        if let Some((key, value)) = answer {
            if owner == APP {
                if key == "palette"
                    && let Some(id) = value.as_str()
                {
                    let id = id.to_string();
                    self.run_palette(&id);
                } else if key == "jump"
                    && let Some(id) = value.as_str()
                {
                    if let Some(route) = self.jump_route(id) {
                        self.go(route);
                    }
                } else if key == "hubs"
                    && let Some(id) = value.as_str()
                {
                    let url = id.strip_prefix("hub:").map(String::from);
                    self.switch_hub(url);
                } else if key == "follow" {
                    self.on_follow(value.as_bool());
                }
            } else {
                self.answer(owner, &key, value);
            }
        }
    }

    /// A modal's answer to the screen that opened it: a typed message or a keyed task result.
    fn answer(&mut self, owner: ScreenId, key: &Reply, value: Value) {
        match key.msg(value.clone()) {
            Some(msg) => self.with_screen_id(owner, |s, ctx| s.on_msg(msg, ctx)),
            None => self.with_screen_id(owner, |s, ctx| s.on_task(key.key().unwrap_or_default(), Ok(value), ctx)),
        };
    }

    /// Where a session lives: its project, group, or the chats.
    fn session_route(&self, id: &str) -> Route {
        let s = self.ctx.shared.sessions.iter().find(|s| s["id"] == id);
        match s.map(|s| (s["projectId"].as_str(), s["groupId"].as_str())) {
            Some((Some(p), _)) => Route::ProjectSession { project: p.into(), session: id.into() },
            Some((None, Some(g))) => Route::GroupSession { group: g.into(), session: id.into() },
            _ => Route::Chat(id.into()),
        }
    }
}

/// The key of tab `i` in the `Space t` menu: `1`…`9`, `0` for the tenth, then letters (`n`
/// and `p` are next / previous).
fn tab_key(i: usize) -> Option<char> {
    const KEYS: &str = "1234567890abcdefghijklmoqrstuvwxyz";
    KEYS.chars().nth(i)
}

/// Items of a picker matching the filter, best first, with the matched char positions.
fn filtered<'a>(items: &'a [(String, String)], filter: &str) -> Vec<(&'a (String, String), Vec<usize>)> {
    crate::fuzzy::filter(items, filter)
}

/// A prompt that filters a list: the screen gets the text on every key (`/` filters as
/// you type), and Esc restores the filter it had. Keys are `filter` or `<what>-filter`,
/// behind the prefixes of tabs (`tab2:filter`).
#[cfg(test)]
fn is_live_filter(key: &str) -> bool {
    Reply::from(key).is_live()
}

pub fn session_label(s: &Value, shared: &Shared) -> String {
    let scope = match (s["projectId"].as_str(), s["groupId"].as_str()) {
        (Some(p), _) => shared.projects.iter().find(|x| x["id"] == p).and_then(|x| x["name"].as_str()).unwrap_or("project").to_string(),
        (None, Some(g)) => shared.groups.iter().find(|x| x["id"] == g).and_then(|x| x["name"].as_str()).unwrap_or("group").to_string(),
        _ => "chat".into(),
    };
    format!("{}  · {} · {}", s["title"].as_str().unwrap_or_default(), scope, s["agent"]["kind"].as_str().unwrap_or_default())
}

/// The top-level sections (jump list ids).
const SECTIONS: [(&str, &str); 5] = [
    ("go:chats", "Chats"),
    ("go:projects", "Projects"),
    ("go:system", "System"),
    ("go:harness", "Harness (agents)"),
    ("go:settings", "Settings"),
];

fn section_route(name: &str) -> Option<Route> {
    Some(match name {
        "chats" => Route::Home,
        "projects" => Route::Projects,
        "system" => Route::System(None),
        "harness" => Route::Harness(None),
        "settings" => Route::Settings(None),
        _ => return None,
    })
}

/// Open a URL in the local browser (xdg-open / open).
fn open_url(url: &str, ctx: &mut Ctx) {
    let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
    match std::process::Command::new(opener)
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    {
        Ok(mut child) => {
            // reap it, or every opened link stays a zombie until the TUI exits
            std::thread::spawn(move || child.wait());
            ctx.info(format!("opened {url}"));
        }
        Err(_) => ctx.info(format!("open in a browser: {url}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tui_follows_the_hub_version() {
        use VersionAdvice::*;
        assert_eq!(version_advice("0.4.9", "0.4.9", true, false), None);
        // a remote hub, no hub service here: follow it either way, also down
        assert_eq!(version_advice("0.5.0", "0.4.9", true, false), Follow);
        assert_eq!(version_advice("0.5.2", "0.5.9", true, false), Follow);
        // this machine's hub is never switched from under it
        assert_eq!(version_advice("0.4.1", "0.4.9", true, true), Restart);
        assert_eq!(version_advice("0.4.1", "0.4.9", false, true), Restart);
        assert_eq!(version_advice("0.5.0", "0.4.9", true, true), Manual);
        // a hub service here (or a cargo build): only told how
        assert_eq!(version_advice("0.5.0", "0.4.9", false, false), Manual);
        assert_eq!(version_advice("0.4.1", "0.4.9", false, false), Manual);
        assert_eq!(version_advice("dev", "0.4.9", true, false), None);
    }

    #[test]
    fn a_release_from_before_signing_is_never_offered() {
        use VersionAdvice::*;
        let first = hubness_core::version::FIRST_SIGNED;
        // `hubness update` can't install it: the installer is named instead
        assert_eq!(version_advice("0.4.9", "0.5.1", true, false), Unsigned);
        assert_eq!(version_advice("0.4.9", "0.5.1", false, false), Manual);
        assert_eq!(version_advice("0.4.9", "0.5.1", true, true), Restart, "this machine's own hub");
        assert_eq!(version_advice(first, "0.5.1", true, false), Follow);
        assert_eq!(version_advice("0.6.0", first, true, false), Follow);
        assert!(crate::match_command("0.4.9").contains("install.sh") && crate::match_command("0.4.9").ends_with("--version 0.4.9"));
        assert_eq!(crate::match_command("0.6.0"), "hubness update --version 0.6.0");
    }

    #[test]
    fn every_tab_has_a_key_in_the_tabs_menu() {
        let keys: Vec<char> = (0..12).filter_map(tab_key).collect();
        assert_eq!(keys.iter().collect::<String>(), "1234567890ab");
        let all: Vec<char> = (0..40).filter_map(tab_key).collect();
        assert!(!all.contains(&'n') && !all.contains(&'p'), "n and p stay next / previous");
        let mut unique = all.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), all.len());
    }

    #[test]
    fn a_hub_on_this_machine_is_told_by_its_address() {
        assert_eq!(host_port("https://box.tailnet.ts.net"), ("box.tailnet.ts.net", None));
        assert_eq!(host_port("http://10.0.0.5:8787/x"), ("10.0.0.5", Some(8787)));
        assert_eq!(host_port("http://[::1]:8787"), ("::1", Some(8787)));
        assert_eq!(host_port("http://[fd7a::1]"), ("fd7a::1", None));
        assert!(is_own_address("127.0.0.1".parse().unwrap()));
        // TEST-NET-1 is nobody's address
        assert!(!is_own_address("192.0.2.1".parse().unwrap()));
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        assert!(rt.block_on(on_this_machine("http://localhost:9000")));
        assert!(!rt.block_on(on_this_machine("http://192.0.2.1:8787")), "a remote address");
        // an address one of this machine's interfaces has: its hub, whatever the name
        if let Ok(ip) =
            std::net::UdpSocket::bind("0.0.0.0:0").and_then(|s| s.connect("192.0.2.1:9").and_then(|_| s.local_addr())).map(|a| a.ip())
            && !ip.is_unspecified()
        {
            assert!(rt.block_on(on_this_machine(&format!("http://{ip}:8787"))), "{ip} is this machine's");
        }
    }

    #[test]
    fn local_hubs() {
        for url in ["http://127.0.0.1:8787", "http://localhost:9000", "http://[::1]:8787", "http://localhost"] {
            assert!(is_local(url), "{url}");
        }
        for url in ["https://hub.example.com", "http://10.0.0.5:8787", "https://localhost.example.com"] {
            assert!(!is_local(url), "{url}");
        }
    }

    #[test]
    fn declining_keeps_the_version_for_this_hub_version_only() {
        let dir = std::env::temp_dir().join(format!("hubness-tui-follow-{}", std::process::id()));
        // SAFETY: the only test that reads the store from XDG_CONFIG_HOME
        unsafe { std::env::set_var("XDG_CONFIG_HOME", &dir) };
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        // a remote hub (this machine's own is never switched from under it)
        let mut app = {
            let _guard = rt.enter();
            let (tx, _rx) = mpsc::unbounded_channel();
            App::new(hubness_client::Client::new("http://hub.invalid:1", None).unwrap(), tx, None, None, true, None)
        };
        app.on_hub_version("99.0.1".into(), false);
        assert!(
            matches!(&app.modal, Some((APP, Modal::Confirm { danger: true, .. }, _))),
            "a hub of another version asks; only y confirms"
        );
        // Enter is not an answer; Esc closes without remembering
        app.handle(key(KeyCode::Enter));
        assert!(app.modal.is_some() && !app.quit, "Enter does not install anything");
        app.handle(key(KeyCode::Esc));
        assert!(app.modal.is_none() && !app.quit);
        assert_eq!(
            crate::hubs::Store::load().get("http://hub.invalid:1").and_then(|h| h.keep_version.clone()),
            None,
            "Esc remembers nothing"
        );
        // the same version again (the stream reconnected): no second question in this run
        app.on_hub_version("99.0.1".into(), false);
        assert!(app.modal.is_none());
        // the next start asks again; `n` is remembered
        app.hub_version = None;
        app.on_hub_version("99.0.1".into(), false);
        assert!(app.modal.is_some(), "asked again after Esc");
        app.handle(key(KeyCode::Char('n')));
        assert!(!app.quit && app.modal.is_none());
        assert_eq!(
            crate::hubs::Store::load().get("http://hub.invalid:1").and_then(|h| h.keep_version.clone()).as_deref(),
            Some("99.0.1"),
            "n keeps this TUI for this hub version"
        );
        app.hub_version = None;
        app.on_hub_version("99.0.1".into(), false);
        assert!(app.modal.is_none(), "not asked again for the same hub version");
        // the hub restarted as another version while the TUI ran
        app.on_hub_version("99.0.2".into(), false);
        assert!(app.modal.is_some(), "asked again when the hub changes");
        app.handle(key(KeyCode::Char('y')));
        assert!(app.quit && matches!(&app.next, Some(Next::Follow(v)) if v == "99.0.2"));
        // a release from before signing is explained, never offered
        app.quit = false;
        app.modal = None;
        app.on_hub_version("0.0.1".into(), false);
        assert!(matches!(&app.modal, Some((APP, Modal::Message { text, .. }, _)) if text.contains("install.sh")), "the installer is named");
        // a hub on this machine (told by its address) is never switched from under it; the
        // answer comes the way it does after a reconnect
        app.modal = None;
        app.on_app_task(AppTask::HubVersion(Ok(serde_json::json!({ "version": "99.0.3" })), true));
        assert!(matches!(&app.modal, Some((APP, Modal::Message { .. }, _))), "only told how");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_global_stream_is_opened_again_after_a_pause_and_the_version_is_asked_again() {
        let (rt, mut app) = app();
        let _guard = rt.enter();
        let ended = || AppEvent::StreamEnded { screen: APP, key: "global".into(), error: Some("refused".into()), status: None };
        app.handle(ended());
        app.handle(ended());
        assert_eq!(app.reconnect.clone().next_delay().as_secs(), 4, "each end waits longer: 1 s, 2 s, then 4 s");
        // a message of the stream (or the agent list) means the hub is back
        app.handle(AppEvent::Stream { screen: APP, key: "global".into(), msg: serde_json::json!({ "type": "x" }) });
        assert_eq!(app.reconnect.clone().next_delay().as_secs(), 1);
        // the version is asked again with every reconnect: the same one is not news
        // (a new one is: `declining_keeps_the_version_for_this_hub_version_only`)
        app.hub_version = Some("99.1.0".into());
        let same = AppTask::HubVersion(Ok(serde_json::json!({ "version": "99.1.0" })), false);
        app.handle(AppEvent::Msg { screen: APP, msg: crate::core::Msg::new("", same) });
        assert!(app.modal.is_none());
    }

    #[test]
    fn a_failed_switch_is_said_once_the_hub_is_open() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let _guard = rt.enter();
        let (tx, _rx) = mpsc::unbounded_channel();
        let client = hubness_client::Client::new("http://127.0.0.1:1", None).unwrap();
        let app = App::new(client, tx, None, None, true, Some("hubness 0.5.1 could not be installed here".into()));
        assert!(matches!(&app.modal, Some((APP, Modal::Message { text, .. }, _)) if text.contains("could not be installed")));
        assert!(app.notice.is_none());
    }

    #[test]
    fn an_agent_list_that_cant_be_read_is_said() {
        let (rt, mut app) = app();
        let _guard = rt.enter();
        app.on_app_task(AppTask::Agents(Err(anyhow::anyhow!("unexpected response (unknown variant `tree`)"))));
        assert!(matches!(&app.ctx.status, Some((text, true)) if text.contains("agents") && text.contains("unknown variant")));
    }

    /// An app on a hub that isn't there (requests fail in the background), with the runtime
    /// its screens start tasks on.
    fn app() -> (tokio::runtime::Runtime, App) {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let app = {
            let _guard = rt.enter();
            let (tx, _rx) = mpsc::unbounded_channel();
            App::new(hubness_client::Client::new("http://127.0.0.1:1", None).unwrap(), tx, None, None, false, None)
        };
        (rt, app)
    }

    fn key(code: KeyCode) -> AppEvent {
        AppEvent::Input(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)))
    }

    fn visible_id(app: &App) -> ScreenId {
        app.screens[&app.route].id
    }

    #[test]
    fn a_modal_never_replaces_an_open_one() {
        let (rt, mut app) = app();
        let _guard = rt.enter();
        app.ctx.screen = visible_id(&app);
        app.ctx.prompt("name", "Name", "typed so far");
        app.apply_requests();
        // an answer to a background request arrives while the prompt is open
        app.ctx.screen = visible_id(&app);
        app.ctx.message("prod: can't connect", "timeout");
        app.ctx.confirm("sure", "Sure?", "…", false);
        app.apply_requests();
        assert!(matches!(&app.modal, Some((_, Modal::Input { key, .. }, input)) if key == "name" && input.value() == "typed so far"));
        assert_eq!(app.queued.len(), 2);
        // closing the prompt shows the waiting ones, in order
        app.handle(key(KeyCode::Esc));
        assert!(matches!(&app.modal, Some((_, Modal::Message { title, .. }, _)) if title == "prod: can't connect"));
        app.handle(key(KeyCode::Enter));
        assert!(matches!(&app.modal, Some((_, Modal::Confirm { key, .. }, _)) if key == "sure"));
        app.handle(key(KeyCode::Esc));
        assert!(app.modal.is_none() && app.queued.is_empty());
    }

    #[test]
    fn a_screen_the_user_left_neither_navigates_nor_pops_up() {
        let (rt, mut app) = app();
        let _guard = rt.enter();
        let home = visible_id(&app);
        app.go(Route::Projects);
        assert_eq!(app.route, Route::Projects);
        // the chats screen's request finishes now
        app.ctx.screen = home;
        app.ctx.go(Route::Chat("s1".into()));
        app.ctx.back();
        app.ctx.message("Created", "the session is ready\nmore");
        app.ctx.prompt("title", "Title", "");
        app.apply_requests();
        assert_eq!(app.route, Route::Projects, "the user stays where they are");
        assert_eq!(app.history, vec![Route::Home]);
        assert!(app.modal.is_none(), "no popup over another screen");
        assert_eq!(app.ctx.status, Some(("Created: the session is ready".into(), false)), "a message becomes a status line");

        // queued while its screen was shown, then the user left before it came up
        app.ctx.screen = visible_id(&app);
        app.ctx.prompt("a", "A", "");
        app.ctx.message("Later", "text");
        app.apply_requests();
        assert_eq!(app.queued.len(), 1);
        app.queued[0].0 = home;
        app.handle(key(KeyCode::Esc));
        assert!(app.modal.is_none());
        assert_eq!(app.ctx.status, Some(("Later: text".into(), false)));

        // the screen on display and the app itself still navigate
        app.ctx.screen = visible_id(&app);
        app.ctx.go(Route::Settings(None));
        app.apply_requests();
        assert_eq!(app.route, Route::Settings(None));
    }

    #[test]
    fn a_paste_goes_where_the_keys_go() {
        let (rt, mut app) = app();
        let _guard = rt.enter();
        let paste = |app: &mut App, text: &str| app.handle(AppEvent::Input(Event::Paste(text.into())));

        // the picker: into its filter, as one line
        app.open_palette();
        paste(&mut app, "  quit\n");
        let Some((_, Modal::Pick { filter, selected, items, .. }, _)) = &app.modal else { panic!("the palette is open") };
        assert_eq!((filter.as_str(), *selected), ("quit", 0));
        assert_eq!(filtered(items, filter)[0].0.0, "cmd:quit");
        app.handle(key(KeyCode::Esc));

        // a prompt: into its input, newlines and all for a multi-line one
        app.ctx.screen = visible_id(&app);
        app.ctx.prompt_multiline("text", "Text", "");
        app.apply_requests();
        paste(&mut app, "one\ntwo");
        assert!(matches!(&app.modal, Some((_, Modal::Input { .. }, input)) if input.value() == "one\ntwo"));
        app.handle(key(KeyCode::Esc));

        // a message, the help and the leader menu swallow it: nothing reaches the screen below
        app.ctx.screen = visible_id(&app);
        app.ctx.message("Done", "ok");
        app.apply_requests();
        paste(&mut app, "x");
        assert!(matches!(&app.modal, Some((_, Modal::Message { .. }, _))));
        app.handle(key(KeyCode::Enter));
        app.open_help();
        paste(&mut app, "refresh");
        assert_eq!(app.help.as_ref().map(|h| h.filter.as_str()), Some(""));
        app.handle(key(KeyCode::Char('/')));
        paste(&mut app, "refresh");
        assert_eq!(app.help.as_ref().map(|h| h.filter.as_str()), Some("refresh"));
        app.help = None;
        app.overlay = Overlay::Leader(Menu::Root);
        paste(&mut app, "c");
        assert!(app.overlay == Overlay::Leader(Menu::Root) && app.route == Route::Home, "a paste is not a leader key");
    }

    #[test]
    fn live_filters_by_key() {
        assert!(is_live_filter("filter"));
        assert!(is_live_filter("tab3:filter"));
        assert!(is_live_filter("tab0:import-filter"));
        assert!(!is_live_filter("filter:rename"));
        assert!(!is_live_filter("rename"));
        // only the key's own last part counts, and only the whole word
        assert!(is_live_filter("tab1:tab2:log-filter"));
        for other in ["filters", "prefilter", "tab2:filter:name", "tab0:filter-name", "", "tab1:"] {
            assert!(!is_live_filter(other), "{other}");
        }
    }

    #[test]
    fn sections_route() {
        for (id, _) in SECTIONS {
            assert!(section_route(&id[3..]).is_some(), "{id}");
        }
        assert_eq!(section_route("nope"), None);
    }
}
