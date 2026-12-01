//! The TUI's runtime model: screens, the context they act through, and the events that
//! flow back to them.
//!
//! A screen never blocks: it starts API calls and live streams; results come back to the
//! same screen instance. Tasks and streams of a closed screen are dropped.
//!
//! Typed tasks: a screen declares its own message enum (`enum Task { Loaded(Result<…>), … }`),
//! starts jobs with [`Ctx::call`] / [`Ctx::fetch`] / [`Ctx::request`] / [`Ctx::spawn`] and asks
//! through modals with a typed [`Reply`]; every result arrives as a [`Msg`] in
//! `Screen::on_msg`, read back with [`Msg::take`] into one `match`.
//!
//! The older keyed path (`Ctx::task` / `Ctx::get` / `Ctx::send` and string modal keys,
//! answered in `Screen::on_task(key, Result<Value>)`) still works for the screens not moved
//! over yet. Live streams stay keyed (`Ctx::stream`, `Screen::on_stream`).

use std::any::Any;
use std::collections::HashMap;
use std::future::Future;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use crossterm::event::KeyEvent;
use hubness_client::Client;
use hubness_core::{AgentInfo, AgentsResponse};
use ratatui::Frame;
use ratatui::layout::Rect;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

/// Where the app can go (mirrors the web app's routes).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Route {
    /// Chats: the session list and the new-chat composer.
    Home,
    Chat(String),
    Projects,
    Project(String),
    ProjectSession {
        project: String,
        session: String,
    },
    Group(String),
    GroupSession {
        group: String,
        session: String,
    },
    System(Option<String>),
    Harness(Option<String>),
    Settings(Option<String>),
}

impl Route {
    /// The section of the sidebar the route belongs to.
    pub fn section(&self) -> Section {
        match self {
            Route::Home | Route::Chat(_) => Section::Chats,
            Route::Projects | Route::Project(_) | Route::ProjectSession { .. } => Section::Projects,
            Route::Group(_) | Route::GroupSession { .. } => Section::Projects,
            Route::System(_) => Section::System,
            Route::Harness(_) => Section::Harness,
            Route::Settings(_) => Section::Settings,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    Chats,
    Projects,
    System,
    Harness,
    Settings,
}

/// A key a screen offers, shown in the which-key panel and the footer.
#[derive(Debug, Clone)]
pub struct Action {
    pub key: &'static str,
    pub label: String,
}

impl Action {
    pub fn new(key: &'static str, label: impl Into<String>) -> Self {
        Self { key, label: label.into() }
    }
}

/// What a mouse click on a region does.
#[derive(Clone, Debug)]
pub enum Hit {
    Go(Route),
    /// A screen action by its key (as from `actions()`).
    Action(String),
    /// A key sent to the screen.
    Key(KeyEvent),
    /// A screen-defined target: `Screen::on_click(id)` (list rows: `"<list>:<index>"`).
    Click(String),
}

/// What a key press did.
pub enum Handled {
    /// The screen used it.
    Yes,
    /// Not the screen's key: the app may use it (navigation, leader, quit).
    No,
}

pub type ScreenId = u64;

/// One screen of the app.
/// Screens live on the app loop's task and never cross threads, so they need not be `Send`
/// (editor state from edtui holds an `Rc`).
pub trait Screen {
    fn title(&self) -> String;
    fn draw(&mut self, f: &mut Frame, area: Rect, ctx: &Ctx);
    fn on_key(&mut self, key: KeyEvent, ctx: &mut Ctx) -> Handled;
    /// A keyed task this screen started has finished (or a keyed modal answered).
    fn on_task(&mut self, _key: &str, _result: anyhow::Result<Value>, _ctx: &mut Ctx) {}
    /// A typed task this screen started has finished, or a modal it opened with a typed
    /// [`Reply`] answered: `msg.take::<Task>()` gives the screen's own message back.
    fn on_msg(&mut self, _msg: Msg, _ctx: &mut Ctx) {}
    /// A message of a live stream this screen opened.
    fn on_stream(&mut self, _key: &str, _msg: Value, _ctx: &mut Ctx) {}
    /// Screen-specific actions for the which-key panel.
    fn actions(&self) -> Vec<Action> {
        vec![]
    }
    /// The screen is typing text: single letters are not shortcuts.
    fn captures_text(&self) -> bool {
        false
    }
    /// Called when the screen becomes visible (first time and again later: refresh here).
    fn on_show(&mut self, _ctx: &mut Ctx) {}
    /// One of `actions()` chosen from the which-key panel (or its key pressed directly).
    fn on_action(&mut self, _key: &str, _ctx: &mut Ctx) {}
    /// Pasted text (bracketed paste).
    fn on_paste(&mut self, _text: &str, _ctx: &mut Ctx) {}
    /// A click on a region the screen registered with `Ctx::click`.
    fn on_click(&mut self, _id: &str, _ctx: &mut Ctx) {}
    /// A mouse event no registered region took (wheel, clicks inside an editor).
    fn on_mouse(&mut self, _m: crossterm::event::MouseEvent, _ctx: &mut Ctx) -> Handled {
        Handled::No
    }
    /// The mode for the status line while the screen takes the keys (`INSERT` by default).
    fn mode(&self) -> Option<&'static str> {
        None
    }
    /// Key hints for the status line; by default the screen's actions.
    fn hints(&self) -> Vec<(String, String)> {
        self.actions().into_iter().map(|a| (a.key.to_string(), a.label)).collect()
    }
    /// Names of the screen's tabs (for the `Space t` menu); empty when it has none.
    fn tab_names(&self) -> Vec<String> {
        vec![]
    }
    /// A short plain-words explanation of what the screen shows, added to the which-key title.
    fn help(&self) -> Option<String> {
        None
    }
}

/// Events delivered to the app loop.
pub enum AppEvent {
    Input(crossterm::event::Event),
    Task {
        screen: ScreenId,
        key: String,
        result: anyhow::Result<Value>,
    },
    /// A typed task finished.
    Msg {
        screen: ScreenId,
        msg: Msg,
    },
    Stream {
        screen: ScreenId,
        key: String,
        msg: Value,
    },
    StreamEnded {
        screen: ScreenId,
        key: String,
        error: Option<String>,
        /// The HTTP status of a stream the hub refused to open (404 — what it follows is gone).
        status: Option<u16>,
    },
    /// Global session changes (the sidebar list, statuses).
    Global(Value),
}

/// A typed message for a screen: the result of a job it started or a modal's answer.
pub struct Msg {
    /// The tab prefix of the caller (`Ctx::prefix`): a container routes the message by it.
    pub(crate) route: String,
    payload: Box<dyn Any + Send>,
}

impl Msg {
    pub fn new<M: Any + Send>(route: impl Into<String>, payload: M) -> Self {
        Self { route: route.into(), payload: Box::new(payload) }
    }

    /// The message as the screen's own type; `Err(self)` when it is another type (a part of
    /// the screen with messages of its own may take it then).
    pub fn take<M: Any>(self) -> Result<M, Msg> {
        let Msg { route, payload } = self;
        payload.downcast::<M>().map(|b| *b).map_err(|payload| Msg { route, payload })
    }
}

type MakeMsg = Rc<dyn Fn(Value) -> Box<dyn Any + Send>>;

/// Where a modal's answer goes.
#[derive(Clone)]
pub enum Reply {
    /// `Screen::on_task(key, Ok(answer))` (`Value::String` for inputs, `Value::Bool` for
    /// confirms, the chosen item's id for pickers; `Value::Null` when cancelled).
    Key(String),
    /// A typed message made from the answer, delivered to `Screen::on_msg`.
    Typed {
        make: MakeMsg,
        /// A live filter: every change is sent, and cancelling sends the starting text.
        live: bool,
        route: String,
    },
}

impl Reply {
    /// The text typed (inputs) or the id picked (pickers); `None` when cancelled.
    pub fn text<M: Any + Send>(wrap: impl Fn(Option<String>) -> M + 'static) -> Self {
        Self::typed(false, move |v| wrap(v.as_str().map(String::from)))
    }

    /// The answer of a confirm (`false` when cancelled).
    pub fn yes<M: Any + Send>(wrap: impl Fn(bool) -> M + 'static) -> Self {
        Self::typed(false, move |v| wrap(v.as_bool().unwrap_or(false)))
    }

    /// A live filter: the text after every change (the starting text again when cancelled).
    pub fn filter<M: Any + Send>(wrap: impl Fn(String) -> M + 'static) -> Self {
        Self::typed(true, move |v| wrap(v.as_str().unwrap_or_default().to_string()))
    }

    fn typed<M: Any + Send>(live: bool, f: impl Fn(Value) -> M + 'static) -> Self {
        Self::Typed { make: Rc::new(move |v| Box::new(f(v)) as Box<dyn Any + Send>), live, route: String::new() }
    }

    /// The keyed path's key (`None` for a typed reply).
    pub fn key(&self) -> Option<&str> {
        match self {
            Self::Key(k) => Some(k),
            Self::Typed { .. } => None,
        }
    }

    /// Changes are sent while typing (a live filter).
    pub fn is_live(&self) -> bool {
        match self {
            // the keyed path marks a live filter by its key
            Self::Key(key) => {
                let own = key.rsplit(':').next().unwrap_or(key);
                own == "filter" || own.ends_with("-filter")
            }
            Self::Typed { live, .. } => *live,
        }
    }

    /// The reply of a modal opened under the tab prefix `p`.
    fn routed(self, p: &str) -> Self {
        match self {
            Self::Key(k) => Self::Key(format!("{p}{k}")),
            Self::Typed { make, live, .. } => Self::Typed { make, live, route: p.to_string() },
        }
    }

    /// The typed message of an answer (`None` for the keyed path).
    pub fn msg(&self, answer: Value) -> Option<Msg> {
        match self {
            Self::Key(_) => None,
            Self::Typed { make, route, .. } => Some(Msg { route: route.clone(), payload: make(answer) }),
        }
    }
}

impl Default for Reply {
    fn default() -> Self {
        Self::Key(String::new())
    }
}

impl From<&str> for Reply {
    fn from(k: &str) -> Self {
        Self::Key(k.to_string())
    }
}

impl From<String> for Reply {
    fn from(k: String) -> Self {
        Self::Key(k)
    }
}

impl From<&String> for Reply {
    fn from(k: &String) -> Self {
        Self::Key(k.clone())
    }
}

impl PartialEq<str> for Reply {
    fn eq(&self, other: &str) -> bool {
        self.key() == Some(other)
    }
}

impl PartialEq<&str> for Reply {
    fn eq(&self, other: &&str) -> bool {
        self.key() == Some(*other)
    }
}

impl std::fmt::Debug for Reply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Key(k) => write!(f, "Key({k:?})"),
            Self::Typed { live, route, .. } => write!(f, "Typed {{ live: {live}, route: {route:?} }}"),
        }
    }
}

/// A modal the app shows over the screen; its answer goes back to the screen through `key`
/// (see [`Reply`]).
pub enum Modal {
    Input { title: String, value: String, key: Reply, secret: bool, multiline: bool },
    Confirm { title: String, message: String, key: Reply, danger: bool },
    Pick { title: String, items: Vec<(String, String)>, filter: String, selected: usize, key: Reply },
    Message { title: String, text: String },
}

/// Navigation and UI requests a screen makes.
pub enum Request {
    Go(Route),
    Back,
    Modal(Modal),
    /// Open a URL in the local browser (preview, provider links).
    OpenUrl(String),
    /// Leave this hub for a saved one (`None` — the connect screen, to add one).
    SwitchHub(Option<String>),
    /// End the session on the hub and show the sign-in screen.
    LogOut,
}

/// What a screen acts through.
pub struct Ctx {
    pub client: Client,
    pub(crate) tx: mpsc::UnboundedSender<AppEvent>,
    pub(crate) screen: ScreenId,
    pub(crate) requests: Vec<Request>,
    pub(crate) streams: HashMap<(ScreenId, String), JoinHandle<()>>,
    pub status: Option<(String, bool)>,
    /// Prepended to task / stream / modal keys while a container (project, group) calls one
    /// of its tabs, so answers find their way back to that tab. Screens never set it.
    pub(crate) prefix: String,
    /// Clickable regions of the frame being drawn (the last one on top wins).
    pub(crate) hits: std::cell::RefCell<Vec<(Rect, ScreenId, Hit)>>,
    /// The tab prefix while a tab draws (click ids are routed back like task keys).
    pub(crate) draw_prefix: std::cell::RefCell<String>,
    /// Hub-wide data the screens share (agents, settings), refreshed by the app.
    pub shared: Shared,
}

/// Data several screens need, loaded once and kept fresh by the app.
#[derive(Default, Clone)]
pub struct Shared {
    /// `GET /api/agents`.
    pub agents: Option<AgentsResponse>,
    /// `GET /api/settings`.
    pub settings: Value,
    /// Every active session (`GET /api/sessions?all=1`), kept live by the global stream.
    pub sessions: Vec<Value>,
    /// `GET /api/projects`.
    pub projects: Vec<Value>,
    /// `GET /api/groups`.
    pub groups: Vec<Value>,
    /// The hub URL (for links and the preview ports).
    pub base_url: String,
}

impl Shared {
    /// The agent new sessions get when none is chosen.
    pub fn default_kind(&self) -> String {
        self.agents.as_ref().map_or_else(|| "claude-code".to_string(), |a| a.default_kind.clone())
    }

    /// The registered agents, in the hub's order ([] until loaded).
    pub fn agent_list(&self) -> &[AgentInfo] {
        self.agents.as_ref().map_or(&[], |a| &a.agents)
    }
}

/// The pauses before a stream that ended is opened again: 1 s, 2 s, 4 s… up to 15 s, back to
/// 1 s once the stream works. A hub that is down or restarting is asked again at this pace.
#[derive(Debug, Default, Clone)]
pub struct Backoff {
    failures: u32,
}

impl Backoff {
    const MAX: std::time::Duration = std::time::Duration::from_secs(15);

    /// The pause before the next attempt (each one longer, up to the limit).
    pub fn next_delay(&mut self) -> std::time::Duration {
        let d = std::time::Duration::from_secs(1u64 << self.failures.min(4)).min(Self::MAX);
        self.failures = self.failures.saturating_add(1);
        d
    }

    /// The stream works again.
    pub fn reset(&mut self) {
        self.failures = 0;
    }
}

/// Was a stream refused for good — what it follows is gone (404) or not ours (403)? Opening
/// it again would only ask the same question forever.
pub fn refused_for_good(status: Option<u16>) -> bool {
    matches!(status, Some(403 | 404))
}

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

pub fn next_screen_id() -> ScreenId {
    NEXT_ID.fetch_add(1, Ordering::SeqCst)
}

impl Ctx {
    /// Run a job in the background; its output arrives in `Screen::on_msg` as a [`Msg`].
    pub fn spawn<M: Any + Send>(&self, fut: impl Future<Output = M> + Send + 'static) {
        let (tx, screen, route) = (self.tx.clone(), self.screen, self.prefix.clone());
        tokio::spawn(async move {
            let msg = Msg::new(route, fut.await);
            let _ = tx.send(AppEvent::Msg { screen, msg });
        });
    }

    /// Call the hub through a typed client method; `wrap` makes the screen's message of the
    /// result: `ctx.call(|c| async move { c.agents().await }, Task::Agents)`.
    pub fn call<R, M, Fut>(&self, f: impl FnOnce(Client) -> Fut, wrap: impl FnOnce(R) -> M + Send + 'static)
    where
        Fut: Future<Output = R> + Send + 'static,
        M: Any + Send,
    {
        let fut = f(self.client.clone());
        self.spawn(async move { wrap(fut.await) });
    }

    /// GET a path as an API type (or `Value`); `wrap` makes the screen's message of it.
    pub fn fetch<T, M>(&self, path: impl Into<String>, wrap: impl FnOnce(anyhow::Result<T>) -> M + Send + 'static)
    where
        T: DeserializeOwned + Send + 'static,
        M: Any + Send,
    {
        let path = path.into();
        self.call(move |c| async move { c.get::<T>(&path).await }, wrap);
    }

    /// A mutating request (JSON body; `Value::Null` sends `{}`); `wrap` makes the screen's
    /// message of the answer.
    pub fn request<M: Any + Send>(
        &self,
        method: hubness_client::Method,
        path: impl Into<String>,
        body: Value,
        wrap: impl FnOnce(anyhow::Result<Value>) -> M + Send + 'static,
    ) {
        let path = path.into();
        let body = if body.is_null() { serde_json::json!({}) } else { body };
        self.call(move |c| async move { c.send::<Value, _>(method, &path, &body).await }, wrap);
    }

    /// Run an API call in the background; the result arrives in `Screen::on_task(key, …)`.
    pub fn task<F>(&self, key: impl Into<String>, fut: F)
    where
        F: Future<Output = anyhow::Result<Value>> + Send + 'static,
    {
        let (tx, screen, key) = (self.tx.clone(), self.screen, format!("{}{}", self.prefix, key.into()));
        tokio::spawn(async move {
            let result = fut.await;
            let _ = tx.send(AppEvent::Task { screen, key, result });
        });
    }

    /// GET a path as JSON in the background.
    pub fn get(&self, key: impl Into<String>, path: impl Into<String>) {
        let (c, path) = (self.client.clone(), path.into());
        self.task(key, async move { c.get::<Value>(&path).await });
    }

    /// A mutating request in the background (JSON body; `Value::Null` sends `{}`).
    pub fn send(&self, key: impl Into<String>, method: hubness_client::Method, path: impl Into<String>, body: Value) {
        let (c, path) = (self.client.clone(), path.into());
        let body = if body.is_null() { serde_json::json!({}) } else { body };
        self.task(key, async move { c.send::<Value, _>(method, &path, &body).await });
    }

    /// Open (or replace) a live SSE stream; messages arrive in `Screen::on_stream(key, …)`,
    /// its end as `{ "type": "__ended", "error", "status" }` (`status`: the hub refused it).
    pub fn stream(&mut self, key: impl Into<String>, path: impl Into<String>) {
        self.stream_after(key, path, std::time::Duration::ZERO);
    }

    /// [`Ctx::stream`] opened after `delay`: a stream that ended is opened again with a pause
    /// (see [`Backoff`]), not in a loop that spins while the hub is away.
    pub fn stream_after(&mut self, key: impl Into<String>, path: impl Into<String>, delay: std::time::Duration) {
        let key = format!("{}{}", self.prefix, key.into());
        if let Some(h) = self.streams.remove(&(self.screen, key.clone())) {
            h.abort();
        }
        let (client, path) = (self.client.clone(), path.into());
        let (tx, screen, k) = (self.tx.clone(), self.screen, key.clone());
        let handle = tokio::spawn(async move {
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            let mut rx = client.stream::<Value>(&path);
            let mut error = None;
            let mut status = None;
            while let Some(m) = rx.recv().await {
                match m {
                    Ok(msg) => {
                        if tx.send(AppEvent::Stream { screen, key: k.clone(), msg }).is_err() {
                            return;
                        }
                    }
                    Err(e) => {
                        status = e.downcast_ref::<hubness_client::StreamRefused>().map(|r| r.0);
                        error = Some(e.to_string());
                        break;
                    }
                }
            }
            let _ = tx.send(AppEvent::StreamEnded { screen, key: k, error, status });
        });
        self.streams.insert((self.screen, key), handle);
    }

    pub fn close_stream(&mut self, key: &str) {
        if let Some(h) = self.streams.remove(&(self.screen, format!("{}{key}", self.prefix))) {
            h.abort();
        }
    }

    pub fn go(&mut self, route: Route) {
        self.requests.push(Request::Go(route));
    }

    pub fn back(&mut self) {
        self.requests.push(Request::Back);
    }

    pub fn modal(&mut self, m: Modal) {
        let p = self.prefix.as_str();
        let m = match m {
            Modal::Input { title, value, key, secret, multiline } => Modal::Input { title, value, key: key.routed(p), secret, multiline },
            Modal::Confirm { title, message, key, danger } => Modal::Confirm { title, message, key: key.routed(p), danger },
            Modal::Pick { title, items, filter, selected, key } => Modal::Pick { title, items, filter, selected, key: key.routed(p) },
            other => other,
        };
        self.requests.push(Request::Modal(m));
    }

    /// Ask for multi-line text (Enter saves, Alt+Enter newline); the answer comes to `key`
    /// (keyed: `on_task(key, Ok(String | Null))`; typed: [`Reply::text`]).
    pub fn prompt_multiline(&mut self, key: impl Into<Reply>, title: impl Into<String>, value: impl Into<String>) {
        self.modal(Modal::Input { title: title.into(), value: value.into(), key: key.into(), secret: false, multiline: true });
    }

    /// Ask for a secret (shown as dots).
    pub fn prompt_secret(&mut self, key: impl Into<Reply>, title: impl Into<String>) {
        self.modal(Modal::Input { title: title.into(), value: String::new(), key: key.into(), secret: true, multiline: false });
    }

    /// Show a read-only message (closed with Enter / Esc).
    pub fn message(&mut self, title: impl Into<String>, text: impl Into<String>) {
        self.modal(Modal::Message { title: title.into(), text: text.into() });
    }

    /// Ask for a line of text; the answer comes to `key` (keyed: `on_task(key, Ok(String |
    /// Null))`; typed: [`Reply::text`], or [`Reply::filter`] for a live filter).
    pub fn prompt(&mut self, key: impl Into<Reply>, title: impl Into<String>, value: impl Into<String>) {
        self.modal(Modal::Input { title: title.into(), value: value.into(), key: key.into(), secret: false, multiline: false });
    }

    /// Ask yes/no; the answer comes to `key` (keyed: `on_task(key, Ok(Bool))`; typed:
    /// [`Reply::yes`]).
    pub fn confirm(&mut self, key: impl Into<Reply>, title: impl Into<String>, message: impl Into<String>, danger: bool) {
        self.modal(Modal::Confirm { title: title.into(), message: message.into(), key: key.into(), danger });
    }

    /// Pick one of `items` (id, label); the id comes to `key` (keyed: `on_task(key,
    /// Ok(String | Null))`; typed: [`Reply::text`]).
    pub fn pick(&mut self, key: impl Into<Reply>, title: impl Into<String>, items: Vec<(String, String)>) {
        self.modal(Modal::Pick { title: title.into(), items, filter: String::new(), selected: 0, key: key.into() });
    }

    /// Make `area` clickable while drawing (cleared every frame).
    pub fn click(&self, area: Rect, hit: Hit) {
        let hit = match hit {
            Hit::Click(id) => Hit::Click(format!("{}{id}", self.draw_prefix.borrow())),
            other => other,
        };
        self.hits.borrow_mut().push((area, self.screen, hit));
    }

    /// Rows of a list drawn in `inner` (one line each, scrolled by `offset`): a click on row `i`
    /// reaches `on_click("<id>:<index>")`.
    pub fn click_rows(&self, id: &str, inner: Rect, offset: usize, count: usize) {
        for row in 0..(inner.height as usize).min(count.saturating_sub(offset)) {
            let r = Rect { x: inner.x, y: inner.y + row as u16, width: inner.width, height: 1 };
            self.click(r, Hit::Click(format!("{id}:{}", offset + row)));
        }
    }

    /// Leave this hub for a saved one (`None` — the connect screen, to add one).
    pub fn switch_hub(&mut self, url: Option<String>) {
        self.requests.push(Request::SwitchHub(url));
    }

    /// Log out of the hub (the app shows the sign-in screen).
    pub fn log_out(&mut self) {
        self.requests.push(Request::LogOut);
    }

    pub fn open_url(&mut self, url: impl Into<String>) {
        self.requests.push(Request::OpenUrl(url.into()));
    }

    pub fn info(&mut self, msg: impl Into<String>) {
        self.status = Some((msg.into(), false));
    }

    pub fn error(&mut self, msg: impl std::fmt::Display) {
        self.status = Some((msg.to_string(), true));
    }

    /// Report a failed task in the status line; `Some(value)` when it succeeded.
    pub fn ok<T>(&mut self, result: anyhow::Result<T>) -> Option<T> {
        match result {
            Ok(v) => Some(v),
            Err(e) => {
                self.error(e);
                None
            }
        }
    }

    /// Like [`Ctx::ok`], read as an API type (`hubness_core`); a body of another shape is
    /// reported too.
    pub fn parse<T: DeserializeOwned>(&mut self, result: anyhow::Result<Value>) -> Option<T> {
        match decode(result) {
            Ok(v) => Some(v),
            Err(e) => {
                self.error(e);
                None
            }
        }
    }
}

/// A task result as an API type (`hubness_core`).
pub fn decode<T: DeserializeOwned>(result: anyhow::Result<Value>) -> anyhow::Result<T> {
    serde_json::from_value(result?).map_err(|e| anyhow::anyhow!("unexpected response: {e}"))
}

/// The title and reply of the last modal asked through `ctx` (for unit tests).
#[cfg(test)]
pub(crate) fn last_modal(ctx: &Ctx) -> Option<(String, Reply)> {
    ctx.requests.iter().rev().find_map(|r| match r {
        Request::Modal(Modal::Input { title, key, .. } | Modal::Confirm { title, key, .. } | Modal::Pick { title, key, .. }) => {
            Some((title.clone(), key.clone()))
        }
        _ => None,
    })
}

/// A context for unit tests: no hub behind it (requests fail in the background) and nobody
/// reading the events.
#[cfg(test)]
pub(crate) fn test_ctx() -> Ctx {
    let (tx, _rx) = mpsc::unbounded_channel();
    Ctx {
        client: Client::new("http://127.0.0.1:1", None).expect("a client"),
        tx,
        screen: 1,
        requests: vec![],
        streams: HashMap::new(),
        status: None,
        prefix: String::new(),
        hits: Default::default(),
        draw_prefix: Default::default(),
        shared: Shared::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, PartialEq)]
    enum Task {
        Named(Option<String>),
        Sure(bool),
        Filter(String),
    }

    #[test]
    fn a_message_comes_back_as_its_own_type() {
        let msg = Msg::new("tab1:", Task::Sure(true));
        let msg = msg.take::<u32>().expect_err("not a u32");
        assert_eq!(msg.route, "tab1:", "a refused message keeps its route");
        assert_eq!(msg.take::<Task>().ok(), Some(Task::Sure(true)));
    }

    #[test]
    fn typed_replies_read_the_modal_answer() {
        let take = |r: &Reply, v: Value| r.msg(v).expect("typed").take::<Task>().ok();
        let text = Reply::text(Task::Named);
        assert_eq!(take(&text, Value::String("x".into())), Some(Task::Named(Some("x".into()))));
        assert_eq!(take(&text, Value::Null), Some(Task::Named(None)), "cancelled");
        let yes = Reply::yes(Task::Sure);
        assert_eq!(take(&yes, Value::Bool(true)), Some(Task::Sure(true)));
        assert_eq!(take(&yes, Value::Null), Some(Task::Sure(false)));
        let filter = Reply::filter(Task::Filter);
        assert!(filter.is_live() && !text.is_live() && !yes.is_live());
        assert_eq!(take(&filter, Value::String("ab".into())), Some(Task::Filter("ab".into())));
        // the tab prefix becomes the message's route; the keyed path gets it in the key
        let routed = text.routed("tab3:");
        assert_eq!(routed.msg(Value::Null).expect("typed").route, "tab3:");
        let keyed = Reply::from("rename").routed("tab3:");
        assert!(keyed.msg(Value::Null).is_none());
        assert!(keyed == "tab3:rename");
        assert!(Reply::from("tab0:import-filter").is_live());
    }

    #[test]
    fn reconnects_wait_longer_each_time() {
        let mut b = Backoff::default();
        let secs: Vec<u64> = (0..7).map(|_| b.next_delay().as_secs()).collect();
        assert_eq!(secs, [1, 2, 4, 8, 15, 15, 15]);
        b.reset();
        assert_eq!(b.next_delay().as_secs(), 1);
        assert!(refused_for_good(Some(404)) && refused_for_good(Some(403)));
        assert!(!refused_for_good(None) && !refused_for_good(Some(502)) && !refused_for_good(Some(401)));
    }

    #[tokio::test]
    async fn a_stream_that_cant_be_opened_ends_with_its_error_after_the_delay() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut ctx = test_ctx();
        ctx.tx = tx;
        ctx.screen = 3;
        let started = std::time::Instant::now();
        ctx.stream_after("live", "/sessions/x/stream", std::time::Duration::from_millis(150));
        let Some(AppEvent::StreamEnded { screen, key, error, status }) = rx.recv().await else { panic!("the end of the stream") };
        assert!(started.elapsed() >= std::time::Duration::from_millis(150), "not before the delay");
        assert_eq!((screen, key.as_str(), status), (3, "live", None), "nothing answers there: no status");
        assert!(error.is_some());
    }

    #[tokio::test]
    async fn spawned_jobs_arrive_as_messages_of_their_screen() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut ctx = test_ctx();
        ctx.tx = tx;
        ctx.screen = 5;
        ctx.prefix = "tab2:".into();
        ctx.spawn(async { Task::Sure(true) });
        let Some(AppEvent::Msg { screen, msg }) = rx.recv().await else { panic!("a message") };
        assert_eq!((screen, msg.route.as_str()), (5, "tab2:"));
        assert_eq!(msg.take::<Task>().ok(), Some(Task::Sure(true)));
    }
}
