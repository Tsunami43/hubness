//! Agents (harness CLIs): availability, the Harness page, MCP servers, extensions and skills
//! (`packages/shared/src/agents.ts`).
//!
//! Optional fields follow what the servers emit: `x: T | null` is a plain `Option` (always
//! sent, `null` when absent); `x?: T` is an `Option` left out when `None`; `x?: T | null`
//! where the UI tells "not reported" (absent) from "unknown" (`null`) is a [`Nullable`].

use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer, Serialize};

use crate::js_number;

/// Agent kind: id of an agent registered on the server (see `GET /api/agents`).
pub type AgentKind = String;

/// A field that can be absent (`None`), `null` (`Some(None)`) or set (`Some(Some(v))`).
/// Declare it with `#[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "nullable")]`.
pub type Nullable<T> = Option<Option<T>>;

/// Deserializer of a [`Nullable`] field: a present `null` stays `Some(None)`.
pub fn nullable<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Nullable<T>, D::Error> {
    Option::<T>::deserialize(d).map(Some)
}

/// How the UI offers models of an agent: a short labelled list (`options`) or a searchable
/// list of ids with free input (`search`).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ModelStyle {
    Options,
    Search,
    /// A value this build doesn't know (a newer hub): read, never sent.
    #[serde(other)]
    Unknown,
}

/// One agent in pickers (`GET /api/agents`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AgentInfo {
    pub kind: AgentKind,
    pub label: String,
    pub available: bool,
    /// CLI version or the reason it is unavailable.
    pub detail: String,
    /// Installed version (null — not installed or unknown).
    #[serde(default)]
    pub version: Option<String>,
    /// Signed in (null — not known without a full check, or not installed).
    #[serde(default)]
    pub signed_in: Option<bool>,
    pub model_style: ModelStyle,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AgentsResponse {
    /// Registered agents in UI order.
    pub agents: Vec<AgentInfo>,
    /// Agent preselected for a new session.
    pub default_kind: AgentKind,
}

/// `GET /api/agents/:kind/models`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentModelsResponse {
    pub models: Vec<String>,
    /// Labels and descriptions, when the agent provides them (modelStyle: options).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<Vec<ModelOption>>,
}

// ---------- Harness: versions, subscriptions, accounts ----------

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum HarnessActionId {
    Install,
    Update,
    Login,
    LoginConsole,
    Logout,
    /// A value this build doesn't know (a newer hub): read, never sent.
    #[serde(other)]
    Unknown,
}

impl HarnessActionId {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Install => "install",
            Self::Update => "update",
            Self::Login => "login",
            Self::LoginConsole => "login-console",
            Self::Logout => "logout",
            Self::Unknown => "unknown",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "install" => Self::Install,
            "update" => Self::Update,
            "login" => Self::Login,
            "login-console" => Self::LoginConsole,
            "logout" => Self::Logout,
            _ => return None,
        })
    }
}

/// Harness action: install, update, login, logout.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HarnessAction {
    pub id: HarnessActionId,
    /// Command to show and copy.
    pub command: String,
    /// false — needs root: the hub only shows the command.
    pub runnable: bool,
    /// true — in the built-in terminal (login via link/code, install progress).
    pub interactive: bool,
}

/// Harness account: the agent login, or a provider credential (accountMode: providers).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HarnessAccount {
    pub id: String,
    pub label: String,
    /// email, login method, etc.
    pub detail: Option<String>,
    pub logged_in: bool,
    pub active: bool,
    /// providers mode: provider id (openai, openrouter…).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_name: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum VersionStatus {
    UpToDate,
    UpdateAvailable,
    NotInstalled,
    /// Not known — also a status this build doesn't know (a newer hub).
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HarnessVersion {
    pub installed: Option<String>,
    pub latest: Option<String>,
    pub status: VersionStatus,
    /// Where it was installed from and where we get the latest version (npm, pacman…).
    pub source: String,
    pub update_command: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LimitWindow {
    /// CLI limit kind (weekly_all, weekly_scoped:Fable, session…) or a rate-limit window id
    /// (seven_day, five_hour).
    pub id: String,
    /// session (5-hour) | daily | weekly | monthly — from the CLI; absent for old window ids.
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "nullable")]
    pub group: Nullable<String>,
    /// What the limit covers besides "all models": a model (Fable) or a surface.
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "nullable")]
    pub scope: Nullable<String>,
    /// 0–100
    #[serde(serialize_with = "js_number")]
    pub utilization: f64,
    pub resets_at: Option<String>,
}

/// A model the agent offers: id to pass to the agent, label and description as the agent shows them.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModelOption {
    /// `default` stands for the agent's own default (no model passed).
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Full model id behind an alias (opus → claude-opus-5-5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved: Option<String>,
}

impl ModelOption {
    /// A model known by its id only.
    pub fn plain(id: impl Into<String>) -> Self {
        let id = id.into();
        ModelOption { label: id.clone(), id, description: None, resolved: None }
    }
}

/// Agent login as the harness reports it; every field but loggedIn is optional detail. A
/// field left out means the agent doesn't report it; `null` — it does, but it is unknown.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HarnessAuth {
    pub logged_in: bool,
    /// claude.ai, api key, ChatGPT / auth.json…
    pub method: Option<String>,
    /// Subscription / plan name to show (Max 20x, Pro…).
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "nullable")]
    pub plan: Nullable<String>,
    /// Extra plan detail (display name of the plan).
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "nullable")]
    pub plan_detail: Nullable<String>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "nullable")]
    pub email: Nullable<String>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "nullable")]
    pub org: Nullable<String>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "nullable")]
    pub expires_at: Nullable<String>,
    /// Paid usage beyond the plan is enabled.
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "nullable")]
    pub extra_usage: Nullable<bool>,
}

/// How the hub talks to the agent.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum HarnessProtocol {
    Acp,
    Cli,
    /// A value this build doesn't know (a newer hub): read, never sent.
    #[serde(other)]
    Unknown,
}

/// single — one agent login (sign in / out); providers — model provider credentials.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum AccountMode {
    Single,
    Providers,
    /// A value this build doesn't know (a newer hub): read, never sent.
    #[serde(other)]
    Unknown,
}

/// Usage stats the CLI reports about itself.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HarnessUsage {
    pub sessions: Option<i64>,
    pub prompts: Option<i64>,
    pub tokens: Option<String>,
}

/// One harness (agent CLI) as the Harness page shows it (`HarnessInfo`, with the fields of
/// `HarnessCommon` inline). The page renders by capabilities, never by agent kind.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct HarnessInfo {
    pub kind: AgentKind,
    pub label: String,
    pub protocol: HarnessProtocol,
    /// The hub pins the agent (adapter) version: updates are a separate checked change.
    pub pinned: bool,
    pub version: HarnessVersion,
    pub actions: Vec<HarnessAction>,
    pub accounts: Vec<HarnessAccount>,
    pub auth: Option<HarnessAuth>,
    pub account_mode: AccountMode,
    /// Subscription limits; null — the agent doesn't report them, [] — none seen yet.
    pub limits: Option<Vec<LimitWindow>>,
    /// When the limits were obtained.
    pub limits_as_of: Option<String>,
    pub models: Vec<ModelOption>,
    /// The agent's own default model; null — its built-in default.
    pub default_model: Option<String>,
    /// The default model can be set from the hub: options — pick one of models; search — any id; null — no.
    pub default_model_edit: Option<ModelStyle>,
    pub usage: Option<HarnessUsage>,
}

/// `GET /api/harness` — every harness at once.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct HarnessResponse {
    pub harness: Vec<HarnessInfo>,
    pub checked_at: String,
}

/// `GET /api/harness/:kind` — one harness.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct HarnessOneResponse {
    pub info: HarnessInfo,
    pub checked_at: String,
}

/// `POST /api/harness/:kind/accounts/:provider/:account/:op`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AccountOpResult {
    pub ok: bool,
    pub output: String,
}

// ---------- Harness: MCP servers ----------

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[serde(rename_all = "lowercase")]
pub enum McpTransport {
    Stdio,
    Http,
    Sse,
    /// A value this build doesn't know (a newer hub): read, never sent.
    #[serde(other)]
    Unknown,
}

impl McpTransport {
    pub const ALL: [McpTransport; 3] = [Self::Stdio, Self::Http, Self::Sse];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stdio => "stdio",
            Self::Http => "http",
            Self::Sse => "sse",
            Self::Unknown => "unknown",
        }
    }
}

/// user — the agent's own user config; project — a project's config (shown, never written).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum McpScope {
    User,
    Project,
    /// A value this build doesn't know (a newer hub): read, never sent.
    #[serde(other)]
    Unknown,
}

/// Where an agent has a server, as a matrix cell: `McpScope | 'builtin'`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum McpAgentScope {
    User,
    Project,
    Builtin,
    /// A value this build doesn't know (a newer hub): read, never sent.
    #[serde(other)]
    Unknown,
}

impl From<McpScope> for McpAgentScope {
    fn from(s: McpScope) -> Self {
        match s {
            McpScope::User => Self::User,
            McpScope::Project => Self::Project,
            McpScope::Unknown => Self::Unknown,
        }
    }
}

/// Where one agent has a server: its scope, file and whether the agent has it turned on.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct McpEntry {
    pub agent: AgentKind,
    pub scope: McpScope,
    /// The config file the definition comes from.
    pub source: String,
    pub enabled: bool,
}

/// One MCP server, as a row of the matrix. Secrets never leave the server: `env` and
/// `headers` list the variable / header names only.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct McpServerInfo {
    pub name: String,
    pub transport: McpTransport,
    pub command: Option<String>,
    pub args: Vec<String>,
    /// Environment variable names (values are not sent).
    pub env: Vec<String>,
    pub url: Option<String>,
    /// Header names (values are not sent).
    pub headers: Vec<String>,
    /// The hub's own server, attached to hub sessions by the hub: read-only.
    pub built_in: bool,
    /// Per agent: the scope it has the server in (user wins over project), builtin, or null.
    pub agents: BTreeMap<AgentKind, Option<McpAgentScope>>,
    pub entries: Vec<McpEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct McpAgentInfo {
    pub kind: AgentKind,
    pub label: String,
    /// The hub can write this agent's MCP config.
    pub supported: bool,
    /// The user config file the hub writes (null when unsupported).
    pub config_path: Option<String>,
    /// The transports the agent's config can hold.
    pub transports: Vec<McpTransport>,
    /// Why it is unsupported, or why its config can't be read (it is then left alone).
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct McpResponse {
    pub servers: Vec<McpServerInfo>,
    pub agents: Vec<McpAgentInfo>,
}

/// A server to add to (or replace in) the selected agents' user configs.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct McpServerInput {
    pub name: String,
    pub transport: McpTransport,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headers: Option<BTreeMap<String, String>>,
    pub agents: Vec<AgentKind>,
}

// ---------- Harness: extensions (skills, rules, subagents, commands, plugins) ----------

/// user — the user's own folder; project — the project; plugin — an installed plugin.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[serde(rename_all = "lowercase")]
pub enum ExtensionScope {
    User,
    Project,
    Plugin,
    /// A value this build doesn't know (a newer hub): read, never sent.
    #[serde(other)]
    Unknown,
}

impl ExtensionScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Project => "project",
            Self::Plugin => "plugin",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SkillInfo {
    pub name: String,
    pub description: String,
    pub path: String,
    pub scope: ExtensionScope,
}

/// A rules / memory file the agent reads (CLAUDE.md, AGENTS.md…), listed even when missing.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RulesFileInfo {
    pub label: String,
    pub path: String,
    pub scope: ExtensionScope,
    pub exists: bool,
    pub size: u64,
    /// The beginning of the file.
    pub preview: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SubagentInfo {
    pub name: String,
    pub description: String,
    pub model: Option<String>,
    pub path: String,
    pub scope: ExtensionScope,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CommandInfo {
    pub name: String,
    pub description: String,
    pub path: String,
    pub scope: ExtensionScope,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PluginInfo {
    pub name: String,
    pub version: Option<String>,
    pub enabled: bool,
    pub path: String,
    pub scope: ExtensionScope,
}

/// What an agent is extended with, read from its own folders (and the project's).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HarnessExtensions {
    pub kind: AgentKind,
    pub skills: Vec<SkillInfo>,
    pub rules: Vec<RulesFileInfo>,
    pub agents: Vec<SubagentInfo>,
    pub commands: Vec<CommandInfo>,
    pub plugins: Vec<PluginInfo>,
    /// How plugins of this agent are installed (commands or a config snippet); None — the
    /// hub reads none.
    #[serde(rename = "pluginsHowTo", default)]
    pub plugins_how_to: Option<String>,
    /// The folders a new subagent / command of this agent is written to (a hub before 0.5
    /// doesn't send them: none).
    #[serde(default)]
    pub targets: HarnessExtensionTargets,
}

/// Where new subagents and commands of an agent go.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct HarnessExtensionTargets {
    pub agents: ExtensionTargets,
    pub commands: ExtensionTargets,
}

/// Where a new file goes per scope; None — the agent reads none there (Codex has no
/// subagents), and `project` also without a project picked.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExtensionTargets {
    pub user: Option<String>,
    pub project: Option<String>,
}

/// A rules file (`GET|PUT /api/harness/:kind/rules`) or an extension file (`GET …/file`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RulesFileContent {
    pub path: String,
    pub exists: bool,
    pub content: String,
}

/// Every agent's extensions at once (`GET /api/harness/extensions`), agents in UI order.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HarnessExtensionsAll {
    pub agents: Vec<HarnessExtensions>,
}

// ---------- Harness: MCP catalog (the official MCP Registry, proxied by the hub) ----------

/// An environment variable or header an install option asks for.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct McpCatalogVar {
    pub name: String,
    pub description: String,
    pub required: bool,
    /// A secret: entered in a masked field, written only into the agents' configs.
    pub secret: bool,
    /// A prefilled value or template from the registry (e.g. `Bearer {token}`).
    pub value: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum McpInstallKind {
    Npm,
    Pypi,
    Docker,
    Remote,
    /// A value this build doesn't know (a newer hub): read, never sent.
    #[serde(other)]
    Unknown,
}

/// One way to run a catalog server, ready for `POST /api/harness/mcp`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct McpInstallOption {
    pub kind: McpInstallKind,
    pub transport: McpTransport,
    pub command: Option<String>,
    pub args: Vec<String>,
    pub url: Option<String>,
    pub env: Vec<McpCatalogVar>,
    pub headers: Vec<McpCatalogVar>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct McpCatalogEntry {
    /// The registry id (e.g. io.github.upstash/context7).
    pub id: String,
    pub title: String,
    pub description: String,
    pub version: Option<String>,
    pub repository: Option<String>,
    pub website: Option<String>,
    /// A short config name for the server (letters, digits, - and _).
    pub suggested_name: String,
    /// Installable options (stdio packages from npm / PyPI / Docker, and remotes); may be empty.
    pub options: Vec<McpInstallOption>,
}

/// popular — the hub's built-in list (an empty search); registry — the MCP Registry.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum McpCatalogSource {
    Popular,
    Registry,
    /// A value this build doesn't know (a newer hub): read, never sent.
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct McpCatalogResponse {
    pub entries: Vec<McpCatalogEntry>,
    /// Pass as ?cursor= for the next page (null — no more).
    pub next_cursor: Option<String>,
    pub source: McpCatalogSource,
}

// ---------- Harness: skills across the agents ----------

/// user — the agent's own skills folder (writable); project / plugin — shown, read-only.
pub type SkillScope = ExtensionScope;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SkillEntry {
    pub agent: AgentKind,
    pub scope: SkillScope,
    /// The skill folder.
    pub path: String,
}

/// A skill (a folder with SKILL.md, keyed by the folder name), as a row of the matrix.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SkillRow {
    pub name: String,
    pub description: String,
    /// Per agent: the scope it has the skill in (user wins over project, project over plugin), or null.
    pub agents: BTreeMap<AgentKind, Option<SkillScope>>,
    pub entries: Vec<SkillEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SkillAgentInfo {
    pub kind: AgentKind,
    pub label: String,
    /// The hub can write this agent's skills.
    pub supported: bool,
    /// The user skills folder the hub writes (null when unsupported).
    pub dir: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SkillsResponse {
    pub skills: Vec<SkillRow>,
    pub agents: Vec<SkillAgentInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SkillFile {
    /// Relative to the skill folder.
    pub path: String,
    pub size: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SkillContent {
    pub name: String,
    pub agent: AgentKind,
    pub scope: SkillScope,
    /// The skill folder.
    pub path: String,
    /// SKILL.md as text.
    pub content: String,
    pub files: Vec<SkillFile>,
}

/// A new skill: SKILL.md with name / description frontmatter and the body.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SkillCreateInput {
    pub name: String,
    pub description: String,
    pub body: String,
    pub agents: Vec<AgentKind>,
    /// Replace an existing different skill of the same name (the old one goes to the hub trash).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replace: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SkillImportFound {
    pub name: String,
    pub description: String,
    /// The folder inside the repository.
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SkillImportPreview {
    /// Pass to `POST /api/harness/skills/import` (valid for a limited time).
    pub id: String,
    /// The URL that was cloned.
    pub url: String,
    pub skills: Vec<SkillImportFound>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SkillImportInput {
    pub id: String,
    pub skills: Vec<String>,
    pub agents: Vec<AgentKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replace: Option<bool>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn nullable_keeps_absent_apart_from_null() {
        let auth = HarnessAuth { logged_in: true, method: None, plan: Some(None), email: Some(Some("a@b".into())), ..Default::default() };
        let v = serde_json::to_value(&auth).unwrap();
        assert_eq!(v, json!({ "loggedIn": true, "method": null, "plan": null, "email": "a@b" }));
        let back: HarnessAuth = serde_json::from_value(v).unwrap();
        assert_eq!(back, auth);
        let bare: HarnessAuth = serde_json::from_value(json!({ "loggedIn": false, "method": null })).unwrap();
        assert_eq!((bare.plan, bare.extra_usage), (None, None));
    }

    #[test]
    fn enums_and_numbers_as_in_shared() {
        let a = HarnessAction { id: HarnessActionId::LoginConsole, command: "x".into(), runnable: true, interactive: true };
        assert_eq!(serde_json::to_value(&a).unwrap()["id"], "login-console");
        assert_eq!(serde_json::to_value(VersionStatus::UpdateAvailable).unwrap(), "update-available");
        let w = LimitWindow { id: "seven_day".into(), group: None, scope: None, utilization: 40.0, resets_at: None };
        assert_eq!(serde_json::to_string(&w).unwrap(), r#"{"id":"seven_day","utilization":40,"resetsAt":null}"#);
        let row = McpServerInfo {
            name: "hub".into(),
            transport: McpTransport::Stdio,
            command: None,
            args: vec![],
            env: vec![],
            url: None,
            headers: vec![],
            built_in: true,
            agents: [("codex".to_string(), Some(McpAgentScope::Builtin)), ("grok".to_string(), None)].into(),
            entries: vec![],
        };
        let v = serde_json::to_value(&row).unwrap();
        assert_eq!((v["builtIn"].clone(), v["agents"].clone()), (json!(true), json!({ "codex": "builtin", "grok": null })));
    }

    // The shapes a v0.4.9 hub answers with (`packages/shared/src/agents.ts` at that tag): the
    // TUI opens hubs of other versions, so a field added later must not be required.
    #[test]
    fn a_v0_4_9_hubs_agents_decode() {
        let v = json!({
            "agents": [
                { "kind": "claude-code", "label": "Claude Code", "available": true, "detail": "2.1.0", "version": "2.1.0", "signedIn": true, "modelStyle": "options" },
                { "kind": "opencode", "label": "OpenCode", "available": false, "detail": "not installed", "version": null, "signedIn": null, "modelStyle": "search" }
            ],
            "defaultKind": "claude-code"
        });
        let a: AgentsResponse = serde_json::from_value(v).unwrap();
        assert_eq!((a.agents.len(), a.default_kind.as_str(), a.agents[1].model_style), (2, "claude-code", ModelStyle::Search));
    }

    #[test]
    fn a_v0_4_9_hubs_harness_decodes() {
        let v = json!({
            "checkedAt": "2026-11-20T10:00:00.000Z",
            "info": {
                "kind": "claude-code", "label": "Claude Code", "protocol": "cli", "pinned": false,
                "version": { "installed": "2.1.0", "latest": "2.2.0", "status": "update-available", "source": "npm", "updateCommand": "npm i -g x" },
                "actions": [
                    { "id": "update", "command": "npm i -g x", "runnable": true, "interactive": true },
                    { "id": "login-console", "command": "claude /login", "runnable": true, "interactive": true }
                ],
                "accounts": [{ "id": "main", "label": "me@example.com", "detail": null, "loggedIn": true, "active": true }],
                "auth": { "loggedIn": true, "method": "claude.ai", "plan": "Max", "planDetail": null, "email": "me@example.com", "org": null, "expiresAt": null, "extraUsage": false },
                "accountMode": "single",
                "limits": [
                    { "id": "weekly_all", "group": "weekly", "scope": null, "utilization": 41, "resetsAt": "2026-11-24T00:00:00.000Z" },
                    { "id": "five_hour", "utilization": 12.5, "resetsAt": null }
                ],
                "limitsAsOf": "2026-11-20T09:58:00.000Z",
                "models": [{ "id": "default", "label": "Default" }, { "id": "opus", "label": "Opus", "description": "Most capable", "resolved": "claude-opus-5-5" }],
                "defaultModel": null, "defaultModelEdit": "options",
                "usage": { "sessions": 12, "prompts": 340, "tokens": "1.2M" }
            }
        });
        let h: HarnessOneResponse = serde_json::from_value(v).unwrap();
        assert_eq!(
            (h.info.actions.len(), h.info.version.status, h.info.limits.as_ref().map(Vec::len)),
            (2, VersionStatus::UpdateAvailable, Some(2))
        );
        // an agent that reports less: no auth, limits or usage
        let bare = json!({
            "checkedAt": "2026-11-20T10:00:00.000Z",
            "info": {
                "kind": "grok", "label": "Grok", "protocol": "acp", "pinned": true,
                "version": { "installed": null, "latest": null, "status": "not-installed", "source": "—", "updateCommand": null },
                "actions": [], "accounts": [], "auth": null, "accountMode": "providers", "limits": null, "limitsAsOf": null,
                "models": [], "defaultModel": null, "defaultModelEdit": null, "usage": null
            }
        });
        assert!(serde_json::from_value::<HarnessOneResponse>(bare).is_ok());
    }

    #[test]
    fn a_v0_4_9_hubs_mcp_matrix_decodes() {
        let v = json!({
            "servers": [
                { "name": "hubness", "transport": "stdio", "command": null, "args": [], "env": [], "url": null, "headers": [], "builtIn": true,
                  "agents": { "claude-code": "builtin", "codex": "builtin" }, "entries": [] },
                { "name": "docs", "transport": "http", "command": null, "args": [], "env": [], "url": "https://docs.example/mcp", "headers": ["Authorization"],
                  "builtIn": false, "agents": { "claude-code": "user", "codex": null },
                  "entries": [{ "agent": "claude-code", "scope": "user", "source": "/home/u/.claude.json", "enabled": true }] }
            ],
            "agents": [
                { "kind": "claude-code", "label": "Claude Code", "supported": true, "configPath": "/home/u/.claude.json", "transports": ["stdio", "http", "sse"], "error": null },
                { "kind": "codex", "label": "Codex", "supported": true, "configPath": "/home/u/.codex/config.toml", "transports": ["stdio"], "error": null }
            ]
        });
        let m: McpResponse = serde_json::from_value(v).unwrap();
        assert_eq!((m.servers.len(), m.agents.len(), m.servers[1].agents["claude-code"]), (2, 2, Some(McpAgentScope::User)));
    }

    #[test]
    fn a_v0_4_9_hubs_skills_decode() {
        let v = json!({
            "skills": [{
                "name": "review", "description": "Review a diff",
                "agents": { "claude-code": "user", "codex": null },
                "entries": [{ "agent": "claude-code", "scope": "user", "path": "/home/u/.claude/skills/review" }]
            }],
            "agents": [
                { "kind": "claude-code", "label": "Claude Code", "supported": true, "dir": "/home/u/.claude/skills" },
                { "kind": "grok", "label": "Grok", "supported": false, "dir": null }
            ]
        });
        let s: SkillsResponse = serde_json::from_value(v).unwrap();
        assert_eq!((s.skills.len(), s.agents.len()), (1, 2));
    }

    #[test]
    fn a_v0_4_9_hubs_extensions_decode() {
        // no `pluginsHowTo` and no `targets`: both came with 0.5
        let v = json!({
            "kind": "claude-code",
            "skills": [{ "name": "review", "description": "Review a diff", "path": "/home/u/.claude/skills/review", "scope": "user" }],
            "rules": [{ "label": "CLAUDE.md", "path": "/home/u/.claude/CLAUDE.md", "scope": "user", "exists": true, "size": 120, "preview": "# Rules" }],
            "agents": [{ "name": "tester", "description": "Runs tests", "model": null, "path": "/home/u/.claude/agents/tester.md", "scope": "user" }],
            "commands": [{ "name": "ship", "description": "", "path": "/p/.claude/commands/ship.md", "scope": "project" }],
            "plugins": [{ "name": "lint", "version": "1.0.0", "enabled": true, "path": "/home/u/.claude/plugins/lint", "scope": "plugin" }]
        });
        let e: HarnessExtensions = serde_json::from_value(v).unwrap();
        assert_eq!((e.skills.len(), e.plugins_how_to, e.targets), (1, None, HarnessExtensionTargets::default()));
    }

    // A newer hub may name a value this build doesn't know: it is read as `Unknown`, the rest
    // of the answer (and the screen) stays.
    #[test]
    fn values_of_a_newer_hub_are_read_as_unknown() {
        assert_eq!(serde_json::from_value::<ModelStyle>(json!("tree")).unwrap(), ModelStyle::Unknown);
        assert_eq!(serde_json::from_value::<HarnessActionId>(json!("repair")).unwrap(), HarnessActionId::Unknown);
        assert_eq!(serde_json::from_value::<VersionStatus>(json!("yanked")).unwrap(), VersionStatus::Unknown);
        assert_eq!(serde_json::from_value::<HarnessProtocol>(json!("mcp")).unwrap(), HarnessProtocol::Unknown);
        assert_eq!(serde_json::from_value::<AccountMode>(json!("teams")).unwrap(), AccountMode::Unknown);
        assert_eq!(serde_json::from_value::<McpTransport>(json!("ws")).unwrap(), McpTransport::Unknown);
        assert_eq!(serde_json::from_value::<McpScope>(json!("managed")).unwrap(), McpScope::Unknown);
        assert_eq!(serde_json::from_value::<McpAgentScope>(json!("managed")).unwrap(), McpAgentScope::Unknown);
        assert_eq!(serde_json::from_value::<ExtensionScope>(json!("managed")).unwrap(), ExtensionScope::Unknown);
        assert_eq!(serde_json::from_value::<McpInstallKind>(json!("cargo")).unwrap(), McpInstallKind::Unknown);
        assert_eq!(serde_json::from_value::<McpCatalogSource>(json!("curated")).unwrap(), McpCatalogSource::Unknown);
        // the known values are untouched, and no writable list offers the unknown one
        assert_eq!(serde_json::from_value::<McpTransport>(json!("sse")).unwrap(), McpTransport::Sse);
        assert!(!McpTransport::ALL.contains(&McpTransport::Unknown));
        assert_eq!(HarnessActionId::parse("unknown"), None);
        let agents: AgentsResponse = serde_json::from_value(json!({
            "agents": [{ "kind": "x", "label": "X", "available": true, "detail": "1", "modelStyle": "tree" }],
            "defaultKind": "x"
        }))
        .unwrap();
        assert_eq!(agents.agents[0].model_style, ModelStyle::Unknown);
    }
}
