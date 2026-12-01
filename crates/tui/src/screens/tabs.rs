//! A screen made of tabs (a project, a group): the tab bar, switching, and routing of
//! task / stream / modal answers to the tab that asked (through `Ctx::prefix`).

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use serde_json::Value;

use crate::core::{Action, Ctx, Handled, Hit, Msg, Screen};
use crate::ui::Theme;
use unicode_width::UnicodeWidthStr;

pub struct Tab {
    /// A stable name to pick the tab by (the agent kind on the Harness screen).
    pub id: String,
    pub label: String,
    pub screen: Box<dyn Screen>,
    shown: bool,
}

impl Tab {
    pub fn new(id: impl Into<String>, label: impl Into<String>, screen: Box<dyn Screen>) -> Self {
        Self { id: id.into(), label: label.into(), screen, shown: false }
    }
}

pub struct Tabs {
    pub tabs: Vec<Tab>,
    pub active: usize,
    /// The first tab drawn: the bar scrolls when the tabs don't fit, the active one stays in view.
    first: usize,
}

/// The columns tab `i` (0-based) takes in the bar: its number, its label and the pill around
/// them (` 3 Search  ` and the active `3 Search` in its pill are equally wide).
fn tab_width(i: usize, label: &str) -> usize {
    (i + 1).to_string().len() + UnicodeWidthStr::width(label) + 4
}

/// The first tab to draw so that tab `active` fits into `width` columns: `first` as it was
/// while the active tab is in view, else as little scrolling as shows it whole. Two columns
/// are kept for the `‹` / `›` marks of tabs out of view.
fn first_shown(widths: &[usize], active: usize, first: usize, width: usize) -> usize {
    let total: usize = widths.iter().sum();
    if total < width || widths.is_empty() {
        return 0;
    }
    let active = active.min(widths.len() - 1);
    let room = width.saturating_sub(2);
    let mut first = first.min(active);
    while first < active && widths[first..=active].iter().sum::<usize>() > room {
        first += 1;
    }
    // no empty space at the end while tabs are hidden at the start
    while first > 0 && widths[first - 1..].iter().sum::<usize>() <= room {
        first -= 1;
    }
    first
}

const DIGITS: [&str; 9] = ["1", "2", "3", "4", "5", "6", "7", "8", "9"];

impl Tabs {
    pub fn new(tabs: Vec<Tab>) -> Self {
        Self { tabs, active: 0, first: 0 }
    }

    fn prefix(i: usize) -> String {
        format!("tab{i}:")
    }

    /// Call the tab `i` with the context prefixed for it.
    pub fn call<R>(&mut self, i: usize, ctx: &mut Ctx, f: impl FnOnce(&mut dyn Screen, &mut Ctx) -> R) -> Option<R> {
        let tab = self.tabs.get_mut(i)?;
        let saved = std::mem::replace(&mut ctx.prefix, Self::prefix(i));
        let r = f(tab.screen.as_mut(), ctx);
        ctx.prefix = saved;
        Some(r)
    }

    pub fn select(&mut self, i: usize, ctx: &mut Ctx) {
        if i >= self.tabs.len() {
            return;
        }
        self.active = i;
        self.tabs[i].shown = true;
        self.call(i, ctx, |s, c| s.on_show(c));
    }

    pub fn select_id(&mut self, id: &str, ctx: &mut Ctx) {
        if let Some(i) = self.tabs.iter().position(|t| t.id == id) {
            self.select(i, ctx);
        }
    }

    /// Route a prefixed key back to its tab: (tab index, the tab's own key).
    fn route(key: &str) -> Option<(usize, String)> {
        let rest = key.strip_prefix("tab")?;
        let (i, k) = rest.split_once(':')?;
        Some((i.parse().ok()?, k.to_string()))
    }

    pub fn on_show(&mut self, ctx: &mut Ctx) {
        let i = self.active;
        self.tabs[i].shown = true;
        self.call(i, ctx, |s, c| s.on_show(c));
    }

    pub fn on_task(&mut self, key: &str, result: anyhow::Result<Value>, ctx: &mut Ctx) -> Option<anyhow::Result<Value>> {
        match Self::route(key) {
            Some((i, k)) => {
                self.call(i, ctx, |s, c| s.on_task(&k, result, c));
                None
            }
            None => Some(result),
        }
    }

    /// Route a typed message to the tab that started its job; `Some` when it is the
    /// container's own.
    pub fn on_msg(&mut self, mut msg: Msg, ctx: &mut Ctx) -> Option<Msg> {
        match Self::route(&msg.route) {
            Some((i, rest)) => {
                msg.route = rest;
                self.call(i, ctx, |s, c| s.on_msg(msg, c));
                None
            }
            None => Some(msg),
        }
    }

    pub fn on_stream(&mut self, key: &str, msg: Value, ctx: &mut Ctx) -> Option<Value> {
        match Self::route(key) {
            Some((i, k)) => {
                self.call(i, ctx, |s, c| s.on_stream(&k, msg, c));
                None
            }
            None => Some(msg),
        }
    }

    pub fn on_key(&mut self, k: KeyEvent, ctx: &mut Ctx) -> Handled {
        let i = self.active;
        if !k.modifiers.contains(KeyModifiers::ALT) {
            return self.call(i, ctx, |s, c| s.on_key(k, c)).unwrap_or(Handled::No);
        }
        let n = self.tabs.len();
        // Alt+Tab / Alt+Shift+Tab always switch (terminals send Shift+Tab as BackTab)
        match k.code {
            KeyCode::Tab if !k.modifiers.contains(KeyModifiers::SHIFT) => {
                self.select((i + 1) % n, ctx);
                return Handled::Yes;
            }
            KeyCode::BackTab | KeyCode::Tab => {
                self.select((i + n - 1) % n, ctx);
                return Handled::Yes;
            }
            _ => {}
        }
        // Alt+←/→ and Alt+1…9 switch too — unless the tab is typing: an input moves by
        // words with Alt+←/→ and a shell gets Alt+digits, so the tab sees them first
        let target = match k.code {
            KeyCode::Char(c) if c.is_ascii_digit() && c != '0' => Some(c as usize - '1' as usize),
            KeyCode::Right => Some((i + 1) % n),
            KeyCode::Left => Some((i + n - 1) % n),
            _ => None,
        };
        let Some(target) = target else {
            return self.call(i, ctx, |s, c| s.on_key(k, c)).unwrap_or(Handled::No);
        };
        if self.captures_text() && matches!(self.call(i, ctx, |s, c| s.on_key(k, c)), Some(Handled::Yes)) {
            return Handled::Yes;
        }
        self.select(target, ctx);
        Handled::Yes
    }

    pub fn on_paste(&mut self, text: &str, ctx: &mut Ctx) {
        let i = self.active;
        self.call(i, ctx, |s, c| s.on_paste(text, c));
    }

    /// A click: on the tab bar (`bar:<i>`) or inside a tab (routed by its prefix).
    pub fn on_click(&mut self, id: &str, ctx: &mut Ctx) {
        if let Some(i) = id.strip_prefix("bar:").and_then(|i| i.parse().ok()) {
            return self.select(i, ctx);
        }
        if let Some((i, k)) = Self::route(id) {
            self.call(i, ctx, |s, c| s.on_click(&k, c));
        }
    }

    pub fn on_mouse(&mut self, m: crossterm::event::MouseEvent, ctx: &mut Ctx) -> Handled {
        let i = self.active;
        self.call(i, ctx, |s, c| s.on_mouse(m, c)).unwrap_or(Handled::No)
    }

    pub fn hints(&self) -> Vec<(String, String)> {
        self.tabs[self.active].screen.hints()
    }

    pub fn mode(&self) -> Option<&'static str> {
        self.tabs[self.active].screen.mode()
    }

    pub fn help(&self) -> Option<String> {
        self.tabs[self.active].screen.help()
    }

    pub fn names(&self) -> Vec<String> {
        self.tabs.iter().map(|t| t.label.clone()).collect()
    }

    pub fn captures_text(&self) -> bool {
        self.tabs[self.active].screen.captures_text()
    }

    /// The active tab's actions plus 1…9 to switch tabs.
    pub fn actions(&self) -> Vec<Action> {
        // tabs are switched with gt / gT, Alt+1…9 and Space t — not listed as screen actions
        self.tabs[self.active].screen.actions()
    }

    pub fn on_action(&mut self, key: &str, ctx: &mut Ctx) {
        if let Some(i) = DIGITS.iter().position(|d| *d == key) {
            return self.select(i, ctx);
        }
        // `Space t`: a tab by its index, also past the ninth
        if let Some(i) = key.strip_prefix("tab:").and_then(|i| i.parse().ok()) {
            return self.select(i, ctx);
        }
        let i = self.active;
        self.call(i, ctx, |s, c| s.on_action(key, c));
    }

    /// The tab bar on the first line of `area`; the rest is the active tab.
    pub fn draw(&mut self, f: &mut Frame, area: Rect, ctx: &Ctx) {
        let t = Theme::get();
        let [bar, body] = Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).areas(area);
        // pills like Omarchy's waybar workspaces: the active one filled with the accent. A bar
        // wider than the screen scrolls: the active tab is always in view, `‹` / `›` mark the rest
        let widths: Vec<usize> = self.tabs.iter().enumerate().map(|(i, tab)| tab_width(i, &tab.label)).collect();
        self.first = first_shown(&widths, self.active, self.first, bar.width as usize);
        let end = bar.x + bar.width;
        let mut spans = vec![if self.first > 0 { Span::styled("‹", t.muted_style()) } else { Span::raw(" ") }];
        let mut x = bar.x + 1;
        let mut cut = false;
        for (i, tab) in self.tabs.iter().enumerate().skip(self.first) {
            let w = widths[i] as u16;
            // a tab that doesn't fit whole is not drawn (the active one always fits, or is
            // alone); the last column is kept for the `›` of the tabs after it
            let limit = if i + 1 == self.tabs.len() { end } else { end.saturating_sub(1) };
            if x + w > limit && i != self.active && i > self.first {
                cut = true;
                break;
            }
            ctx.click(Rect { x, y: bar.y, width: w.min(end.saturating_sub(x)), height: 1 }, Hit::Click(format!("bar:{i}")));
            if i == self.active {
                spans.push(Span::styled("\u{e0b6}", Style::default().fg(t.accent)));
                spans.push(Span::styled(
                    format!("{} {}", i + 1, tab.label),
                    Style::default().fg(t.bg).bg(t.accent).add_modifier(Modifier::BOLD),
                ));
                spans.push(Span::styled("\u{e0b4}", Style::default().fg(t.accent)));
            } else {
                spans.push(Span::styled(format!(" {} ", i + 1), t.muted_style()));
                spans.push(Span::styled(format!("{} ", tab.label), t.dim_style()));
            }
            spans.push(Span::raw(" "));
            x += w;
        }
        if cut && bar.width > 0 {
            f.render_widget(Paragraph::new(Line::from(spans)), Rect { width: bar.width - 1, ..bar });
            f.render_widget(Paragraph::new(Span::styled("›", t.muted_style())), Rect { x: end - 1, y: bar.y, width: 1, height: 1 });
        } else {
            f.render_widget(Paragraph::new(Line::from(spans)), bar);
        }
        let i = self.active;
        let saved = std::mem::replace(&mut *ctx.draw_prefix.borrow_mut(), Self::prefix(i));
        self.tabs[i].screen.draw(f, body, ctx);
        *ctx.draw_prefix.borrow_mut() = saved;
    }
}

/// For the tests of the screens made of tabs: every answer a tab asked for must reach it
/// through its container (a container that drops them leaves the tab at "loading…").
#[cfg(test)]
pub(crate) mod forwarding {
    use super::*;
    use crate::core::test_ctx;
    use std::cell::RefCell;
    use std::rc::Rc;

    /// A tab that records what reaches it.
    struct Recorder(Rc<RefCell<Vec<String>>>);

    impl Screen for Recorder {
        fn title(&self) -> String {
            "recorder".into()
        }
        fn draw(&mut self, _f: &mut Frame, _area: Rect, _ctx: &Ctx) {}
        fn on_key(&mut self, _key: KeyEvent, _ctx: &mut Ctx) -> Handled {
            Handled::No
        }
        fn on_task(&mut self, key: &str, _result: anyhow::Result<Value>, _ctx: &mut Ctx) {
            self.0.borrow_mut().push(format!("task {key}"));
        }
        fn on_msg(&mut self, msg: Msg, _ctx: &mut Ctx) {
            if let Ok(n) = msg.take::<u32>() {
                self.0.borrow_mut().push(format!("msg {n}"));
            }
        }
        fn on_stream(&mut self, key: &str, _msg: Value, _ctx: &mut Ctx) {
            self.0.borrow_mut().push(format!("stream {key}"));
        }
        fn on_paste(&mut self, text: &str, _ctx: &mut Ctx) {
            self.0.borrow_mut().push(format!("paste {text}"));
        }
        fn on_action(&mut self, key: &str, _ctx: &mut Ctx) {
            self.0.borrow_mut().push(format!("action {key}"));
        }
    }

    /// `container` gets its tabs replaced by one recording tab (`put`), then the keyed answer,
    /// the typed message, the stream message, the paste and the action of that tab are sent
    /// to the container: all of them must reach the tab.
    pub(crate) fn check<S: Screen>(mut container: S, put: impl FnOnce(&mut S, Tabs)) {
        let got = Rc::new(RefCell::new(vec![]));
        put(&mut container, Tabs::new(vec![Tab::new("t", "T", Box::new(Recorder(got.clone())))]));
        let mut ctx = test_ctx();
        let prefix = Tabs::prefix(0);
        container.on_task(&format!("{prefix}list"), Ok(Value::Null), &mut ctx);
        container.on_msg(Msg::new(prefix.clone(), 7u32), &mut ctx);
        container.on_stream(&format!("{prefix}live"), Value::Null, &mut ctx);
        container.on_paste("text", &mut ctx);
        container.on_action("x", &mut ctx);
        assert_eq!(
            *got.borrow(),
            ["task list", "msg 7", "stream live", "paste text", "action x"],
            "the container drops answers of its tabs"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::test_ctx;

    /// A tab that records the keys it gets; `typing` makes it take every key, like an input.
    struct Probe {
        typing: bool,
        keys: std::rc::Rc<std::cell::RefCell<Vec<KeyCode>>>,
    }

    impl Screen for Probe {
        fn title(&self) -> String {
            "probe".into()
        }
        fn draw(&mut self, _f: &mut Frame, _area: Rect, _ctx: &Ctx) {}
        fn on_key(&mut self, key: KeyEvent, _ctx: &mut Ctx) -> Handled {
            self.keys.borrow_mut().push(key.code);
            if self.typing { Handled::Yes } else { Handled::No }
        }
        fn captures_text(&self) -> bool {
            self.typing
        }
    }

    fn tabs(typing: [bool; 3]) -> (Tabs, std::rc::Rc<std::cell::RefCell<Vec<KeyCode>>>) {
        let keys = std::rc::Rc::new(std::cell::RefCell::new(vec![]));
        let list = typing
            .iter()
            .enumerate()
            .map(|(i, t)| {
                Tab::new(format!("t{i}"), format!("Tab {i}"), Box::new(Probe { typing: *t, keys: keys.clone() }) as Box<dyn Screen>)
            })
            .collect();
        (Tabs::new(list), keys)
    }

    fn alt(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::ALT)
    }

    #[test]
    fn prefixed_keys_find_their_tab() {
        assert_eq!(Tabs::route("tab0:list"), Some((0, "list".to_string())));
        assert_eq!(Tabs::route("tab12:key"), Some((12, "key".to_string())));
        assert_eq!(Tabs::route("tab3:delete:a:b"), Some((3, "delete:a:b".to_string())), "the tab's own key may have colons");
        assert_eq!(Tabs::route("tab2:"), Some((2, String::new())));
        // not a tab's key: the container's own
        for own in ["list", "tab:x", "tabx:y", "tab1", "table:1", ""] {
            assert_eq!(Tabs::route(own), None, "{own}");
        }
        assert_eq!(Tabs::prefix(4), "tab4:");
    }

    #[test]
    fn a_bar_wider_than_the_screen_keeps_the_active_tab_in_view() {
        // the project's eleven tabs
        let labels = ["Sessions", "Files", "Search", "Git", "Run", "Shell", "Secrets", "SSH", "Settings", "Git access", "MCP"];
        let widths: Vec<usize> = labels.iter().enumerate().map(|(i, l)| tab_width(i, l)).collect();
        assert_eq!((widths[0], widths[9]), (13, 16), "` 1 Sessions  ` and ` 10 Git access  `");
        let total: usize = widths.iter().sum();
        assert_eq!(first_shown(&widths, 10, 0, total + 1), 0, "everything fits: nothing scrolls");
        // 90 columns (a 120-column terminal with the sidebar): the last tabs were out of view
        let shown = |active: usize, first: usize| first_shown(&widths, active, first, 90);
        assert_eq!(shown(0, 0), 0);
        assert_eq!(shown(5, 0), 0, "in view already: the bar stays");
        let first = shown(10, 0);
        assert!(first > 0 && widths[first..=10].iter().sum::<usize>() <= 88, "MCP is shown whole, from tab {first}");
        assert!(widths[first - 1..=10].iter().sum::<usize>() > 88, "with no more scrolling than needed");
        assert_eq!(shown(9, first), first, "its neighbour is in view: the bar stays");
        assert_eq!(shown(0, first), 0, "back to the first tab");
        // a phone: 40 columns, one tab at a time is still shown
        for active in 0..labels.len() {
            let first = first_shown(&widths, active, 0, 40);
            assert!(first <= active && widths[first..=active].iter().sum::<usize>() <= 38, "tab {active} from {first}");
        }
        // a screen narrower than one tab, or no tabs at all
        assert_eq!(first_shown(&widths, 9, 0, 5), 9);
        assert_eq!(first_shown(&[], 0, 3, 10), 0);
        // wide characters take two columns each
        assert_eq!(tab_width(0, "設定"), 1 + 4 + 4);
    }

    #[test]
    fn the_tabs_menu_reaches_every_tab() {
        let mut ctx = test_ctx();
        let keys = std::rc::Rc::new(std::cell::RefCell::new(vec![]));
        let list = (0..11)
            .map(|i| Tab::new(format!("t{i}"), "t", Box::new(Probe { typing: false, keys: keys.clone() }) as Box<dyn Screen>))
            .collect();
        let mut t = Tabs::new(list);
        t.on_action("tab:10", &mut ctx);
        assert_eq!(t.active, 10, "the eleventh tab");
        t.on_action("tab:9", &mut ctx);
        assert_eq!(t.active, 9);
        t.on_action("tab:11", &mut ctx);
        assert_eq!(t.active, 9, "no such tab");
        t.on_action("2", &mut ctx);
        assert_eq!(t.active, 1);
    }

    #[test]
    fn alt_keys_switch_tabs() {
        let mut ctx = test_ctx();
        let (mut t, keys) = tabs([false, false, false]);
        t.on_key(alt(KeyCode::Right), &mut ctx);
        assert_eq!(t.active, 1);
        t.on_key(alt(KeyCode::Left), &mut ctx);
        t.on_key(alt(KeyCode::Left), &mut ctx);
        assert_eq!(t.active, 2, "wraps around");
        t.on_key(alt(KeyCode::Char('1')), &mut ctx);
        assert_eq!(t.active, 0);
        t.on_key(alt(KeyCode::Char('9')), &mut ctx);
        assert_eq!(t.active, 0, "no such tab");
        t.on_key(alt(KeyCode::Tab), &mut ctx);
        assert_eq!(t.active, 1);
        t.on_key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::ALT | KeyModifiers::SHIFT), &mut ctx);
        assert_eq!(t.active, 0);
        assert!(keys.borrow().is_empty(), "a tab that isn't typing never sees the switching keys");
        // other keys go to the active tab
        assert!(matches!(t.on_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE), &mut ctx), Handled::No));
        assert!(matches!(t.on_key(alt(KeyCode::Char('b')), &mut ctx), Handled::No));
        assert_eq!(*keys.borrow(), [KeyCode::Char('x'), KeyCode::Char('b')]);
    }

    #[test]
    fn a_typing_tab_gets_alt_arrows_and_digits_first() {
        let mut ctx = test_ctx();
        let (mut t, keys) = tabs([true, false, false]);
        // word left in an input, Alt+2 in a shell: not a tab switch
        assert!(matches!(t.on_key(alt(KeyCode::Left), &mut ctx), Handled::Yes));
        assert!(matches!(t.on_key(alt(KeyCode::Char('2')), &mut ctx), Handled::Yes));
        assert_eq!(t.active, 0);
        assert_eq!(*keys.borrow(), [KeyCode::Left, KeyCode::Char('2')]);
        // Alt+Tab still leaves a typing tab
        t.on_key(alt(KeyCode::Tab), &mut ctx);
        assert_eq!(t.active, 1);
        assert_eq!(keys.borrow().len(), 2);
    }

    /// A tab that records the typed messages it gets (its own type: `u32`).
    struct Inbox {
        id: usize,
        got: std::rc::Rc<std::cell::RefCell<Vec<(usize, u32)>>>,
    }

    impl Screen for Inbox {
        fn title(&self) -> String {
            "inbox".into()
        }
        fn draw(&mut self, _f: &mut Frame, _area: Rect, _ctx: &Ctx) {}
        fn on_key(&mut self, _key: KeyEvent, _ctx: &mut Ctx) -> Handled {
            Handled::No
        }
        fn on_msg(&mut self, msg: Msg, _ctx: &mut Ctx) {
            assert_eq!(msg.route, "", "the tab sees its messages without the prefix");
            if let Ok(n) = msg.take::<u32>() {
                self.got.borrow_mut().push((self.id, n));
            }
        }
    }

    #[test]
    fn typed_messages_find_their_tab() {
        let mut ctx = test_ctx();
        let got = std::rc::Rc::new(std::cell::RefCell::new(vec![]));
        let list = (0..3).map(|id| Tab::new(format!("t{id}"), "t", Box::new(Inbox { id, got: got.clone() }) as Box<dyn Screen>)).collect();
        let mut t = Tabs::new(list);
        assert!(t.on_msg(Msg::new("tab2:", 7u32), &mut ctx).is_none());
        assert!(t.on_msg(Msg::new(Tabs::prefix(0), 8u32), &mut ctx).is_none());
        // a message without a tab prefix is the container's own
        let own = t.on_msg(Msg::new("", 9u32), &mut ctx).expect("the container's");
        assert_eq!(own.take::<u32>().ok(), Some(9));
        assert_eq!(*got.borrow(), [(2, 7), (0, 8)]);
        // a modal answer comes back the same way: the reply remembers the tab that asked
        t.call(1, &mut ctx, |_, c| c.confirm(crate::core::Reply::yes(|yes| if yes { 1u32 } else { 0 }), "t", "m", false));
        let Some(crate::core::Request::Modal(crate::core::Modal::Confirm { key, .. })) = ctx.requests.pop() else { panic!("a confirm") };
        let answer = key.msg(Value::Bool(true)).expect("a typed reply");
        assert!(t.on_msg(answer, &mut ctx).is_none());
        assert_eq!(got.borrow().last(), Some(&(1, 1)));
    }
}
