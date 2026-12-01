//! System → Overview: the hub's version (with the update to a newer release, like the web
//! app's version card), host, CPU, memory, GPUs, sensors, load, uptime and disks, refreshed
//! every few seconds while visible, with CPU / memory history sparklines.

use std::collections::VecDeque;
use std::time::Duration;

use crossterm::event::KeyEvent;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Sparkline, Wrap};
use serde_json::Value;

use hubness_client::Method;

use crate::core::{Action, Ctx, Handled, Screen};
use crate::screens::kit::{Ticker, bar, fmt_uptime, gb, num, pct_color, s};
use crate::ui::{Theme, block};

const EVERY: Duration = Duration::from_secs(5);
const HISTORY: usize = 120;
/// How long an update (download + restart) may take before the screen gives up waiting.
const UPDATE_TIMEOUT: Duration = Duration::from_secs(5 * 60);

pub struct Overview {
    data: Value,
    error: Option<String>,
    ticker: Ticker,
    cpu: VecDeque<u64>,
    mem: VecDeque<u64>,
    /// `GET /system/version`: the hub's version, the latest release, the update's state.
    version: Value,
    /// An update started here: the version it started from and when (the hub restarts with another one).
    updating: Option<(String, std::time::Instant)>,
    /// What came of the update (or of asking for it), shown under the version.
    update_note: Option<(String, bool)>,
    /// How many times the version was asked: answers come back numbered (`version:<n>`).
    asked: std::cell::Cell<u64>,
    /// The newest answer shown: an older one that comes later is dropped.
    shown: u64,
    /// The last question asked before the update started: its answer (and older ones) tell
    /// about the hub before it — a failure left from an earlier try is not this update's.
    before_update: u64,
}

impl Default for Overview {
    fn default() -> Self {
        Self {
            data: Value::Null,
            error: None,
            ticker: Ticker::new(EVERY),
            cpu: VecDeque::new(),
            mem: VecDeque::new(),
            version: Value::Null,
            updating: None,
            update_note: None,
            asked: std::cell::Cell::new(0),
            shown: 0,
            before_update: 0,
        }
    }
}

/// What a poll after "Update" means (the same steps as `updateStep` in the web app): the hub
/// answers with another version — done; it reports a failure or a binary put in place but not
/// running yet; it doesn't answer (restarting) — wait, up to a limit.
#[derive(Debug, PartialEq)]
pub enum UpdateStep {
    Wait,
    Done,
    Installed,
    Failed,
    Timeout,
}

pub fn update_step(started: &str, now: Option<&Value>, elapsed: Duration) -> UpdateStep {
    if let Some(v) = now {
        if v["version"].as_str().is_some_and(|x| x != started) {
            return UpdateStep::Done;
        }
        match v["update"]["state"].as_str() {
            Some("failed") => return UpdateStep::Failed,
            Some("installed") => return UpdateStep::Installed,
            _ => {}
        }
    }
    if elapsed > UPDATE_TIMEOUT { UpdateStep::Timeout } else { UpdateStep::Wait }
}

/// The version line: `hubness 0.5.0 · up to date` / `· 0.6.0 is out`, and its colour (warn when there is news).
pub fn version_line(v: &Value, updating: bool) -> (String, bool) {
    let version = s(&v["version"], "?");
    let latest = v["latest"].as_str();
    let news = v["updateAvailable"] == true;
    let state = s(&v["update"]["state"], "idle");
    let tail = if updating || state == "running" {
        format!("updating to {}…", latest.unwrap_or("the latest release"))
    } else if state == "installed" {
        "the new version is installed — restart the hub (hubness server restart)".to_string()
    } else if news && v["canUpdate"] == true {
        format!("{} is out — U to update", latest.unwrap_or("?"))
    } else if news {
        format!("{} is out — update with `hubness update` on the hub's machine", latest.unwrap_or("?"))
    } else if latest.is_some() {
        "up to date".to_string()
    } else {
        "the latest release is unknown".to_string()
    };
    (format!("hubness {version} · {tail}"), news || state == "installed")
}

fn push(q: &mut VecDeque<u64>, v: Option<f64>) {
    if let Some(v) = v {
        q.push_back(v.clamp(0.0, 100.0).round() as u64);
        while q.len() > HISTORY {
            q.pop_front();
        }
    }
}

fn temp_style(c: f64) -> Style {
    let t = Theme::get();
    Style::default().fg(if c >= 85.0 {
        t.danger
    } else if c >= 70.0 {
        t.warn
    } else {
        ratatui::style::Color::Reset
    })
}

impl Overview {
    fn load(&self, ctx: &Ctx) {
        ctx.get("overview", "/system/overview");
    }

    /// `check`: ask the release server again, past the hub's cache of the latest version.
    fn load_version(&self, ctx: &Ctx, check: bool) {
        self.asked.set(self.asked.get() + 1);
        ctx.get(format!("version:{}", self.asked.get()), if check { "/system/version?check=1" } else { "/system/version" });
    }

    /// The answer to version question `n`.
    fn on_version(&mut self, n: u64, now: Option<Value>, ctx: &mut Ctx) {
        // asked before a newer answer already shown: out of date
        if n < self.shown {
            return;
        }
        // asked before the update started: it says nothing about how the update goes
        let of_update = n > self.before_update;
        if let Some((from, at)) = self.updating.as_ref().filter(|_| of_update || now.is_none()) {
            match update_step(from, now.as_ref().filter(|_| of_update), at.elapsed()) {
                UpdateStep::Wait => {}
                UpdateStep::Done => {
                    let v = now.as_ref().map(|v| s(&v["version"], "").to_string()).unwrap_or_default();
                    ctx.info(format!("The hub runs hubness {v} now"));
                    self.update_note = Some((format!("Updated to {v}."), false));
                    self.updating = None;
                }
                UpdateStep::Installed => self.updating = None,
                UpdateStep::Failed => {
                    let msg = now.as_ref().and_then(|v| v["update"]["message"].as_str()).unwrap_or("The update failed").to_string();
                    self.update_note = Some((msg, true));
                    self.updating = None;
                }
                UpdateStep::Timeout => {
                    self.update_note =
                        Some(("The hub didn't come back with a new version in 5 minutes: see `hubness server logs`.".into(), true));
                    self.updating = None;
                }
            }
        }
        if let Some(v) = now {
            if self.updating.is_none() && v["update"]["state"] == "failed" && self.update_note.is_none() {
                self.update_note = Some((s(&v["update"]["message"], "The last update failed").to_string(), true));
            }
            self.shown = n;
            self.version = v;
        }
    }

    fn can_update(&self) -> bool {
        self.version["updateAvailable"] == true
            && self.version["canUpdate"] == true
            && self.updating.is_none()
            && self.version["update"]["state"] != "installed"
    }

    fn tile(f: &mut Frame, area: Rect, title: &str, value: Line<'static>, pct: Option<f64>, sub: Vec<Line<'static>>) {
        let b = block(title, false);
        let inner = b.inner(area);
        f.render_widget(b, area);
        let mut lines = vec![value.style(Theme::get().bold())];
        if let Some(p) = pct {
            lines.push(Line::from(bar(p, inner.width as usize)));
        }
        lines.extend(sub);
        f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), inner);
    }
}

impl Screen for Overview {
    fn title(&self) -> String {
        "Overview".into()
    }

    fn on_show(&mut self, ctx: &mut Ctx) {
        self.load(ctx);
        // every visit asks whether a newer release is out (the cached answer shows meanwhile)
        self.load_version(ctx, false);
        self.load_version(ctx, true);
        self.ticker.start(ctx, "tick");
    }

    fn actions(&self) -> Vec<Action> {
        let mut a = vec![Action::new("r", "Refresh now"), Action::new("c", "Check for a newer hubness")];
        if self.can_update() {
            a.push(Action::new("U", "Update the hub to the latest release"));
        }
        a
    }

    fn on_action(&mut self, key: &str, ctx: &mut Ctx) {
        match key {
            "r" => self.load(ctx),
            "c" => {
                ctx.info("Asking for the latest release…");
                self.load_version(ctx, true);
            }
            "U" if self.can_update() => {
                let (from, to) = (s(&self.version["version"], "?"), s(&self.version["latest"], "?"));
                ctx.confirm(
                    "update",
                    "Update hubness",
                    format!("Update the hub from {from} to {to}? It restarts; open sessions reconnect."),
                    false,
                );
            }
            _ => {}
        }
    }

    fn on_key(&mut self, _k: KeyEvent, _ctx: &mut Ctx) -> Handled {
        Handled::No
    }

    fn on_task(&mut self, key: &str, result: anyhow::Result<Value>, ctx: &mut Ctx) {
        match key {
            "tick" => {
                if self.ticker.tick(ctx, "tick") {
                    self.load(ctx);
                    if self.updating.is_some() {
                        self.load_version(ctx, false);
                    }
                }
            }
            "update" => {
                if result.ok() == Some(Value::Bool(true)) {
                    ctx.send("update-started", Method::POST, "/system/update", Value::Null);
                }
            }
            "update-started" => match result {
                Ok(_) => {
                    self.before_update = self.asked.get();
                    self.updating = Some((s(&self.version["version"], "").to_string(), std::time::Instant::now()));
                    self.update_note = None;
                    ctx.info("Updating the hub…");
                }
                Err(e) => self.update_note = Some((e.to_string(), true)),
            },
            k if k.starts_with("version:") => {
                let n = k["version:".len()..].parse().unwrap_or(0);
                self.on_version(n, result.ok(), ctx);
            }
            "overview" => match result {
                Ok(v) => {
                    push(&mut self.cpu, v["cpuPercent"].as_f64());
                    push(&mut self.mem, v["memory"]["usedPercent"].as_f64());
                    self.data = v;
                    self.error = None;
                }
                Err(e) => self.error = Some(e.to_string()),
            },
            _ => {}
        }
    }

    fn draw(&mut self, f: &mut Frame, area: Rect, _ctx: &Ctx) {
        self.ticker.drawn();
        let t = Theme::get();
        let o = &self.data;
        if o.is_null() {
            let text = self.error.clone().unwrap_or_else(|| "Loading…".into());
            f.render_widget(Paragraph::new(text).block(block("Overview", false)), area);
            return;
        }
        let i = &o["info"];
        let unsupported = i["platform"] == "other";
        let [head, tiles, hist, disks] = Layout::vertical([
            Constraint::Length(4 + u16::from(unsupported) + u16::from(!self.version.is_null()) + u16::from(self.update_note.is_some())),
            Constraint::Length(8),
            Constraint::Length(6),
            Constraint::Min(3),
        ])
        .areas(area);

        // host header
        let load = o["load"].as_array().map(|l| l.iter().map(num).collect::<Vec<_>>().join(" ")).unwrap_or_default();
        let machine = [s(&o["hostname"], ""), s(&i["host"], "")].into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join(" · ");
        let mut lines = vec![];
        if !self.version.is_null() {
            let (text, news) = version_line(&self.version, self.updating.is_some());
            lines.push(Line::styled(text, if news { Style::default().fg(t.warn) } else { t.muted_style() }));
        }
        if let Some((note, bad)) = &self.update_note {
            lines.push(Line::styled(note.clone(), if *bad { Style::default().fg(t.danger) } else { t.muted_style() }));
        }
        lines.extend([
            Line::from(vec![
                Span::styled(format!("{} ", s(&i["osName"], "?")), t.bold()),
                Span::styled(s(&i["arch"], "").to_string(), t.muted_style()),
                Span::styled(format!("   {machine}"), t.muted_style()),
            ]),
            Line::from(vec![
                Span::raw(format!("{} · up {}", s(&i["kernel"], ""), fmt_uptime(o["uptimeSec"].as_u64().unwrap_or(0)))),
                Span::styled(format!("   load {load}"), t.muted_style()),
                Span::styled(format!("   refreshed every {}s", EVERY.as_secs()), t.muted_style()),
            ]),
        ]);
        if unsupported {
            lines.push(Line::styled(
                "This OS is not fully supported: System pages target Linux distributions and macOS. Only basic metrics are shown.",
                Style::default().fg(t.warn),
            ));
        }
        if let Some(e) = &self.error {
            lines.push(Line::styled(e.clone(), Style::default().fg(t.danger)));
        }
        f.render_widget(Paragraph::new(lines).block(block("Host", false)), head);

        // tiles: CPU, RAM, GPUs, temperature
        let gpus = o["gpus"].as_array().cloned().unwrap_or_default();
        let temps = o["temps"].as_array().cloned().unwrap_or_default();
        let n = 2 + gpus.len() + usize::from(!temps.is_empty());
        let cells = Layout::horizontal(vec![Constraint::Ratio(1, n as u32); n]).split(tiles);
        let cpu = o["cpuPercent"].as_f64();
        let mut sub = vec![];
        if let Some(c) = i["cpu"].as_str() {
            sub.push(Line::styled(c.to_string(), t.muted_style()));
        }
        sub.push(Line::styled(format!("{} threads", num(&o["cpus"])), t.muted_style()));
        Self::tile(
            f,
            cells[0],
            "CPU",
            Line::raw(format!("{}%", cpu.map(|c| num(&c.into())).unwrap_or("—".into()))),
            Some(cpu.unwrap_or(0.0)),
            sub,
        );

        let m = &o["memory"];
        let (total, avail) = (m["totalMb"].as_f64().unwrap_or(0.0), m["availableMb"].as_f64().unwrap_or(0.0));
        let mut sub = vec![Line::styled(format!("{} / {} GB", gb(total - avail), gb(total)), t.muted_style())];
        let sw = &o["swap"];
        if sw["totalMb"].as_f64().unwrap_or(0.0) > 0.0 {
            sub.push(Line::styled(
                format!("swap {} / {} GB", gb(sw["usedMb"].as_f64().unwrap_or(0.0)), gb(sw["totalMb"].as_f64().unwrap_or(0.0))),
                t.muted_style(),
            ));
        }
        Self::tile(f, cells[1], "RAM", Line::raw(format!("{}%", num(&m["usedPercent"]))), m["usedPercent"].as_f64(), sub);

        for (k, g) in gpus.iter().enumerate() {
            let title = if gpus.len() > 1 { format!("GPU {}", k + 1) } else { "GPU".into() };
            let usage = g["usagePercent"].as_f64();
            let mut sub = vec![Line::styled(s(&g["name"], "").to_string(), t.muted_style())];
            if let Some(c) = g["tempC"].as_f64() {
                sub.push(Line::styled(format!("{}°C", c.round()), temp_style(c)));
            }
            let value = usage.map(|u| format!("{}%", num(&u.into()))).unwrap_or("—".into());
            Self::tile(f, cells[2 + k], &title, Line::raw(value), usage, sub);
        }
        if !temps.is_empty() {
            let main = temps.iter().find(|x| x["kind"] == "cpu").unwrap_or(&temps[0]);
            let c = main["celsius"].as_f64().unwrap_or(0.0);
            let sub = temps
                .iter()
                .map(|x| {
                    let c = x["celsius"].as_f64().unwrap_or(0.0);
                    Line::from(vec![
                        Span::styled(format!("{:<10}", s(&x["label"], "")), t.muted_style()),
                        Span::styled(format!("{}°C", c.round()), temp_style(c)),
                    ])
                })
                .collect();
            Self::tile(f, cells[n - 1], "Temperature", Line::styled(format!("{}°C", c.round()), temp_style(c)), None, sub);
        }

        // history
        let [hc, hm] = Layout::horizontal([Constraint::Ratio(1, 2), Constraint::Ratio(1, 2)]).areas(hist);
        for (area, title, data) in [(hc, "CPU history", &self.cpu), (hm, "Memory history", &self.mem)] {
            let b = block(format!("{title} (last {} min)", (HISTORY as u64 * EVERY.as_secs()) / 60), false);
            let width = b.inner(area).width as usize;
            let tail: Vec<u64> = data.iter().skip(data.len().saturating_sub(width)).copied().collect();
            let last = tail.last().copied().unwrap_or(0) as f64;
            f.render_widget(Sparkline::default().block(b).data(&tail).max(100).style(Style::default().fg(pct_color(last))), area);
        }

        // disks
        let b = block("Disks", false);
        let inner = b.inner(disks);
        f.render_widget(b, disks);
        let w = inner.width as usize;
        let mut lines = vec![];
        let list: Vec<&Value> = o["disks"].as_array().into_iter().flatten().collect();
        let width_of = |k: &str| list.iter().map(|d| s(&d[k], "").chars().count()).max().unwrap_or(0);
        let (mw, dw) = (width_of("mount"), width_of("device"));
        // the device column only when there is room for a useful bar too
        let device = w >= mw + dw + 50;
        let size_of = |d: &Value| format!("{} / {} GB", num(&d["usedGb"]), num(&d["sizeGb"]));
        let sw = list.iter().map(|d| size_of(d).chars().count()).max().unwrap_or(0);
        for d in list {
            let label = if device {
                format!(" {:<mw$}  {:<dw$} ", s(&d["mount"], ""), s(&d["device"], ""))
            } else {
                format!(" {:<mw$} ", s(&d["mount"], ""))
            };
            let size = format!(" {:>sw$} {:>4}% ", size_of(d), num(&d["usedPercent"]));
            let bar_w = w.saturating_sub(label.chars().count() + size.chars().count()).max(4);
            let mut spans = vec![Span::raw(label)];
            spans.extend(bar(d["usedPercent"].as_f64().unwrap_or(0.0), bar_w));
            spans.push(Span::raw(size));
            lines.push(Line::from(spans));
        }
        f.render_widget(Paragraph::new(lines), inner);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn update_steps_follow_the_restarted_hub() {
        let d = Duration::from_secs(3);
        assert_eq!(update_step("0.5.0", None, d), UpdateStep::Wait, "restarting: no answer yet");
        assert_eq!(update_step("0.5.0", Some(&json!({"version": "0.5.0", "update": {"state": "running"}})), d), UpdateStep::Wait);
        assert_eq!(update_step("0.5.0", Some(&json!({"version": "0.6.0", "update": {"state": "idle"}})), d), UpdateStep::Done);
        assert_eq!(update_step("0.5.0", Some(&json!({"version": "0.5.0", "update": {"state": "failed"}})), d), UpdateStep::Failed);
        assert_eq!(update_step("0.5.0", Some(&json!({"version": "0.5.0", "update": {"state": "installed"}})), d), UpdateStep::Installed);
        assert_eq!(update_step("0.5.0", None, UPDATE_TIMEOUT + d), UpdateStep::Timeout);
    }

    #[tokio::test]
    async fn version_answers_from_before_the_update_dont_end_it() {
        let mut ctx = crate::core::test_ctx();
        let mut o = Overview::default();
        // an earlier try had failed; the screen shows it and offers the update again
        let failed = json!({"version": "0.5.0", "latest": "0.6.0", "updateAvailable": true, "canUpdate": true, "update": {"state": "failed", "message": "no network"}});
        o.load_version(&ctx, false);
        o.on_task("version:1", Ok(failed.clone()), &mut ctx);
        assert_eq!(o.update_note, Some(("no network".into(), true)));
        // `c` asks again, then U starts the update before that answer is back
        o.load_version(&ctx, true);
        o.on_task("update-started", Ok(json!({})), &mut ctx);
        assert!(o.updating.is_some() && o.update_note.is_none());
        o.on_task("version:2", Ok(failed.clone()), &mut ctx);
        assert!(o.updating.is_some(), "the old failure is not this update's");
        assert!(o.update_note.is_none());
        // asked after the start: the hub's word on this update
        o.load_version(&ctx, false);
        o.on_task("version:3", Ok(json!({"version": "0.5.0", "update": {"state": "running"}})), &mut ctx);
        assert!(o.updating.is_some());
        o.load_version(&ctx, false);
        o.on_task("version:4", Err(anyhow::anyhow!("connection refused")), &mut ctx);
        assert!(o.updating.is_some(), "restarting: wait");
        o.load_version(&ctx, false);
        o.on_task("version:5", Ok(json!({"version": "0.6.0", "update": {"state": "idle"}})), &mut ctx);
        assert!(o.updating.is_none());
        assert_eq!(o.update_note, Some(("Updated to 0.6.0.".into(), false)));
        // an older answer that comes late doesn't replace the newer one on screen
        o.on_task("version:3", Ok(json!({"version": "0.5.0", "update": {"state": "running"}})), &mut ctx);
        assert_eq!(o.version["version"], "0.6.0");
    }

    #[tokio::test]
    async fn a_failure_of_this_update_is_said() {
        let mut ctx = crate::core::test_ctx();
        let mut o = Overview { version: json!({"version": "0.5.0"}), ..Default::default() };
        o.on_task("update-started", Ok(json!({})), &mut ctx);
        o.load_version(&ctx, false);
        o.on_task("version:1", Ok(json!({"version": "0.5.0", "update": {"state": "failed", "message": "bad signature"}})), &mut ctx);
        assert!(o.updating.is_none());
        assert_eq!(o.update_note, Some(("bad signature".into(), true)));
    }

    #[test]
    fn the_version_line_says_what_to_do() {
        let v = |o: Value| version_line(&o, false);
        let base = json!({"version": "0.5.0", "latest": "0.5.0", "updateAvailable": false, "canUpdate": true, "update": {"state": "idle"}});
        assert_eq!(v(base.clone()), ("hubness 0.5.0 · up to date".into(), false));
        let mut news = base.clone();
        news["latest"] = json!("0.6.0");
        news["updateAvailable"] = json!(true);
        assert_eq!(v(news.clone()), ("hubness 0.5.0 · 0.6.0 is out — U to update".into(), true));
        news["canUpdate"] = json!(false);
        assert!(v(news.clone()).0.contains("hubness update"), "a dev checkout can't replace itself");
        assert!(version_line(&news, true).0.contains("updating to 0.6.0"));
        let mut unknown = base;
        unknown["latest"] = Value::Null;
        assert!(v(unknown).0.ends_with("the latest release is unknown"));
    }
}
