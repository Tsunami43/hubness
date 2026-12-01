//! A group of projects (the web app's group page): Sessions, Repositories, Shell, SSH and Settings

use crossterm::event::KeyEvent;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use serde_json::Value;

pub mod repos;
pub mod sessions;
pub mod settings;
pub mod shell;

use super::tabs::{Tab, Tabs};
use crate::core::{Action, Ctx, Handled, Msg, Screen};
use crate::ui::Theme;

pub struct GroupScreen {
    id: String,
    group: Value,
    tabs: Tabs,
}

impl GroupScreen {
    pub fn new(id: &str) -> Self {
        let tabs = vec![
            Tab::new("sessions", "Sessions", Box::new(sessions::tab(id))),
            Tab::new("repos", "Repositories", Box::new(repos::ReposTab::new(id))),
            Tab::new("shell", "Shell", Box::new(shell::tab(id))),
            Tab::new("ssh", "SSH", Box::new(crate::screens::ssh::Bindings::group(id))),
            Tab::new("settings", "Settings", Box::new(settings::SettingsTab::new(id))),
            Tab::new("git-access", "Git access", Box::new(crate::screens::git_logins::GitLogins::group(id))),
            Tab::new("mcp", "MCP", Box::new(crate::screens::project_mcp::McpBindings::group(id))),
        ];
        Self { id: id.to_string(), group: Value::Null, tabs: Tabs::new(tabs) }
    }
}

impl Screen for GroupScreen {
    fn title(&self) -> String {
        self.group["name"].as_str().unwrap_or("Group").to_string()
    }

    fn on_show(&mut self, ctx: &mut Ctx) {
        ctx.get("group", format!("/groups/{}", self.id));
        self.tabs.on_show(ctx);
    }

    fn draw(&mut self, f: &mut Frame, area: Rect, ctx: &Ctx) {
        let t = Theme::get();
        let [head, body] = Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).areas(area);
        // the shared list is kept fresh by the tabs (rename, members)
        let p = ctx.shared.groups.iter().find(|g| g["id"] == self.id.as_str()).unwrap_or(&self.group);
        let repos = format!("  {} repositories", p["projectIds"].as_array().map(|a| a.len()).unwrap_or(0));
        let path = self.group["workspace"]["path"].as_str().or(p["folder"].as_str()).unwrap_or_default();
        f.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(format!(" {}", p["name"].as_str().unwrap_or("…")), t.bold()),
                Span::styled(format!("{repos}   {path}"), t.muted_style()),
            ])),
            head,
        );
        self.tabs.draw(f, body, ctx);
    }

    fn on_key(&mut self, k: KeyEvent, ctx: &mut Ctx) -> Handled {
        self.tabs.on_key(k, ctx)
    }

    fn on_task(&mut self, key: &str, result: anyhow::Result<Value>, ctx: &mut Ctx) {
        if let Some(result) = self.tabs.on_task(key, result, ctx)
            && key == "group"
            && let Some(v) = ctx.ok(result)
        {
            self.group = v;
        }
    }

    fn on_msg(&mut self, msg: Msg, ctx: &mut Ctx) {
        self.tabs.on_msg(msg, ctx);
    }

    fn on_stream(&mut self, key: &str, msg: Value, ctx: &mut Ctx) {
        self.tabs.on_stream(key, msg, ctx);
    }

    fn on_paste(&mut self, text: &str, ctx: &mut Ctx) {
        self.tabs.on_paste(text, ctx);
    }

    fn captures_text(&self) -> bool {
        self.tabs.captures_text()
    }

    fn actions(&self) -> Vec<Action> {
        self.tabs.actions()
    }

    fn tab_names(&self) -> Vec<String> {
        self.tabs.names()
    }

    fn help(&self) -> Option<String> {
        self.tabs.help()
    }

    fn on_click(&mut self, id: &str, ctx: &mut Ctx) {
        self.tabs.on_click(id, ctx);
    }

    fn on_mouse(&mut self, m: crossterm::event::MouseEvent, ctx: &mut Ctx) -> Handled {
        self.tabs.on_mouse(m, ctx)
    }

    fn mode(&self) -> Option<&'static str> {
        self.tabs.mode()
    }

    fn hints(&self) -> Vec<(String, String)> {
        self.tabs.hints()
    }

    fn on_action(&mut self, key: &str, ctx: &mut Ctx) {
        self.tabs.on_action(key, ctx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_group_screen_passes_its_tabs_answers_on() {
        crate::screens::tabs::forwarding::check(GroupScreen::new("g1"), |s, tabs| s.tabs = tabs);
    }
}
