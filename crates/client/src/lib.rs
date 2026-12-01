//! HTTP + SSE client of the hubness API, for Rust clients (the TUI). Works with either
//! server implementation: it only speaks the public `/api` contract.

use std::time::Duration;

use anyhow::bail;
use futures_util::StreamExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

use hubness_core::{
    AccountOpResult, AgentConfig, AgentModelsResponse, AgentsResponse, ApiError, AuthStatus, GitLoginInfo, GitLoginInput, GitLoginsOf,
    GlobalStreamMsg, HarnessActionId, HarnessExtensions, HarnessExtensionsAll, HarnessOneResponse, HarnessResponse, JobInfo, LoginResponse,
    McpCatalogResponse, McpResponse, McpServerInput, PermissionMode, Project, RulesFileContent, Session, SessionStreamMsg, SkillContent,
    SkillCreateInput, SkillImportInput, SkillImportPreview, SkillsResponse, SshBinding, SshConnection, SshTestResult,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::sync::mpsc;

pub use reqwest::Method;

/// The longest a request (not a stream) may take, answer included: a hub that stops
/// answering mid-request must not leave a screen "loading…" for good. Generous, as some
/// requests work for a while on the hub (a git push, an SSH test).
const REQUEST_TIMEOUT: Duration = Duration::from_secs(180);

/// The longest an upload may take (a large attachment over a slow link).
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(600);

/// How long a stream may stay silent before it counts as dead. The hub sends a keep-alive
/// every 25 s, so a longer silence is a connection that died without saying so (the laptop
/// slept, a NAT or VPN dropped it): the stream ends and its owner connects again.
const STREAM_IDLE: Duration = Duration::from_secs(90);

/// How much of a body an error message quotes.
const QUOTED: usize = 200;

/// A stream the hub refused to open: its HTTP status (404 — what it follows is gone).
/// The error of a stream's first message downcasts to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamRefused(pub u16);

impl std::fmt::Display for StreamRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "stream answered {}", self.0)
    }
}

impl std::error::Error for StreamRefused {}

/// The beginning of a body, for an error message: one line, at most `QUOTED` characters.
fn quoted(text: &str) -> String {
    let one_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.chars().count() > QUOTED { format!("{}…", one_line.chars().take(QUOTED).collect::<String>()) } else { one_line }
}

/// An error answer as `<status>: <message>`: the hub's `{error}`, else the start of the body
/// (a proxy's HTML page is not shown whole).
fn error_text(status: u16, body: &str) -> String {
    let msg = serde_json::from_str::<ApiError>(body).map(|e| e.error).unwrap_or_else(|_| quoted(body));
    format!("{status}: {msg}")
}

/// An answer of another shape than expected (a hub of another version): what serde missed,
/// then the start of the body.
fn shape_error(cause: &serde_json::Error, body: &str) -> anyhow::Error {
    anyhow::anyhow!("unexpected response ({cause}): {}", quoted(body))
}

#[derive(Clone)]
pub struct Client {
    base: String,
    http: reqwest::Client,
    /// The session token of a hub with accounts (sent as `Authorization: Bearer`).
    token: Arc<RwLock<Option<String>>>,
    /// Set when the hub answered 401: the session is gone, sign in again.
    unauthorized: Arc<AtomicBool>,
}

impl Client {
    /// `base` is the hub URL, e.g. `http://127.0.0.1:8787`; `token` — a session token from
    /// `login` when the hub has accounts.
    pub fn new(base: &str, token: Option<&str>) -> anyhow::Result<Self> {
        let http = reqwest::Client::builder().connect_timeout(Duration::from_secs(5)).user_agent("hubness-tui").build()?;
        Ok(Self {
            base: base.trim_end_matches('/').to_string(),
            http,
            token: Arc::new(RwLock::new(token.filter(|t| !t.is_empty()).map(String::from))),
            unauthorized: Arc::default(),
        })
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    /// Use another session token (`None` — signed out). Clones share it.
    pub fn set_token(&self, token: Option<String>) {
        *self.token.write().unwrap_or_else(|e| e.into_inner()) = token;
        self.unauthorized.store(false, Ordering::SeqCst);
    }

    pub fn token(&self) -> Option<String> {
        self.token.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Did a request get a 401 since the last call (the session expired or was revoked)?
    pub fn take_unauthorized(&self) -> bool {
        self.unauthorized.swap(false, Ordering::SeqCst)
    }

    fn url(&self, path: &str) -> String {
        format!("{}/api{path}", self.base)
    }

    fn request(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        let req = self.http.request(method, self.url(path));
        match self.token() {
            Some(t) => match reqwest::header::HeaderValue::from_str(&format!("Bearer {t}")) {
                Ok(mut v) => {
                    v.set_sensitive(true);
                    req.header(reqwest::header::AUTHORIZATION, v)
                }
                Err(_) => req,
            },
            None => req,
        }
    }

    async fn decode<T: DeserializeOwned>(&self, res: reqwest::Response) -> anyhow::Result<T> {
        if res.status() == reqwest::StatusCode::UNAUTHORIZED {
            self.unauthorized.store(true, Ordering::SeqCst);
        }
        Self::decode_plain(res).await
    }

    async fn decode_plain<T: DeserializeOwned>(res: reqwest::Response) -> anyhow::Result<T> {
        let status = res.status();
        let text = res.text().await?;
        if !status.is_success() {
            bail!("{}", error_text(status.as_u16(), &text));
        }
        serde_json::from_str(&text).map_err(|e| shape_error(&e, &text))
    }

    pub async fn get<T: DeserializeOwned>(&self, path: &str) -> anyhow::Result<T> {
        self.decode(self.request(reqwest::Method::GET, path).timeout(REQUEST_TIMEOUT).send().await?).await
    }

    /// A mutating request: always JSON, which also satisfies the hub's CSRF guard.
    pub async fn send<T: DeserializeOwned, B: Serialize>(&self, method: reqwest::Method, path: &str, body: &B) -> anyhow::Result<T> {
        self.decode(self.request(method, path).timeout(REQUEST_TIMEOUT).json(body).send().await?).await
    }

    pub async fn health(&self) -> anyhow::Result<()> {
        self.get::<Value>("/health").await.map(|_| ())
    }

    /// Does the hub ask for a sign-in, and who is signed in with the current token?
    pub async fn auth_status(&self) -> anyhow::Result<AuthStatus> {
        Self::decode_plain(self.request(reqwest::Method::GET, "/auth/status").timeout(REQUEST_TIMEOUT).send().await?).await
    }

    /// Sign in; on success the client uses the new session token (also returned).
    pub async fn login(&self, username: &str, password: &str) -> anyhow::Result<LoginResponse> {
        let body = json!({ "username": username, "password": password });
        let res: LoginResponse =
            Self::decode_plain(self.http.post(self.url("/auth/login")).timeout(REQUEST_TIMEOUT).json(&body).send().await?).await?;
        self.set_token(Some(res.token.clone()));
        Ok(res)
    }

    /// End the session on the hub and forget the token.
    pub async fn logout(&self) -> anyhow::Result<()> {
        let r = self.send::<Value, _>(reqwest::Method::POST, "/auth/logout", &json!({})).await.map(|_| ());
        self.set_token(None);
        r
    }

    pub async fn projects(&self) -> anyhow::Result<Vec<Project>> {
        self.get("/projects").await
    }

    /// Every active session (chats, project and group sessions), newest first.
    pub async fn sessions(&self) -> anyhow::Result<Vec<Session>> {
        self.get("/sessions?all=1").await
    }

    pub async fn default_agent(&self) -> anyhow::Result<String> {
        Ok(self.agents().await?.default_kind)
    }

    /// A new chat (or project session) with the agent; `prompt` starts the first turn.
    pub async fn create_session(
        &self,
        project_id: Option<&str>,
        agent: &str,
        mode: Option<PermissionMode>,
        prompt: Option<&str>,
    ) -> anyhow::Result<Session> {
        let agent = AgentConfig { kind: agent.to_string(), model: None, permission_mode: mode, account: None };
        let body = json!({ "projectId": project_id, "agent": agent, "prompt": prompt });
        self.send(reqwest::Method::POST, "/sessions", &body).await
    }

    pub async fn send_message(&self, session_id: &str, text: &str) -> anyhow::Result<Session> {
        self.send(reqwest::Method::POST, &format!("/sessions/{session_id}/messages"), &json!({ "text": text })).await
    }

    pub async fn stop(&self, session_id: &str) -> anyhow::Result<()> {
        self.send::<Value, _>(reqwest::Method::POST, &format!("/sessions/{session_id}/stop"), &json!({})).await.map(|_| ())
    }

    pub async fn approve(&self, session_id: &str, request_id: &str, allow: bool) -> anyhow::Result<()> {
        let body = json!({ "decision": if allow { "allow" } else { "deny" } });
        self.send::<Value, _>(reqwest::Method::POST, &format!("/sessions/{session_id}/approvals/{request_id}"), &body).await.map(|_| ())
    }

    /// Attach a file to the next message of a session (raw bytes; the name in X-Filename).
    pub async fn upload(&self, session_id: &str, name: &str, mime: &str, bytes: Vec<u8>) -> anyhow::Result<Value> {
        let encoded: String = name
            .bytes()
            .map(|b| if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") })
            .collect();
        let res = self
            .request(reqwest::Method::POST, &format!("/sessions/{session_id}/attachments"))
            .header("X-Hubness-Request", "1")
            .header("Content-Type", mime)
            .header("X-Filename", encoded)
            .timeout(UPLOAD_TIMEOUT)
            .body(bytes)
            .send()
            .await?;
        self.decode(res).await
    }

    // ---------- SSH connections (System → SSH) ----------

    /// The stored git logins (the secrets never leave the hub), each with its last check.
    pub async fn git_logins(&self) -> anyhow::Result<Vec<GitLoginInfo>> {
        self.get("/git-logins").await
    }

    /// A new login (host, username, kind and secret required).
    pub async fn create_git_login(&self, input: &GitLoginInput) -> anyhow::Result<GitLoginInfo> {
        self.send(reqwest::Method::POST, "/git-logins", input).await
    }

    /// Change a login: what is given changes, the secret is kept when left out.
    pub async fn update_git_login(&self, id: &str, input: &GitLoginInput) -> anyhow::Result<GitLoginInfo> {
        self.send(reqwest::Method::PATCH, &format!("/git-logins/{}", seg(id)), input).await
    }

    /// Ask the host whether it still accepts the login; refreshes the account name and picture.
    pub async fn check_git_login(&self, id: &str) -> anyhow::Result<GitLoginInfo> {
        self.send(reqwest::Method::POST, &format!("/git-logins/{}/check", seg(id)), &json!({})).await
    }

    /// The logins a project uses per host, and its own bindings.
    pub async fn project_git_logins(&self, project_id: &str) -> anyhow::Result<GitLoginsOf> {
        self.get(&format!("/projects/{}/git-logins", seg(project_id))).await
    }

    pub async fn list_ssh(&self) -> anyhow::Result<Vec<SshConnection>> {
        self.get("/ssh").await
    }

    /// A new connection: `input` holds name, host, port, username, description
    /// and, to import a key, `privateKey` (without it the hub generates an ed25519 key).
    pub async fn create_ssh(&self, input: &Value) -> anyhow::Result<SshConnection> {
        self.send(reqwest::Method::POST, "/ssh", input).await
    }

    /// Change some fields (a new host or port drops the pinned host keys).
    pub async fn update_ssh(&self, id: &str, patch: &Value) -> anyhow::Result<SshConnection> {
        self.send(reqwest::Method::PATCH, &format!("/ssh/{}", seg(id)), patch).await
    }

    pub async fn delete_ssh(&self, id: &str) -> anyhow::Result<()> {
        self.send::<Value, _>(reqwest::Method::DELETE, &format!("/ssh/{}", seg(id)), &json!({})).await.map(|_| ())
    }

    /// Connect once; the first success pins the server's host keys.
    pub async fn test_ssh(&self, id: &str) -> anyhow::Result<SshTestResult> {
        self.send(reqwest::Method::POST, &format!("/ssh/{}/test", seg(id)), &json!({})).await
    }

    pub async fn project_ssh(&self, project_id: &str) -> anyhow::Result<Vec<SshBinding>> {
        self.get(&format!("/projects/{}/ssh", seg(project_id))).await
    }

    /// Replace a project's connections: `(connection id, note)` in order.
    pub async fn set_project_ssh(&self, project_id: &str, bindings: &[(String, String)]) -> anyhow::Result<Vec<SshBinding>> {
        self.send(reqwest::Method::PUT, &format!("/projects/{}/ssh", seg(project_id)), &bindings_body(bindings)).await
    }

    pub async fn group_ssh(&self, group_id: &str) -> anyhow::Result<Vec<SshBinding>> {
        self.get(&format!("/groups/{}/ssh", seg(group_id))).await
    }

    /// Replace a group's connections: `(connection id, note)` in order.
    pub async fn set_group_ssh(&self, group_id: &str, bindings: &[(String, String)]) -> anyhow::Result<Vec<SshBinding>> {
        self.send(reqwest::Method::PUT, &format!("/groups/{}/ssh", seg(group_id)), &bindings_body(bindings)).await
    }

    pub async fn archive(&self, session_id: &str) -> anyhow::Result<Session> {
        self.send(reqwest::Method::POST, &format!("/sessions/{session_id}/archive"), &json!({})).await
    }

    // ---------- harness: agents, versions, accounts, models ----------

    /// The registered agents (cheap availability check) and the default one.
    pub async fn agents(&self) -> anyhow::Result<AgentsResponse> {
        self.get("/agents").await
    }

    /// The models an agent offers in the model picker.
    pub async fn agent_models(&self, kind: &str) -> anyhow::Result<AgentModelsResponse> {
        self.get(&format!("/agents/{}/models", seg(kind))).await
    }

    /// Every harness at once; `refresh` also re-checks the latest versions online.
    pub async fn harness_all(&self, refresh: bool) -> anyhow::Result<HarnessResponse> {
        self.get(&format!("/harness{}", if refresh { "?refresh=1" } else { "" })).await
    }

    /// One harness (the Harness page tab of an agent).
    pub async fn harness(&self, kind: &str, refresh: bool) -> anyhow::Result<HarnessOneResponse> {
        self.get(&format!("/harness/{}{}", seg(kind), if refresh { "?refresh=1" } else { "" })).await
    }

    /// Set (or with `None` clear) the agent's own default model.
    pub async fn set_default_model(&self, kind: &str, model: Option<&str>) -> anyhow::Result<()> {
        self.send::<Value, _>(reqwest::Method::PUT, &format!("/harness/{}/default-model", seg(kind)), &json!({ "model": model }))
            .await
            .map(|_| ())
    }

    /// Run one of the harness's own actions (install, update, login…) as a terminal job.
    pub async fn harness_action(&self, kind: &str, action: HarnessActionId, cols: u16, rows: u16) -> anyhow::Result<JobInfo> {
        let path = format!("/harness/{}/actions/{}", seg(kind), action.as_str());
        self.send(reqwest::Method::POST, &path, &json!({ "cols": cols, "rows": rows })).await
    }

    /// Switch to or sign out of a provider account (`accountMode: providers`); `op` is
    /// `switch` or `logout`.
    pub async fn account_op(&self, kind: &str, provider: &str, account: &str, op: &str) -> anyhow::Result<AccountOpResult> {
        let path = format!("/harness/{}/accounts/{}/{}/{}", seg(kind), seg(provider), seg(account), seg(op));
        self.send(reqwest::Method::POST, &path, &json!({})).await
    }

    // ---------- harness: MCP servers ----------

    /// The matrix "MCP server × agent" from the agents' own configs (and a project's).
    pub async fn mcp(&self, project: Option<&str>) -> anyhow::Result<McpResponse> {
        self.get(&with_project("/harness/mcp", project)).await
    }

    /// Add a server to (or replace it in) the selected agents' user configs.
    pub async fn mcp_add(&self, input: &McpServerInput, project: Option<&str>) -> anyhow::Result<McpResponse> {
        self.send(reqwest::Method::POST, &with_project("/harness/mcp", project), input).await
    }

    /// Copy a server to one more agent.
    pub async fn mcp_connect(&self, name: &str, kind: &str, project: Option<&str>) -> anyhow::Result<McpResponse> {
        self.send(reqwest::Method::PUT, &with_project(&format!("/harness/mcp/{}/agents/{}", seg(name), seg(kind)), project), &json!({}))
            .await
    }

    /// Remove a server from one agent's user config.
    pub async fn mcp_disconnect(&self, name: &str, kind: &str, project: Option<&str>) -> anyhow::Result<McpResponse> {
        let path = with_project(&format!("/harness/mcp/{}/agents/{}", seg(name), seg(kind)), project);
        self.send(reqwest::Method::DELETE, &path, &json!({})).await
    }

    /// Remove a server from every agent's user config.
    pub async fn mcp_delete(&self, name: &str, project: Option<&str>) -> anyhow::Result<McpResponse> {
        self.send(reqwest::Method::DELETE, &with_project(&format!("/harness/mcp/{}", seg(name)), project), &json!({})).await
    }

    /// Search the MCP catalog (an empty query lists the popular servers).
    pub async fn mcp_catalog(&self, q: &str, cursor: Option<&str>) -> anyhow::Result<McpCatalogResponse> {
        let mut path = format!("/harness/mcp/catalog?q={}", seg(q));
        if let Some(c) = cursor {
            path.push_str(&format!("&cursor={}", seg(c)));
        }
        self.get(&path).await
    }

    // ---------- harness: extensions and skills ----------

    /// Every agent's extensions (skills, rules files, subagents, commands, plugins).
    pub async fn extensions_all(&self, project: Option<&str>) -> anyhow::Result<HarnessExtensionsAll> {
        self.get(&with_project("/harness/extensions", project)).await
    }

    /// One agent's extensions.
    pub async fn extensions(&self, kind: &str, project: Option<&str>) -> anyhow::Result<HarnessExtensions> {
        self.get(&with_project(&format!("/harness/{}/extensions", seg(kind)), project)).await
    }

    /// A rules file the agent's listing names.
    pub async fn rules(&self, kind: &str, path: &str, project: Option<&str>) -> anyhow::Result<RulesFileContent> {
        self.get(&with_project(&format!("/harness/{}/rules?path={}", seg(kind), seg(path)), project)).await
    }

    /// Save a rules file the agent's listing names.
    pub async fn save_rules(&self, kind: &str, path: &str, content: &str, project: Option<&str>) -> anyhow::Result<RulesFileContent> {
        let path = with_project(&format!("/harness/{}/rules?path={}", seg(kind), seg(path)), project);
        self.send(reqwest::Method::PUT, &path, &json!({ "content": content })).await
    }

    /// A skill, subagent or command file the agent's listing names (read-only).
    pub async fn extension_file(&self, kind: &str, path: &str, project: Option<&str>) -> anyhow::Result<RulesFileContent> {
        self.get(&with_project(&format!("/harness/{}/file?path={}", seg(kind), seg(path)), project)).await
    }

    /// The matrix "skill × agent".
    pub async fn skills(&self, project: Option<&str>) -> anyhow::Result<SkillsResponse> {
        self.get(&with_project("/harness/skills", project)).await
    }

    /// A skill's SKILL.md and files: the best copy, or `agent`'s.
    pub async fn skill(&self, name: &str, agent: Option<&str>, project: Option<&str>) -> anyhow::Result<SkillContent> {
        let mut path = format!("/harness/skills/{}", seg(name));
        if let Some(a) = agent {
            path.push_str(&format!("?agent={}", seg(a)));
        }
        self.get(&with_project(&path, project)).await
    }

    /// A new skill in the selected agents' user folders.
    pub async fn skill_create(&self, input: &SkillCreateInput, project: Option<&str>) -> anyhow::Result<SkillsResponse> {
        self.send(reqwest::Method::POST, &with_project("/harness/skills", project), input).await
    }

    /// Clone a git repository and list the skills in it.
    pub async fn skill_import_preview(&self, url: &str) -> anyhow::Result<SkillImportPreview> {
        self.send(reqwest::Method::POST, "/harness/skills/import/preview", &json!({ "url": url })).await
    }

    /// Install skills of a previewed repository.
    pub async fn skill_import(&self, input: &SkillImportInput, project: Option<&str>) -> anyhow::Result<SkillsResponse> {
        self.send(reqwest::Method::POST, &with_project("/harness/skills/import", project), input).await
    }

    /// Copy a skill to one more agent.
    pub async fn skill_connect(&self, name: &str, kind: &str, project: Option<&str>) -> anyhow::Result<SkillsResponse> {
        let path = with_project(&format!("/harness/skills/{}/agents/{}", seg(name), seg(kind)), project);
        self.send(reqwest::Method::PUT, &path, &json!({})).await
    }

    /// Move one agent's copy of a skill into the hub trash.
    pub async fn skill_disconnect(&self, name: &str, kind: &str, project: Option<&str>) -> anyhow::Result<SkillsResponse> {
        let path = with_project(&format!("/harness/skills/{}/agents/{}", seg(name), seg(kind)), project);
        self.send(reqwest::Method::DELETE, &path, &json!({})).await
    }

    /// Move every user copy of a skill into the hub trash.
    pub async fn skill_delete(&self, name: &str, project: Option<&str>) -> anyhow::Result<SkillsResponse> {
        self.send(reqwest::Method::DELETE, &with_project(&format!("/harness/skills/{}", seg(name)), project), &json!({})).await
    }

    /// Subscribe to an SSE stream: messages arrive on the returned channel until the stream
    /// ends, stays silent for `STREAM_IDLE` (a dead connection) or the receiver is dropped —
    /// the connection is closed then, also while the hub sends nothing but keep-alives. A
    /// stream the hub refuses yields one [`StreamRefused`] error.
    pub fn stream<T: DeserializeOwned + Send + 'static>(&self, path: &str) -> mpsc::UnboundedReceiver<anyhow::Result<T>> {
        self.stream_idle(path, STREAM_IDLE)
    }

    /// [`Client::stream`] with its own limit of silence.
    fn stream_idle<T: DeserializeOwned + Send + 'static>(&self, path: &str, idle: Duration) -> mpsc::UnboundedReceiver<anyhow::Result<T>> {
        let (tx, rx) = mpsc::unbounded_channel();
        let req = self.request(reqwest::Method::GET, path);
        let unauthorized = self.unauthorized.clone();
        tokio::spawn(async move {
            let res = match req.send().await {
                Ok(r) if r.status().is_success() => r,
                Ok(r) => {
                    if r.status() == reqwest::StatusCode::UNAUTHORIZED {
                        unauthorized.store(true, Ordering::SeqCst);
                    }
                    let _ = tx.send(Err(StreamRefused(r.status().as_u16()).into()));
                    return;
                }
                Err(e) => {
                    let _ = tx.send(Err(e.into()));
                    return;
                }
            };
            let mut body = res.bytes_stream();
            let mut events = SseBuffer::default();
            loop {
                let chunk = tokio::select! {
                    // nobody listens any more: drop the connection now, not at the next message
                    _ = tx.closed() => return,
                    next = tokio::time::timeout(idle, body.next()) => match next {
                        Ok(Some(Ok(chunk))) => chunk,
                        // ended, broken, or silent for too long
                        Ok(Some(Err(_))) | Ok(None) | Err(_) => break,
                    },
                };
                for msg in events.push(&chunk) {
                    // a message this client can't read (a newer hub) is skipped: the stream goes on
                    let Ok(msg) = serde_json::from_str::<T>(&msg) else { continue };
                    if tx.send(Ok(msg)).is_err() {
                        return;
                    }
                }
            }
        });
        rx
    }

    pub fn session_stream(&self, session_id: &str) -> mpsc::UnboundedReceiver<anyhow::Result<SessionStreamMsg>> {
        self.stream(&format!("/sessions/{session_id}/stream"))
    }

    pub fn global_stream(&self) -> mpsc::UnboundedReceiver<anyhow::Result<GlobalStreamMsg>> {
        self.stream("/stream")
    }
}

/// Splits an SSE byte stream into events. Bytes are kept until an event is complete, as a
/// chunk may end inside a UTF-8 character.
#[derive(Default)]
struct SseBuffer {
    buf: Vec<u8>,
    /// Where to look for the end of the event next (a large snapshot comes in many chunks).
    from: usize,
}

impl SseBuffer {
    /// Add a chunk; the `data:` payloads of the events it completes.
    fn push(&mut self, chunk: &[u8]) -> Vec<String> {
        self.buf.extend_from_slice(chunk);
        let mut out = vec![];
        while let Some((end, sep)) = event_end(&self.buf, self.from) {
            let event: Vec<u8> = self.buf.drain(..end + sep).collect();
            self.from = 0;
            out.extend(parse_event(&String::from_utf8_lossy(&event)));
        }
        // the last bytes may be the start of a separator
        self.from = self.buf.len().saturating_sub(3);
        out
    }
}

/// Where the first event of `buf` ends, looking from `from`: (index of the blank line's
/// separator, its length). Events end with a blank line: `\n\n` or `\r\n\r\n`.
fn event_end(buf: &[u8], from: usize) -> Option<(usize, usize)> {
    (from..buf.len()).find_map(|i| {
        let rest = &buf[i..];
        if rest.starts_with(b"\r\n\r\n") {
            Some((i, 4))
        } else if rest.starts_with(b"\n\n") {
            Some((i, 2))
        } else {
            None
        }
    })
}

/// The `data:` payload of one SSE event; `None` for keep-alives and named events (ping).
fn parse_event(event: &str) -> Option<String> {
    let mut data = vec![];
    for line in event.lines() {
        if line.starts_with("event:") {
            return None;
        }
        if let Some(d) = line.strip_prefix("data:") {
            data.push(d.strip_prefix(' ').unwrap_or(d));
        }
    }
    let joined = data.join("\n");
    (!joined.is_empty()).then_some(joined)
}

/// `encodeURIComponent` for a path segment.
fn seg(s: &str) -> String {
    s.bytes()
        .map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") })
        .collect()
}

/// `path` with `project=<id>` added to its query (unchanged without a project).
fn with_project(path: &str, project: Option<&str>) -> String {
    match project.filter(|p| !p.is_empty()) {
        Some(id) => format!("{path}{}project={}", if path.contains('?') { '&' } else { '?' }, seg(id)),
        None => path.to_string(),
    }
}

/// The body of `PUT /projects/:id/ssh` and `/groups/:id/ssh`.
fn bindings_body(bindings: &[(String, String)]) -> Value {
    json!({ "bindings": bindings.iter().map(|(id, note)| json!({ "connectionId": id, "note": note })).collect::<Vec<_>>() })
}

#[cfg(test)]
mod tests {
    use super::{QUOTED, SseBuffer, StreamRefused, error_text, parse_event, quoted, seg, shape_error, with_project};

    #[test]
    fn a_decode_error_names_the_cause_and_quotes_the_start_of_the_body() {
        let body = format!(r#"{{"agents":[{}],"defaultKind":1}}"#, r#"{"kind":"x"},"#.repeat(200));
        let cause = serde_json::from_str::<hubness_core::AgentsResponse>(&body).expect_err("another shape");
        let text = shape_error(&cause, &body).to_string();
        assert!(text.starts_with("unexpected response (missing field `label`"), "{text}");
        assert!(text.chars().count() < QUOTED + 120, "the body is not shown whole: {} characters", text.chars().count());
        assert!(text.ends_with('…'));
        // a short body is quoted as it is, on one line
        assert_eq!(quoted("{\n  \"a\": 1\n}"), r#"{ "a": 1 }"#);
        // characters, not bytes: no cut inside a letter
        assert_eq!(quoted(&"я".repeat(QUOTED + 5)).chars().count(), QUOTED + 1);
    }

    #[test]
    fn an_error_answer_shows_the_hubs_message_or_the_start_of_a_page() {
        assert_eq!(error_text(404, r#"{"error":"Session not found"}"#), "404: Session not found");
        let page = format!("<html><body>{}</body></html>", "Bad Gateway ".repeat(100));
        let text = error_text(502, &page);
        assert!(text.starts_with("502: <html><body>Bad Gateway"), "{text}");
        assert!(text.chars().count() <= QUOTED + 6, "{}", text.chars().count());
    }

    #[test]
    fn path_segments_are_escaped() {
        assert_eq!(seg("plain-name_1.x~"), "plain-name_1.x~");
        assert_eq!(seg("a b/c#d?e&f"), "a%20b%2Fc%23d%3Fe%26f");
        assert_eq!(seg("навык"), "%D0%BD%D0%B0%D0%B2%D1%8B%D0%BA");
        assert_eq!(seg("../x"), "..%2Fx");
    }

    /// A hub that answers its one request with `answer` (raw HTTP); `hold` keeps the
    /// connection open and silent, and tells when the client closes it.
    async fn hub(answer: &'static str, hold: bool) -> (String, tokio::sync::oneshot::Receiver<()>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("a port");
        let url = format!("http://{}", listener.local_addr().expect("an address"));
        let (closed_tx, closed_rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.expect("a client");
            let mut buf = [0u8; 2048];
            let _ = sock.read(&mut buf).await;
            let _ = sock.write_all(answer.as_bytes()).await;
            if hold {
                // an idle stream: nothing more is sent; wait until the client hangs up
                while matches!(sock.read(&mut buf).await, Ok(n) if n > 0) {}
                let _ = closed_tx.send(());
            }
        });
        (url, closed_rx)
    }

    #[tokio::test]
    async fn a_refused_stream_says_its_status() {
        let (url, _) = hub("HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n", false).await;
        let client = super::Client::new(&url, None).expect("a client");
        let mut rx = client.stream::<serde_json::Value>("/sessions/gone/stream");
        let err = rx.recv().await.expect("an answer").expect_err("refused");
        assert_eq!(err.downcast_ref::<StreamRefused>(), Some(&StreamRefused(404)));
        assert_eq!(err.to_string(), "stream answered 404");
        assert!(rx.recv().await.is_none(), "the stream is over");
        assert!(!client.take_unauthorized(), "only a 401 asks to sign in again");
    }

    #[tokio::test]
    async fn a_dropped_stream_closes_its_connection_while_the_hub_is_silent() {
        let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n9\r\ndata: 1\n\n\r\n";
        let (url, closed) = hub(head, true).await;
        let client = super::Client::new(&url, None).expect("a client");
        let mut rx = client.stream::<serde_json::Value>("/stream");
        assert_eq!(rx.recv().await.expect("a message").expect("read"), serde_json::json!(1));
        drop(rx);
        tokio::time::timeout(std::time::Duration::from_secs(5), closed)
            .await
            .expect("the connection is closed without waiting for the next message")
            .expect("the hub saw it");
    }

    #[tokio::test]
    async fn a_silent_stream_ends() {
        let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n9\r\ndata: 1\n\n\r\n";
        let (url, _closed) = hub(head, true).await;
        let client = super::Client::new(&url, None).expect("a client");
        let mut rx = client.stream_idle::<serde_json::Value>("/stream", std::time::Duration::from_millis(200));
        assert!(rx.recv().await.expect("a message").is_ok());
        // no keep-alive for longer than the limit
        let end = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv()).await.expect("the stream gives up");
        assert!(end.is_none(), "a dead connection ends the stream");
    }

    #[test]
    fn project_query() {
        assert_eq!(with_project("/harness/mcp", None), "/harness/mcp");
        assert_eq!(with_project("/harness/mcp", Some("")), "/harness/mcp");
        assert_eq!(with_project("/harness/mcp", Some("a b")), "/harness/mcp?project=a%20b");
        assert_eq!(with_project("/harness/x/rules?path=%2Fa", Some("p")), "/harness/x/rules?path=%2Fa&project=p");
    }

    #[test]
    fn sse_events() {
        assert_eq!(parse_event("data: {\"a\":1}\n\n").as_deref(), Some("{\"a\":1}"));
        assert_eq!(parse_event("event: ping\ndata: \n\n"), None);
        assert_eq!(parse_event(": comment\n\n"), None);
        assert_eq!(parse_event("data: a\ndata: b\n\n").as_deref(), Some("a\nb"));
    }

    #[test]
    fn sse_crlf_and_data_without_a_space() {
        assert_eq!(parse_event("data:{\"a\":1}\r\n\r\n").as_deref(), Some("{\"a\":1}"), "no space after the colon");
        assert_eq!(parse_event("data:  two spaces\n\n").as_deref(), Some(" two spaces"), "only one space belongs to the field");
        let stream = b"data: 1\r\n\r\ndata:2\n\ndata: 3\r\n\r\n";
        for at in 0..stream.len() {
            let mut b = SseBuffer::default();
            let mut got = b.push(&stream[..at]);
            got.extend(b.push(&stream[at..]));
            assert_eq!(got, ["1", "2", "3"], "split at {at}");
        }
        // byte by byte: a separator is never missed across pushes
        let mut b = SseBuffer::default();
        let got: Vec<String> = stream.iter().flat_map(|byte| b.push(&[*byte])).collect();
        assert_eq!(got, ["1", "2", "3"]);
        let mut b = SseBuffer::default();
        assert!(b.push(b"data: unfinished\n").is_empty(), "an event waits for its blank line");
    }

    #[test]
    fn sse_chunks_split_anywhere() {
        let stream = "data: {\"t\":\"привет\"}\n\nevent: ping\ndata: \n\ndata: 2\n\n".as_bytes();
        // every split point, including inside a Cyrillic letter and between the two newlines
        for at in 0..stream.len() {
            let mut b = SseBuffer::default();
            let mut got = b.push(&stream[..at]);
            got.extend(b.push(&stream[at..]));
            assert_eq!(got, vec!["{\"t\":\"привет\"}".to_string(), "2".to_string()], "split at {at}");
        }
    }
}
