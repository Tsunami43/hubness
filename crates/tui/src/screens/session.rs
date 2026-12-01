//! A session (the web app's SessionView): the live feed, the message box with attachments,
//! approvals (incl. AskUserQuestion), model / permission mode, the pane next to the chat,
//! stop, rename, archive and moving an Inbox chat into a project.

use std::collections::HashMap;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use hubness_client::Method;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use serde_json::{Value, json};

use super::feed::{Detail, event_lines};
use crate::core::{Action, Backoff, Ctx, Handled, Msg, Reply, Route, Screen, refused_for_good};
use crate::ui::input::{InputEvent, TextInput};
use crate::ui::{Theme, block, code, markdown, tail_range, wrap};

pub const MODES: &[(&str, &str)] = &[
    ("ask", "Ask — edits and commands need approval"),
    ("acceptEdits", "Accept edits — commands still ask"),
    ("bypass", "Bypass — never ask"),
    ("plan", "Plan — read only"),
];

#[derive(PartialEq, Eq, Clone, Copy)]
enum Focus {
    Composer,
    Feed,
}

pub struct SessionView {
    id: String,
    session: Value,
    events: Vec<Value>,
    pane: Value,
    /// The pane's content (file or diff), loaded on demand.
    pane_body: Option<Vec<Line<'static>>>,
    show_pane: bool,
    composer: TextInput,
    attachments: Vec<Value>,
    focus: Focus,
    scroll: usize,
    detail: Detail,
    suggestion: Value,
    /// AskUserQuestion answers being collected: (request id, questions, answers so far).
    asking: Option<(String, Vec<Value>, serde_json::Map<String, Value>)>,
    /// A hub change whose card asks values: its request id, the fields and the values so far.
    filling: Option<(String, Vec<Value>, serde_json::Map<String, Value>)>,
    loaded: bool,
    /// Rendered (markdown, highlighted) and wrapped lines per event uid, so a frame only
    /// renders events that changed. Valid for `feed_key`.
    feed_cache: HashMap<String, Vec<Line<'static>>>,
    feed_key: Option<(Detail, u16, Theme)>,
    /// The pause before the live stream is opened again.
    retry: Backoff,
    /// The hub refused the live stream for good (the session is deleted): why. Nothing is
    /// asked again.
    gone: Option<String>,
}

/// What comes back to the session view, by job.
/// A hub change that is asked every time, never remembered: its card asks values (fields), or
/// the hub marked it `once` (it changes what every agent reads or may do).
fn hub_has_fields(p: &Value) -> bool {
    p["hub"]["fields"].as_array().is_some_and(|f| !f.is_empty()) || p["hub"]["once"] == true
}

enum Task {
    Suggestion(anyhow::Result<Value>),
    /// A path typed to attach.
    AttachPath(Option<String>),
    Attached(anyhow::Result<Value>),
    Models(anyhow::Result<hubness_core::AgentModelsResponse>),
    Model(Option<String>),
    Mode(Option<String>),
    Rename(Option<String>),
    /// An option picked for the question being asked (`__other` — type one).
    Answer(Option<String>),
    AnswerText(Option<String>),
    /// Why the pending request is denied (typed after `N`).
    DenyReason(Option<String>),
    /// A value typed for a field of a hub change's card.
    Field(Option<String>),
    /// The project name to move the chat into.
    Convert(Option<String>),
    Converted(anyhow::Result<Value>),
    ConfirmDelete(bool),
    Deleted(anyhow::Result<Value>),
    /// The side pane's file or diff.
    Pane {
        diff: bool,
        result: anyhow::Result<Value>,
    },
    /// A request whose answer only matters when it fails; `Some(text)` is shown when it works.
    Done(Option<&'static str>, anyhow::Result<Value>),
}

fn done(what: Option<&'static str>) -> impl FnOnce(anyhow::Result<Value>) -> Task + Send + 'static {
    move |r| Task::Done(what, r)
}

impl SessionView {
    pub fn new(id: &str) -> Self {
        Self {
            id: id.to_string(),
            session: Value::Null,
            events: vec![],
            pane: Value::Null,
            pane_body: None,
            show_pane: false,
            composer: TextInput::multiline(),
            attachments: vec![],
            // NORMAL first, like Vim: i (or a, o, Enter) starts typing
            focus: Focus::Feed,
            scroll: 0,
            detail: Detail::Compact,
            suggestion: Value::Null,
            asking: None,
            filling: None,
            loaded: false,
            feed_cache: HashMap::new(),
            feed_key: None,
            retry: Backoff::default(),
            gone: None,
        }
    }

    fn path(&self, rest: &str) -> String {
        format!("/sessions/{}{rest}", self.id)
    }

    fn pending(&self) -> Option<&Value> {
        self.events.iter().rev().find(|e| e["kind"] == "approval" && e["status"] == "pending")
    }

    fn upsert(&mut self, ev: Value) {
        self.feed_cache.remove(&event_key(&ev, self.events.len()));
        match self.events.iter_mut().find(|e| e["uid"] == ev["uid"]) {
            Some(e) => *e = ev,
            None => self.events.push(ev),
        }
        self.events.sort_by_key(|e| e["seq"].as_i64().unwrap_or(0));
    }

    fn send(&mut self, ctx: &mut Ctx) {
        let text = self.composer.value();
        if text.trim().is_empty() && self.attachments.is_empty() {
            return;
        }
        let files: Vec<Value> = self.attachments.iter().map(|a| json!({ "id": a["id"], "name": a["name"], "mime": a["mime"] })).collect();
        ctx.request(Method::POST, self.path("/messages"), json!({ "text": text, "attachments": files }), done(None));
        self.composer.clear();
        self.attachments.clear();
        self.scroll = 0;
    }

    fn decide(&mut self, allow: bool, ctx: &mut Ctx) {
        let Some(p) = self.pending().cloned() else {
            ctx.info("nothing to approve");
            return;
        };
        let rid = p["requestId"].as_str().unwrap_or_default().to_string();
        if allow && let Some(qs) = p["questions"].as_array().filter(|q| !q.is_empty()) {
            // AskUserQuestion: pick an option for each question, then allow with the answers
            self.asking = Some((rid, qs.clone(), serde_json::Map::new()));
            self.ask_next(ctx);
            return;
        }
        if allow && let Some(fields) = p["hub"]["fields"].as_array().filter(|f| !f.is_empty()) {
            // a hub change whose card asks values (a token): each is typed, then allowed with them
            self.filling = Some((rid, fields.clone(), serde_json::Map::new()));
            self.fill_next(None, ctx);
            return;
        }
        // a hub change goes back to the agent as "declined", with no made-up reason
        let body = match (allow, p["hub"].is_object()) {
            (true, _) => json!({ "decision": "allow" }),
            (false, true) => json!({ "decision": "deny" }),
            (false, false) => json!({ "decision": "deny", "reason": "The user denied this action" }),
        };
        ctx.request(Method::POST, self.path(&format!("/approvals/{rid}")), body, done(None));
    }

    /// Ask the next field of a hub change's card (`again`: the field left empty was required),
    /// or send the answer with the values once every field is asked.
    fn fill_next(&mut self, again: Option<&str>, ctx: &mut Ctx) {
        let Some((rid, fields, values)) = &self.filling else { return };
        let Some(f) = fields.get(values.len()) else {
            let body = json!({ "decision": "allow", "values": values });
            let rid = rid.clone();
            self.filling = None;
            ctx.request(Method::POST, self.path(&format!("/approvals/{rid}")), body, done(None));
            return;
        };
        let name = f["name"].as_str().unwrap_or_default();
        let desc = f["description"].as_str().filter(|d| !d.is_empty()).map(|d| format!(" — {d}")).unwrap_or_default();
        let required = if f["required"] == true { " (required)" } else { " (optional)" };
        let title = match again {
            Some(n) => format!("{n} is required{desc}"),
            None => format!("{name}{required}{desc}"),
        };
        if f["secret"] == true {
            ctx.prompt_secret(Reply::text(Task::Field), title);
        } else {
            ctx.prompt(Reply::text(Task::Field), title, f["value"].as_str().unwrap_or_default());
        }
    }

    /// The value typed for the field asked: kept (a required one left empty is asked again);
    /// cancelled — nothing is answered, the card still waits.
    fn on_field(&mut self, text: Option<String>, ctx: &mut Ctx) {
        let Some(text) = text else {
            self.filling = None;
            return;
        };
        let Some((_, fields, values)) = &mut self.filling else { return };
        let Some(f) = fields.get(values.len()).cloned() else { return };
        let name = f["name"].as_str().unwrap_or_default().to_string();
        if text.trim().is_empty() && f["required"] == true {
            return self.fill_next(Some(&name), ctx);
        }
        values.insert(name, json!(text.trim()));
        self.fill_next(None, ctx);
    }

    /// A hub change: allow it and the same kind for the rest of the session (not for a card
    /// that asks values: those are always typed).
    fn allow_for_session(&mut self, ctx: &mut Ctx) {
        let Some(p) = self.pending().filter(|p| p["hub"].is_object() && !hub_has_fields(p)).cloned() else { return };
        let rid = p["requestId"].as_str().unwrap_or_default();
        ctx.request(Method::POST, self.path(&format!("/approvals/{rid}")), json!({ "decision": "allow", "remember": true }), done(None));
    }

    /// Deny the pending request with a reason (the agent reads it).
    fn deny_with_reason(&mut self, reason: Option<String>, ctx: &mut Ctx) {
        let (Some(reason), Some(p)) = (reason, self.pending().cloned()) else { return };
        let rid = p["requestId"].as_str().unwrap_or_default();
        ctx.request(
            Method::POST,
            self.path(&format!("/approvals/{rid}")),
            json!({ "decision": "deny", "reason": reason.trim() }),
            done(None),
        );
    }

    fn ask_next(&mut self, ctx: &mut Ctx) {
        let Some((rid, qs, answers)) = &self.asking else { return };
        if let Some(q) = qs.get(answers.len()) {
            let mut items: Vec<(String, String)> = q["options"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|o| {
                    let label = o["label"].as_str().unwrap_or_default().to_string();
                    let desc = o["description"].as_str().map(|d| format!(" — {d}")).unwrap_or_default();
                    (label.clone(), format!("{label}{desc}"))
                })
                .collect();
            items.push(("__other".into(), "Other (type an answer)…".into()));
            ctx.pick(Reply::text(Task::Answer), q["question"].as_str().unwrap_or("Question"), items);
        } else {
            let body = json!({ "decision": "allow", "answers": answers });
            let rid = rid.clone();
            self.asking = None;
            ctx.request(Method::POST, self.path(&format!("/approvals/{rid}")), body, done(None));
        }
    }

    /// The option picked for the question being asked: the next question, or type one.
    fn on_answer(&mut self, answer: Option<String>, ctx: &mut Ctx) {
        match answer.as_deref() {
            None => self.asking = None,
            Some("__other") => {
                let q = self
                    .asking
                    .as_ref()
                    .and_then(|(_, qs, a)| qs.get(a.len()))
                    .and_then(|q| q["question"].as_str())
                    .unwrap_or("Answer")
                    .to_string();
                ctx.prompt(Reply::text(Task::AnswerText), q, "");
            }
            Some(_) => self.answered(answer, ctx),
        }
    }

    /// An answer to the question being asked (`None` — cancelled: stop asking).
    fn answered(&mut self, answer: Option<String>, ctx: &mut Ctx) {
        let Some(answer) = answer else {
            self.asking = None;
            return;
        };
        if let Some((_, qs, answers)) = &mut self.asking
            && let Some(q) = qs.get(answers.len()).and_then(|q| q["question"].as_str())
        {
            answers.insert(q.to_string(), json!(answer));
        }
        self.ask_next(ctx);
    }

    fn load_pane(&mut self, ctx: &mut Ctx) {
        self.pane_body = None;
        let target = self.pane["target"].as_str().unwrap_or_default().to_string();
        let q = enc(&target);
        match self.pane["kind"].as_str() {
            Some("file") => ctx.fetch(self.path(&format!("/file?path={q}")), |result| Task::Pane { diff: false, result }),
            Some("diff") => ctx.fetch(self.path(&format!("/diff?path={q}")), |result| Task::Pane { diff: true, result }),
            _ => {}
        }
    }

    fn attach(&mut self, path: &str, ctx: &mut Ctx) {
        let path = expand(path.trim());
        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(e) => return ctx.error(format!("{path}: {e}")),
        };
        let name = std::path::Path::new(&path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "file".into());
        let mime = mime_of(&name).to_string();
        let id = self.id.clone();
        ctx.info(format!("uploading {name}…"));
        ctx.call(move |c| async move { c.upload(&id, &name, &mime, bytes).await }, Task::Attached);
    }

    fn header(&self) -> Line<'static> {
        let t = Theme::get();
        let s = &self.session;
        let (mark, color) = t.status(s["status"].as_str().unwrap_or("idle"));
        let agent = &s["agent"];
        let model = agent["model"].as_str().unwrap_or("default model");
        let mode = agent["permissionMode"].as_str().unwrap_or("ask");
        Line::from(vec![
            Span::styled(format!(" {mark} "), Style::default().fg(color)),
            Span::styled(s["title"].as_str().unwrap_or("…").to_string(), t.bold()),
            Span::styled(format!("   {} · {model} · {mode}", agent["kind"].as_str().unwrap_or_default()), t.muted_style()),
            Span::styled(if s["archivedAt"].is_null() { String::new() } else { "  · archived".into() }, Style::default().fg(t.warn)),
        ])
    }
}

/// `encodeURIComponent` for query values.
pub fn enc(s: &str) -> String {
    s.bytes()
        .map(|b| if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") })
        .collect()
}

fn expand(p: &str) -> String {
    match p.strip_prefix("~/") {
        Some(rest) => format!("{}/{rest}", std::env::var("HOME").unwrap_or_default()),
        None => p.to_string(),
    }
}

fn mime_of(name: &str) -> &'static str {
    match name.rsplit('.').next().map(|e| e.to_ascii_lowercase()).as_deref() {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("pdf") => "application/pdf",
        Some("txt" | "log") => "text/plain",
        Some("md") => "text/markdown",
        Some("json") => "application/json",
        Some("zip") => "application/zip",
        _ => "application/octet-stream",
    }
}

impl Screen for SessionView {
    fn title(&self) -> String {
        self.session["title"].as_str().unwrap_or("Session").to_string()
    }

    fn on_show(&mut self, ctx: &mut Ctx) {
        if !self.loaded {
            ctx.stream("live", self.path("/stream"));
            self.loaded = true;
        }
        ctx.fetch(self.path("/project-suggestion"), Task::Suggestion);
    }

    fn captures_text(&self) -> bool {
        self.focus == Focus::Composer
    }

    fn actions(&self) -> Vec<Action> {
        let mut a = vec![];
        if let Some(p) = self.pending() {
            a.push(Action::new("y", "Allow / answer"));
            if p["hub"].is_object() && !hub_has_fields(p) {
                a.push(Action::new("Y", "Allow this hub change to the same thing for the rest of the session"));
            }
            a.push(Action::new("n", "Deny"));
            a.push(Action::new("N", "Deny with a reason"));
        }
        if self.session["status"] == "running" || self.session["status"] == "waiting" {
            a.push(Action::new("s", "Stop the agent"));
        }
        a.extend([
            Action::new("i", "Write a message"),
            Action::new("f", "Attach a file"),
            Action::new("m", "Model"),
            Action::new("o", "Permission mode"),
            Action::new("d", if self.detail == Detail::Full { "Compact feed" } else { "Full tool output" }),
            Action::new("r", "Rename"),
        ]);
        if !self.pane.is_null() {
            a.push(Action::new("p", if self.show_pane { "Hide the pane" } else { "Show the pane" }));
            if self.pane["kind"] == "url" {
                a.push(Action::new("O", "Open the pane URL in a browser"));
            }
        }
        if self.session["archivedAt"].is_null() {
            a.push(Action::new("a", "Archive"));
        } else {
            a.push(Action::new("a", "Restore from archive"));
        }
        if self.suggestion["suggest"] == true {
            a.push(Action::new("P", "Move to a project"));
        }
        a.push(Action::new("x", "Delete for good"));
        a
    }

    fn on_action(&mut self, key: &str, ctx: &mut Ctx) {
        let kind = self.session["agent"]["kind"].as_str().unwrap_or("claude-code").to_string();
        match key {
            "y" => self.decide(true, ctx),
            "Y" => self.allow_for_session(ctx),
            "n" => self.decide(false, ctx),
            "N" if self.pending().is_some() => ctx.prompt(Reply::text(Task::DenyReason), "Why not / what to do instead", ""),
            "s" => ctx.request(Method::POST, self.path("/stop"), Value::Null, done(None)),
            "i" => self.focus = Focus::Composer,
            "f" => ctx.prompt(Reply::text(Task::AttachPath), "Attach a local file (path)", ""),
            "m" => ctx.call(move |c| async move { c.agent_models(&kind).await }, Task::Models),
            "o" => {
                ctx.pick(Reply::text(Task::Mode), "Permission mode", MODES.iter().map(|(id, l)| (id.to_string(), l.to_string())).collect())
            }
            "d" => self.detail = if self.detail == Detail::Full { Detail::Compact } else { Detail::Full },
            "r" => ctx.prompt(Reply::text(Task::Rename), "Rename the session", self.session["title"].as_str().unwrap_or_default()),
            "p" => {
                self.show_pane = !self.show_pane;
                if self.show_pane {
                    self.load_pane(ctx);
                }
            }
            "O" => {
                if let Some(u) = self.pane["target"].as_str() {
                    ctx.open_url(u.to_string());
                }
            }
            "a" if self.session["archivedAt"].is_null() => {
                ctx.request(Method::POST, self.path("/archive"), Value::Null, done(Some("archived")))
            }
            "a" => ctx.request(Method::POST, self.path("/restore"), Value::Null, done(Some("restored"))),
            "P" => ctx.prompt(Reply::text(Task::Convert), "Project name", self.suggestion["name"].as_str().unwrap_or_default()),
            "x" => ctx.confirm(
                Reply::yes(Task::ConfirmDelete),
                "Delete the session",
                "Delete this session for good? The conversation can’t be restored.",
                true,
            ),
            _ => {}
        }
    }

    fn on_key(&mut self, k: KeyEvent, ctx: &mut Ctx) -> Handled {
        if self.focus == Focus::Composer {
            // approvals stay one key away while typing
            if k.modifiers.contains(KeyModifiers::CONTROL) {
                match k.code {
                    KeyCode::Char('y') => {
                        self.decide(true, ctx);
                        return Handled::Yes;
                    }
                    KeyCode::Char('n') => {
                        self.decide(false, ctx);
                        return Handled::Yes;
                    }
                    KeyCode::Char('s') => {
                        ctx.request(Method::POST, self.path("/stop"), Value::Null, done(None));
                        return Handled::Yes;
                    }
                    _ => {}
                }
            }
            return match self.composer.on_key(k) {
                InputEvent::Submit => {
                    self.send(ctx);
                    Handled::Yes
                }
                InputEvent::Cancel => {
                    self.focus = Focus::Feed;
                    Handled::Yes
                }
                InputEvent::Changed => Handled::Yes,
                InputEvent::Ignored => match k.code {
                    KeyCode::PageUp => {
                        self.scroll += 10;
                        Handled::Yes
                    }
                    KeyCode::PageDown => {
                        self.scroll = self.scroll.saturating_sub(10);
                        Handled::Yes
                    }
                    _ => Handled::No,
                },
            };
        }
        match k.code {
            KeyCode::Enter if self.pending().is_some() => self.decide(true, ctx),
            KeyCode::Enter | KeyCode::Tab => self.focus = Focus::Composer,
            KeyCode::Up | KeyCode::Char('k') => self.scroll += 1,
            KeyCode::Down | KeyCode::Char('j') => self.scroll = self.scroll.saturating_sub(1),
            KeyCode::PageUp => self.scroll += 10,
            KeyCode::PageDown => self.scroll = self.scroll.saturating_sub(10),
            KeyCode::Home => self.scroll = usize::MAX / 2,
            KeyCode::End => self.scroll = 0,
            _ => return Handled::No,
        }
        Handled::Yes
    }

    fn on_paste(&mut self, text: &str, _ctx: &mut Ctx) {
        self.focus = Focus::Composer;
        self.composer.paste(text);
    }

    fn on_stream(&mut self, _key: &str, msg: Value, ctx: &mut Ctx) {
        match msg["type"].as_str() {
            Some("snapshot") => {
                self.retry.reset();
                self.session = msg["session"].clone();
                self.events = msg["events"].as_array().cloned().unwrap_or_default();
                self.feed_cache.clear();
                self.pane = msg["pane"].clone();
            }
            Some("event") => self.upsert(msg["event"].clone()),
            Some("session") => self.session = msg["session"].clone(),
            Some("pane") => {
                self.pane = msg["pane"].clone();
                self.show_pane = !self.pane.is_null();
                if self.show_pane {
                    self.load_pane(ctx);
                }
            }
            Some("__ended") => {
                let status = msg["status"].as_u64().map(|s| s as u16);
                if refused_for_good(status) {
                    // the session is gone (deleted elsewhere): asking again would never end
                    let why = msg["error"].as_str().unwrap_or("the hub refused the stream");
                    let text = format!("This session is no longer on the hub ({why}): the feed is not live");
                    ctx.error(text.clone());
                    self.gone = Some(text);
                } else {
                    // the hub restarted or the network dropped: reconnect after a pause that
                    // grows while it stays away (the snapshot heals the feed)
                    let delay = self.retry.next_delay();
                    ctx.stream_after("live", self.path("/stream"), delay);
                }
            }
            _ => {}
        }
    }

    fn on_msg(&mut self, msg: Msg, ctx: &mut Ctx) {
        let Ok(task) = msg.take::<Task>() else { return };
        let patch = |ctx: &mut Ctx, body: Value| ctx.request(Method::PATCH, self.path(""), body, done(None));
        match task {
            Task::Suggestion(result) => {
                if let Some(v) = ctx.ok(result) {
                    self.suggestion = v;
                }
            }
            Task::AttachPath(path) => {
                if let Some(p) = path.filter(|p| !p.trim().is_empty()) {
                    self.attach(&p, ctx);
                }
            }
            Task::Attached(result) => {
                let Some(v) = ctx.ok(result) else { return };
                ctx.info(format!("attached {}", v["name"].as_str().unwrap_or_default()));
                self.attachments.push(v);
                self.focus = Focus::Composer;
            }
            Task::Models(result) => {
                if let Some(m) = ctx.ok(result) {
                    ctx.pick(Reply::text(Task::Model), "Model", super::composer::model_items(&m, true));
                }
            }
            Task::Model(Some(m)) => patch(ctx, json!({ "agent": { "model": m } })),
            Task::Mode(Some(m)) => patch(ctx, json!({ "agent": { "permissionMode": m } })),
            Task::Rename(Some(t)) if !t.trim().is_empty() => patch(ctx, json!({ "title": t })),
            Task::Model(None) | Task::Mode(None) | Task::Rename(_) => {}
            Task::Answer(answer) => self.on_answer(answer, ctx),
            Task::AnswerText(text) => self.answered(text, ctx),
            Task::DenyReason(reason) => self.deny_with_reason(reason, ctx),
            Task::Field(text) => self.on_field(text, ctx),
            Task::Convert(name) => {
                if let Some(name) = name {
                    ctx.request(Method::POST, self.path("/convert"), json!({ "name": name }), Task::Converted);
                }
            }
            Task::Converted(result) => {
                let Some(v) = ctx.ok(result) else { return };
                let project = v["project"]["id"].as_str().unwrap_or_default().to_string();
                ctx.info(format!("moved to {}", v["project"]["path"].as_str().unwrap_or_default()));
                ctx.go(Route::ProjectSession { project, session: self.id.clone() });
            }
            Task::ConfirmDelete(yes) => {
                if yes {
                    ctx.request(Method::DELETE, self.path(""), Value::Null, Task::Deleted);
                }
            }
            Task::Deleted(result) => {
                if ctx.ok(result).is_some() {
                    // deleted here: its stream ending is no news
                    ctx.close_stream("live");
                    ctx.go(Route::Home);
                }
            }
            Task::Pane { diff, result } => {
                let Some(v) = ctx.ok(result) else { return };
                self.pane_body = Some(if diff {
                    code::diff(v["diff"].as_str().unwrap_or_default())
                } else if v["binary"] == true {
                    vec![Line::raw("(binary file)")]
                } else {
                    code::highlight(v["content"].as_str().unwrap_or_default(), v["path"].as_str().unwrap_or_default())
                });
            }
            Task::Done(what, result) => {
                if ctx.ok(result).is_some()
                    && let Some(what) = what
                {
                    ctx.info(what);
                }
            }
        }
    }

    fn draw(&mut self, f: &mut Frame, area: Rect, _ctx: &Ctx) {
        let t = Theme::get();
        let attach_h = if self.attachments.is_empty() { 0 } else { 1 };
        let comp_h = (self.composer.height(area.width.saturating_sub(4)) + 2).clamp(3, 10);
        let [head, body, chips, composer] =
            Layout::vertical([Constraint::Length(1), Constraint::Min(3), Constraint::Length(attach_h), Constraint::Length(comp_h)])
                .areas(area);
        f.render_widget(Paragraph::new(self.header()), head);

        let (feed_area, pane_area) = if self.show_pane && !self.pane.is_null() && body.width > 80 {
            let [a, b] = Layout::horizontal([Constraint::Percentage(55), Constraint::Percentage(45)]).areas(body);
            (a, Some(b))
        } else {
            (body, None)
        };
        let fb = block(
            if self.focus == Focus::Feed { "feed — j/k scroll · Enter reply · y/n approve" } else { "feed" },
            self.focus == Focus::Feed,
        );
        let inner = fb.inner(feed_area);
        let width = inner.width as usize;
        let key = (self.detail, inner.width, t);
        if self.feed_key != Some(key) {
            self.feed_cache.clear();
            self.feed_key = Some(key);
        }
        for (i, e) in self.events.iter().enumerate() {
            self.feed_cache
                .entry(event_key(e, i))
                .or_insert_with(|| event_lines(e, self.detail).into_iter().flat_map(|l| wrap(l, width)).collect());
        }
        let mut lines: Vec<Line> = vec![];
        if let Some(gone) = &self.gone {
            lines.push(Line::styled(gone.clone(), Style::default().fg(t.danger)));
        } else if self.events.is_empty() {
            lines.push(Line::styled(
                if self.session.is_null() { "Loading…" } else { "No messages yet — write one below." },
                t.muted_style(),
            ));
        }
        if self.suggestion["suggest"] == true && self.session["projectId"].is_null() {
            lines.push(Line::raw(""));
            lines.push(Line::styled(
                format!(
                    "  This chat has code ({}). Press P (in the feed) to move it to a project.",
                    self.suggestion["reason"].as_str().unwrap_or_default()
                ),
                t.accent_style(),
            ));
        }
        let extra: Vec<Line> = lines.into_iter().flat_map(|l| wrap(l, width)).collect();
        // only the visible rows are cloned
        let rows: Vec<&Line<'static>> = self
            .events
            .iter()
            .enumerate()
            .flat_map(|(i, e)| self.feed_cache.get(&event_key(e, i)).into_iter().flatten())
            .chain(extra.iter())
            .collect();
        self.scroll = self.scroll.min(rows.len());
        let visible: Vec<Line> = rows[tail_range(rows.len(), inner.height as usize, self.scroll)].iter().map(|l| (*l).clone()).collect();
        f.render_widget(Paragraph::new(visible).block(fb), feed_area);

        if let Some(pa) = pane_area {
            let title = format!(
                "{} · {}",
                self.pane["kind"].as_str().unwrap_or("pane"),
                self.pane["title"].as_str().or(self.pane["target"].as_str()).unwrap_or_default()
            );
            let pb = block(title, false);
            let pi = pb.inner(pa);
            let body: Vec<Line> = match self.pane["kind"].as_str() {
                Some("url") => {
                    let mut v = markdown::render(&format!("**{}**", self.pane["target"].as_str().unwrap_or_default()));
                    v.push(Line::styled("O (in the feed) opens it in your browser.", t.muted_style()));
                    v
                }
                _ => match &self.pane_body {
                    Some(lines) => lines.iter().take(pi.height as usize).cloned().collect(),
                    None => vec![Line::styled("Loading…", t.muted_style())],
                },
            };
            let shown: Vec<Line> = body.into_iter().take(pi.height as usize).collect();
            f.render_widget(Paragraph::new(shown).block(pb), pa);
        }

        if attach_h > 0 {
            let spans: Vec<Span> = self
                .attachments
                .iter()
                .map(|a| Span::styled(format!(" 📎 {} ", a["name"].as_str().unwrap_or_default()), t.accent_style()))
                .collect();
            f.render_widget(Paragraph::new(Line::from(spans)), chips);
        }
        let pending = self.pending().is_some();
        let hint = if pending {
            "agent asks permission — Ctrl+Y allow · Ctrl+N deny"
        } else if self.session["status"] == "running" {
            "agent is working — Ctrl+S stop · Enter queue a message"
        } else {
            "Message"
        };
        let cb = block(hint, self.focus == Focus::Composer);
        self.composer.draw(f, composer, cb, self.focus == Focus::Composer, "Ask the agent…");
    }
}

/// The feed cache key of an event: its uid (the position for an event without one).
fn event_key(e: &Value, index: usize) -> String {
    e["uid"].as_str().map(String::from).unwrap_or_else(|| format!("#{index}"))
}

#[cfg(test)]
mod hub_field_tests {
    use super::*;

    #[tokio::test]
    async fn a_stream_that_ended_is_opened_again_but_not_one_the_hub_refused_for_good() {
        let mut ctx = crate::core::test_ctx();
        let mut v = SessionView::new("s1");
        let key = (ctx.screen, "live".to_string());
        // the hub restarted: opened again, each time after a longer pause
        v.on_stream("live", json!({ "type": "__ended", "error": "connection refused", "status": null }), &mut ctx);
        assert!(ctx.streams.contains_key(&key) && v.gone.is_none());
        v.on_stream("live", json!({ "type": "__ended", "error": "stream answered 502", "status": 502 }), &mut ctx);
        assert_eq!(v.retry.clone().next_delay().as_secs(), 4);
        v.on_stream("live", json!({ "type": "snapshot", "session": { "id": "s1" }, "events": [], "pane": null }), &mut ctx);
        assert_eq!(v.retry.clone().next_delay().as_secs(), 1, "a snapshot means it works again");
        // the session was deleted elsewhere: said once, not asked again
        ctx.close_stream("live");
        v.on_stream("live", json!({ "type": "__ended", "error": "stream answered 404", "status": 404 }), &mut ctx);
        assert!(!ctx.streams.contains_key(&key), "no reconnect to a session that is gone");
        assert!(v.gone.as_deref().is_some_and(|g| g.contains("404")));
        assert!(matches!(&ctx.status, Some((text, true)) if text.contains("no longer on the hub")));
    }

    fn modal_title(ctx: &Ctx) -> (String, String, bool) {
        match ctx.requests.last() {
            Some(crate::core::Request::Modal(crate::core::Modal::Input { title, value, secret, .. })) => {
                (title.clone(), value.clone(), *secret)
            }
            _ => panic!("no input asked"),
        }
    }

    #[test]
    fn a_hub_card_with_fields_asks_each_value_and_never_remembers() {
        let mut ctx = crate::core::test_ctx();
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let _guard = rt.enter();
        let mut v = SessionView::new("s1");
        v.events.push(json!({
            "uid": "ap:hub:1", "seq": 1, "kind": "approval", "requestId": "hub:1", "status": "pending",
            "hub": { "action": "mcp.add", "title": "Add MCP server grafana", "lines": [], "fields": [
                { "name": "GRAFANA_API_KEY", "description": "A token", "secret": true, "required": true },
                { "name": "GRAFANA_URL", "description": "", "secret": false, "required": false, "value": "https://grafana.example" }
            ] }
        }));
        assert!(!v.actions().iter().any(|a| a.key == "Y"), "no \"for this session\" for a card with values");
        v.decide(true, &mut ctx);
        assert_eq!(modal_title(&ctx), ("GRAFANA_API_KEY (required) — A token".into(), String::new(), true));
        // a required value left empty is asked again
        v.on_field(Some("  ".into()), &mut ctx);
        assert_eq!(modal_title(&ctx).0, "GRAFANA_API_KEY is required — A token");
        v.on_field(Some("glsa_x".into()), &mut ctx);
        assert_eq!(modal_title(&ctx), ("GRAFANA_URL (optional)".into(), "https://grafana.example".into(), false), "prefilled, not masked");
        assert_eq!(v.filling.as_ref().unwrap().2.get("GRAFANA_API_KEY"), Some(&json!("glsa_x")));
        v.on_field(Some("https://grafana.example".into()), &mut ctx);
        assert!(v.filling.is_none(), "answered with the values");
        // cancelled midway: nothing is answered
        v.decide(true, &mut ctx);
        v.on_field(None, &mut ctx);
        assert!(v.filling.is_none());
    }
}
