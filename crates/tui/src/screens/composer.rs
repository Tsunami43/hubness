//! The new-session composer shared by Chats and the Sessions tabs of projects and groups:
//! the first message plus the agent, model and permission mode to start with.

use hubness_core::AgentModelsResponse;
use ratatui::text::Span;
use serde_json::{Value, json};

use super::session::MODES;
use crate::core::{Action, Ctx, Msg, Reply};
use crate::ui::Theme;
use crate::ui::input::TextInput;

/// The model picker's items: "Agent default", then the agent's labelled options (with their
/// descriptions when `describe`) or its plain model ids.
pub fn model_items(m: &AgentModelsResponse, describe: bool) -> Vec<(String, String)> {
    let mut items: Vec<(String, String)> = vec![(String::new(), "Agent default".into())];
    match &m.options {
        Some(opts) => items.extend(opts.iter().map(|o| {
            let desc = o.description.as_deref().filter(|_| describe).map(|d| format!(" — {d}")).unwrap_or_default();
            (o.id.clone(), format!("{}{desc}", o.label))
        })),
        None => items.extend(m.models.iter().map(|id| (id.clone(), id.clone()))),
    }
    items
}

/// The composer's own messages: its pickers' answers and the model list.
pub enum ComposerTask {
    Agent(Option<String>),
    Models(anyhow::Result<AgentModelsResponse>),
    Model(Option<String>),
    Mode(Option<String>),
}

pub struct NewSession {
    pub input: TextInput,
    pub agent: Option<String>,
    pub model: Option<String>,
    pub mode: Option<String>,
}

impl Default for NewSession {
    fn default() -> Self {
        Self { input: TextInput::multiline(), agent: None, model: None, mode: None }
    }
}

impl NewSession {
    /// The chosen agent or the hub default.
    pub fn agent(&self, ctx: &Ctx) -> String {
        self.agent.clone().unwrap_or_else(|| ctx.shared.default_kind())
    }

    /// The chosen permission mode or the hub default.
    pub fn mode(&self, ctx: &Ctx) -> String {
        self.mode.clone().unwrap_or_else(|| ctx.shared.settings["defaultPermission"].as_str().unwrap_or("ask").to_string())
    }

    /// Keys for agent, model and permission mode.
    pub fn actions() -> Vec<Action> {
        vec![Action::new("A", "Agent"), Action::new("m", "Model"), Action::new("o", "Permission mode")]
    }

    /// Handle one of `actions()`; false when the key is not the composer's.
    pub fn on_action(&mut self, key: &str, ctx: &mut Ctx) -> bool {
        match key {
            "A" => {
                let items = ctx
                    .shared
                    .agent_list()
                    .iter()
                    .map(|a| {
                        let ok = if a.available { "" } else { " (unavailable)" };
                        (a.kind.clone(), format!("{} — {}{ok}", a.label, a.detail))
                    })
                    .collect();
                ctx.pick(Reply::text(ComposerTask::Agent), "Agent", items);
            }
            "m" => {
                let kind = self.agent(ctx);
                ctx.call(move |c| async move { c.agent_models(&kind).await }, ComposerTask::Models);
            }
            "o" => ctx.pick(
                Reply::text(ComposerTask::Mode),
                "Permission mode",
                MODES.iter().map(|(id, l)| (id.to_string(), l.to_string())).collect(),
            ),
            _ => return false,
        }
        true
    }

    /// A message of the composer; `Err(msg)` when it is not the composer's (the screen's own).
    pub fn on_msg(&mut self, msg: Msg, ctx: &mut Ctx) -> Result<(), Msg> {
        match msg.take::<ComposerTask>()? {
            ComposerTask::Agent(Some(a)) => {
                self.agent = Some(a);
                self.model = None;
            }
            ComposerTask::Models(Ok(m)) => ctx.pick(Reply::text(ComposerTask::Model), "Model", model_items(&m, false)),
            ComposerTask::Models(Err(e)) => ctx.error(e),
            ComposerTask::Model(Some(m)) => self.model = (!m.is_empty()).then_some(m),
            ComposerTask::Mode(Some(m)) => self.mode = Some(m),
            ComposerTask::Agent(None) | ComposerTask::Model(None) | ComposerTask::Mode(None) => {}
        }
        Ok(())
    }

    /// The `POST /sessions` body (without the scope); `prompt` may be empty for a session
    /// that waits for its first message.
    pub fn body(&self, ctx: &Ctx, prompt: &str) -> Value {
        let mut agent = json!({ "kind": self.agent(ctx), "permissionMode": self.mode(ctx) });
        if let Some(m) = &self.model {
            agent["model"] = json!(m);
        }
        let mut body = json!({ "agent": agent });
        if !prompt.trim().is_empty() {
            body["prompt"] = json!(prompt);
        }
        body
    }

    /// "A agent  m model  o mode" for the settings line above the composer.
    pub fn settings_spans(&self, ctx: &Ctx) -> Vec<Span<'static>> {
        let t = Theme::get();
        let model = self.model.clone().unwrap_or_else(|| "default model".into());
        vec![
            Span::styled(" A ", t.key_style()),
            Span::raw(format!(" {}  ", self.agent(ctx))),
            Span::styled(" m ", t.key_style()),
            Span::raw(format!(" {model}  ")),
            Span::styled(" o ", t.key_style()),
            Span::raw(format!(" {}  ", self.mode(ctx))),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use hubness_core::ModelOption;

    #[test]
    fn model_items_come_from_options_or_plain_ids() {
        let plain = AgentModelsResponse { models: vec!["a/b".into(), "c".into()], options: None };
        assert_eq!(
            model_items(&plain, true),
            [("".to_string(), "Agent default".to_string()), ("a/b".into(), "a/b".into()), ("c".into(), "c".into())]
        );
        let labelled = AgentModelsResponse {
            models: vec!["opus".into()],
            options: Some(vec![ModelOption {
                id: "opus".into(),
                label: "Opus".into(),
                description: Some("Most capable".into()),
                resolved: None,
            }]),
        };
        assert_eq!(model_items(&labelled, true)[1], ("opus".to_string(), "Opus — Most capable".to_string()));
        assert_eq!(model_items(&labelled, false)[1], ("opus".to_string(), "Opus".to_string()));
    }

    #[test]
    fn the_composer_takes_its_own_messages_and_leaves_the_rest() {
        let mut ctx = crate::core::test_ctx();
        let mut new = NewSession::default();
        assert!(new.on_msg(Msg::new("", ComposerTask::Agent(Some("codex".into()))), &mut ctx).is_ok());
        assert!(new.on_msg(Msg::new("", ComposerTask::Model(Some("gpt".into()))), &mut ctx).is_ok());
        assert_eq!((new.agent.as_deref(), new.model.as_deref()), (Some("codex"), Some("gpt")));
        // another agent: its models are not the old one's
        assert!(new.on_msg(Msg::new("", ComposerTask::Agent(Some("grok".into()))), &mut ctx).is_ok());
        assert_eq!(new.model, None);
        // a cancelled picker changes nothing; an empty model is the agent's default
        assert!(new.on_msg(Msg::new("", ComposerTask::Agent(None)), &mut ctx).is_ok());
        assert!(new.on_msg(Msg::new("", ComposerTask::Model(Some(String::new()))), &mut ctx).is_ok());
        assert_eq!((new.agent.as_deref(), new.model.as_deref()), (Some("grok"), None));
        // the model list that can't be read is said, a message of the screen is handed back
        assert!(new.on_msg(Msg::new("", ComposerTask::Models(Err(anyhow::anyhow!("502: bad gateway")))), &mut ctx).is_ok());
        assert!(matches!(&ctx.status, Some((text, true)) if text.contains("502")));
        assert!(new.on_msg(Msg::new("", 5u32), &mut ctx).is_err());
    }
}
