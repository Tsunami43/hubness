//! Git logins — a port of `git-auth.ts` and `git-credential-helper.ts`.
//!
//! Several logins (token or login + password over https) per host. A login is used only where
//! it was picked: a project or a group binds one to a host, and the login a project uses for a
//! host is: the project's own → one of its groups' → none. The hub's own git runs (fetch / pull / push from the Git panel, clone) get
//! it through our credential helper (`hubness git-credential-helper`) via the environment of
//! that one git process — never via argv. An agent gets a project's login only when its
//! binding says so (`agents`), and then only for that host (`agent_git_access`). The secret
//! is encrypted like project secrets (`secrets.rs`, same rows as the TS server), the host
//! being its context.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use hubness_core::{
    GitAuthProblem, GitAuthProtocol, GitAuthReason, GitLoginBinding, GitLoginChoice, GitLoginInfo, GitLoginInput, GitLoginKind,
    GitLoginSource, GitLoginStatus, GitLoginsOf,
};
use regex::Regex;
use rusqlite::{Connection, OptionalExtension};

use crate::db::now;
use crate::error::{ApiResult, HttpError};
use crate::git_providers::js_trim;
use crate::secrets;

/// AAD namespace (the "project id" of `secrets::encrypt`): a row copied to another host won't decrypt.
const NS: &str = "git-credential";
/// Environment variable the credential helper reads the logins from.
pub const CREDENTIALS_ENV: &str = "HUB_GIT_CREDENTIALS";
/// Subcommand of the `hubness` binary that runs the credential helper.
pub const HELPER_COMMAND: &str = "git-credential-helper";

static HOST_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z0-9]([a-z0-9-]*[a-z0-9])?(\.[a-z0-9]([a-z0-9-]*[a-z0-9])?)*$").unwrap());
static SCHEME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-z]+://").unwrap());
static USERINFO: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[^@/]*@").unwrap());
static PORT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r":[0-9]+$").unwrap());
static EMAIL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[^\s@<>]+@[^\s@<>]+$").unwrap());

/// `"https://user@GitLab.example.com:8443/x"` or `"gitlab.example.com"` → `"gitlab.example.com"`.
pub fn normalize_host(input: &str) -> Option<String> {
    let h = js_trim(input).to_lowercase();
    let h = SCHEME.replace(&h, "");
    let h = USERINFO.replace(&h, "");
    let first = h.split('/').next().unwrap_or("");
    let h = PORT.replace(first, "");
    (HOST_RE.is_match(&h) && h.len() <= 253).then(|| h.into_owned())
}

/// An e-mail address as the hub takes one for a commit author (the same check as git-auth.ts).
pub fn email_shape(s: &str) -> bool {
    EMAIL.is_match(s)
}

#[derive(Debug, Clone)]
pub(crate) struct Row {
    pub id: String,
    pub host: String,
    pub name: String,
    pub username: String,
    pub kind: String,
    pub secret: String,
    pub author_name: String,
    pub author_email: String,
    pub created_at: String,
    pub updated_at: String,
    /// '' — never checked; 'ok' | 'failed' | 'unknown'.
    check_status: String,
    checked_at: Option<String>,
    check_error: String,
    pub account: String,
    has_avatar: bool,
}

const COLS: &str = "id, host, name, username, kind, secret, author_name, author_email, created_at, updated_at, check_status, checked_at, check_error, account, avatar IS NOT NULL";

fn to_row(r: &rusqlite::Row) -> rusqlite::Result<Row> {
    Ok(Row {
        id: r.get(0)?,
        host: r.get(1)?,
        name: r.get(2)?,
        username: r.get(3)?,
        kind: r.get(4)?,
        secret: r.get(5)?,
        author_name: r.get(6)?,
        author_email: r.get(7)?,
        created_at: r.get(8)?,
        updated_at: r.get(9)?,
        check_status: r.get(10)?,
        checked_at: r.get(11)?,
        check_error: r.get(12)?,
        account: r.get(13)?,
        has_avatar: r.get(14)?,
    })
}

/// By host, in the order they were added.
pub(crate) fn rows(db: &Connection) -> rusqlite::Result<Vec<Row>> {
    let mut st = db.prepare(&format!("SELECT {COLS} FROM git_logins ORDER BY host, created_at, rowid"))?;
    st.query_map([], to_row)?.collect()
}

pub(crate) fn get(db: &Connection, id: &str) -> rusqlite::Result<Option<Row>> {
    db.query_row(&format!("SELECT {COLS} FROM git_logins WHERE id = ?"), [id], to_row).optional()
}

pub(crate) fn login_or_404(db: &Connection, id: &str) -> ApiResult<Row> {
    get(db, id)?.ok_or_else(|| HttpError::not_found("Git login not found"))
}

/// The decrypted secret of a stored login; `None` when the secret key no longer opens it.
pub(crate) fn secret_of(data_dir: &Path, row: &Row) -> ApiResult<Option<String>> {
    Ok(secrets::decrypt(&secrets::keys(data_dir)?, NS, &row.host, &row.secret).ok())
}

pub(crate) fn kind_of(kind: &str) -> GitLoginKind {
    if kind == "password" { GitLoginKind::Password } else { GitLoginKind::Token }
}

fn info(r: Row) -> GitLoginInfo {
    GitLoginInfo {
        kind: kind_of(&r.kind),
        id: r.id,
        host: r.host,
        name: r.name,
        username: r.username,
        author_name: r.author_name,
        author_email: r.author_email,
        created_at: r.created_at,
        updated_at: r.updated_at,
        status: match r.check_status.as_str() {
            "ok" => GitLoginStatus::Ok,
            "failed" => GitLoginStatus::Failed,
            _ => GitLoginStatus::Unknown,
        },
        checked_at: r.checked_at,
        account: r.account,
        error: r.check_error,
        avatar: r.has_avatar,
    }
}

pub fn list(db: &Connection) -> ApiResult<Vec<GitLoginInfo>> {
    Ok(rows(db)?.into_iter().map(info).collect())
}

pub fn login_info(db: &Connection, id: &str) -> ApiResult<GitLoginInfo> {
    login_or_404(db, id).map(info)
}

/// The credential protocol is line-based: no newlines or NUL inside values.
fn clean(s: &str) -> bool {
    !s.contains(['\r', '\n', '\0'])
}

fn len16(s: &str) -> usize {
    s.encode_utf16().count()
}

fn text(v: Option<&str>, field: &str, max: usize) -> ApiResult<String> {
    let s = js_trim(v.unwrap_or("")).to_string();
    if len16(&s) > max || !clean(&s) {
        return Err(HttpError::bad_request(format!("{field}: one line of at most {max} characters")));
    }
    Ok(s)
}

fn email(v: Option<&str>) -> ApiResult<String> {
    let s = text(v, "Author e-mail", 254)?;
    if !s.is_empty() && !email_shape(&s) {
        return Err(HttpError::bad_request("Author e-mail: an address like name@example.com"));
    }
    Ok(s)
}

fn kind_in(v: Option<GitLoginKind>) -> ApiResult<GitLoginKind> {
    v.ok_or_else(|| HttpError::bad_request("kind must be token or password"))
}

fn username_of(v: Option<&str>) -> ApiResult<String> {
    let u = js_trim(v.unwrap_or("")).to_string();
    if u.is_empty() || len16(&u) > 256 || !clean(&u) {
        return Err(HttpError::bad_request("Username is required"));
    }
    Ok(u)
}

fn secret_in(v: Option<&str>, kind: GitLoginKind) -> ApiResult<String> {
    let secret = v.unwrap_or("");
    if secret.is_empty() || len16(secret) > 4096 || !clean(secret) {
        return Err(HttpError::bad_request(if kind == GitLoginKind::Token { "Token is required" } else { "Password is required" }));
    }
    Ok(secret.to_string())
}

/// `kv` key of a login whose author the person emptied: a check no longer fills it from the
/// account (the same key in db/credentials.ts).
pub(crate) fn author_cleared_key(id: &str) -> String {
    format!("git-login.author-cleared.{id}")
}

/// The person emptied the author (or gave one again): an emptied author stays empty.
fn set_author_cleared(db: &Connection, id: &str, cleared: bool) -> rusqlite::Result<()> {
    let key = author_cleared_key(id);
    if cleared {
        db.execute("INSERT INTO kv (key, value, updated_at) VALUES (?, 'true', ?) ON CONFLICT(key) DO NOTHING", (key, now()))?;
    } else {
        db.execute("DELETE FROM kv WHERE key = ?", [key])?;
    }
    Ok(())
}

/// `POST /git-logins`: a new login is used nowhere until a project or a group picks it.
pub fn create(db: &Connection, data_dir: &Path, b: &GitLoginInput) -> ApiResult<GitLoginInfo> {
    let host = normalize_host(b.host.as_deref().unwrap_or(""))
        .ok_or_else(|| HttpError::bad_request("Host: a domain name like gitlab.example.com"))?;
    let kind = kind_in(b.kind)?;
    let username = username_of(b.username.as_deref())?;
    let secret = secret_in(b.secret.as_deref(), kind)?;
    let name = text(b.name.as_deref(), "Name", 100)?;
    let author_name = text(b.author_name.as_deref(), "Author name", 200)?;
    let author_email = email(b.author_email.as_deref())?;
    let blob = secrets::encrypt(&secrets::keys(data_dir)?, NS, &host, &secret)?;
    let id = crate::db::new_id();
    crate::db::tx(db, || -> ApiResult<()> {
        let t = now();
        db.execute(
            "INSERT INTO git_logins (id, host, name, username, kind, secret, author_name, author_email, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            rusqlite::params![id, host, name, username, kind.as_str(), blob, author_name, author_email, t, t],
        )?;
        Ok(())
    })?;
    login_info(db, &id)
}

/// `PATCH /git-logins/:id`: what is given changes. The secret is kept when left out, a new
/// username or kind needs it again (it belongs to them). The host never changes: it is the
/// secret's context.
pub fn update(db: &Connection, data_dir: &Path, id: &str, b: &GitLoginInput) -> ApiResult<GitLoginInfo> {
    let row = login_or_404(db, id)?;
    if let Some(h) = &b.host
        && normalize_host(h).as_deref() != Some(row.host.as_str())
    {
        return Err(HttpError::bad_request("The host of a login can’t change: add a new login"));
    }
    let name = if b.name.is_some() { text(b.name.as_deref(), "Name", 100)? } else { row.name.clone() };
    let author_name = if b.author_name.is_some() { text(b.author_name.as_deref(), "Author name", 200)? } else { row.author_name.clone() };
    let author_email = if b.author_email.is_some() { email(b.author_email.as_deref())? } else { row.author_email.clone() };
    let kind = b.kind.unwrap_or_else(|| kind_of(&row.kind));
    let username = if b.username.is_some() { username_of(b.username.as_deref())? } else { row.username.clone() };
    let changed = b.secret.is_some() || kind.as_str() != row.kind || username != row.username;
    let secret = if changed { Some(secret_in(b.secret.as_deref(), kind)?) } else { None };
    let blob = match &secret {
        Some(s) => Some(secrets::encrypt(&secrets::keys(data_dir)?, NS, &row.host, s)?),
        None => None,
    };
    crate::db::tx(db, || -> ApiResult<()> {
        db.execute(
            "UPDATE git_logins SET name = ?, author_name = ?, author_email = ? WHERE id = ?",
            (&name, &author_name, &author_email, id),
        )?;
        // an author the person emptied is not filled again by the next check
        if !author_name.is_empty() || !author_email.is_empty() {
            set_author_cleared(db, id, false)?;
        } else if !row.author_name.is_empty() || !row.author_email.is_empty() {
            set_author_cleared(db, id, true)?;
        }
        if let Some(blob) = &blob {
            // a new login is a new question: what the last check said no longer holds
            db.execute(
                "UPDATE git_logins SET username = ?, kind = ?, secret = ?, updated_at = ?, check_status = '', checked_at = NULL, check_error = '', account = '', avatar = NULL, avatar_type = '' WHERE id = ?",
                rusqlite::params![username, kind.as_str(), blob, now(), id],
            )?;
        }
        Ok(())
    })?;
    login_info(db, id)
}

/// `DELETE /git-logins/:id`: its bindings go with it.
pub fn delete(db: &Connection, id: &str) -> ApiResult<Vec<GitLoginInfo>> {
    if get(db, id)?.is_some() {
        crate::db::tx(db, || -> ApiResult<()> {
            db.execute("DELETE FROM git_logins WHERE id = ?", [id])?;
            db.execute("DELETE FROM kv WHERE key = ?", [author_cleared_key(id)])?;
            Ok(())
        })?;
    }
    list(db)
}

// ---------- which login a project / group uses ----------

/// Whose login: a project (then its groups) or a group.
#[derive(Debug, Clone, Copy)]
pub enum Owner<'a> {
    Project(&'a str),
    Group(&'a str),
}

impl Owner<'_> {
    fn column(&self) -> (&'static str, &str) {
        match self {
            Owner::Project(id) => ("project_id", id),
            Owner::Group(id) => ("group_id", id),
        }
    }
}

#[derive(Debug, Clone)]
struct BindingRow {
    login_id: String,
    host: String,
    group_id: Option<String>,
    agents: bool,
}

fn binding_row(r: &rusqlite::Row) -> rusqlite::Result<BindingRow> {
    Ok(BindingRow { login_id: r.get(0)?, host: r.get(1)?, group_id: r.get(2)?, agents: r.get(3)? })
}

fn bindings_of(db: &Connection, o: Owner) -> rusqlite::Result<Vec<BindingRow>> {
    let (col, id) = o.column();
    let mut st = db.prepare(&format!("SELECT login_id, host, group_id, agents FROM git_login_bindings WHERE {col} = ? ORDER BY host"))?;
    st.query_map([id], binding_row)?.collect()
}

/// The bindings of the groups a project is in (by group name).
fn bindings_of_project_groups(db: &Connection, project_id: &str) -> rusqlite::Result<Vec<BindingRow>> {
    let mut st = db.prepare(
        "SELECT b.login_id, b.host, b.group_id, b.agents FROM git_login_bindings b
         JOIN group_members m ON m.group_id = b.group_id JOIN project_groups g ON g.id = b.group_id
         WHERE m.project_id = ? ORDER BY g.name COLLATE NOCASE, g.id",
    )?;
    st.query_map([project_id], binding_row)?.collect()
}

pub(crate) struct Resolved {
    pub login: Option<Row>,
    pub agents: bool,
    pub source: GitLoginSource,
    pub group_id: Option<String>,
}

/// The login of an owner for a host: the project's own → one of its groups' → none.
pub(crate) fn resolve_login(db: &Connection, owner: Option<Owner>, host: &str) -> rusqlite::Result<Resolved> {
    if let Some(o) = owner {
        let own = bindings_of(db, o)?.into_iter().find(|b| b.host == host);
        let from_group = match (&own, o) {
            (None, Owner::Project(p)) => bindings_of_project_groups(db, p)?.into_iter().find(|b| b.host == host),
            _ => None,
        };
        let is_own = own.is_some();
        if let Some(b) = own.or(from_group)
            && let Some(login) = get(db, &b.login_id)?
        {
            let source = match (is_own, o) {
                (true, Owner::Project(_)) => GitLoginSource::Project,
                _ => GitLoginSource::Group,
            };
            return Ok(Resolved { login: Some(login), agents: b.agents, source, group_id: b.group_id });
        }
    }
    Ok(Resolved { login: None, agents: false, source: GitLoginSource::None, group_id: None })
}

/// `GET /projects/:id/git-logins` and the group's: the bindings and, per host, what is used.
pub fn logins_of(db: &Connection, owner: Owner, remote_hosts: &[String]) -> ApiResult<GitLoginsOf> {
    let bindings: Vec<GitLoginBinding> =
        bindings_of(db, owner)?.into_iter().map(|b| GitLoginBinding { host: b.host, login_id: b.login_id, agents: b.agents }).collect();
    let from_groups = match owner {
        Owner::Project(p) => bindings_of_project_groups(db, p)?.into_iter().map(|b| b.host).collect(),
        Owner::Group(_) => vec![],
    };
    let mut hosts: Vec<String> = remote_hosts.iter().cloned().chain(bindings.iter().map(|b| b.host.clone())).chain(from_groups).collect();
    hosts.sort();
    hosts.dedup();
    let mut effective = vec![];
    for host in hosts {
        let r = resolve_login(db, Some(owner), &host)?;
        effective.push(GitLoginChoice { login_id: r.login.map(|l| l.id), agents: r.agents, source: r.source, group_id: r.group_id, host });
    }
    Ok(GitLoginsOf { bindings, effective })
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BindingInput {
    pub login_id: String,
    #[serde(default)]
    pub agents: Option<bool>,
}

/// `PUT /projects/:id/git-logins` and the group's: replace the owner's bindings (one per host, the login's own host).
pub fn set_bindings(db: &Connection, owner: Owner, list: &[BindingInput]) -> ApiResult<()> {
    let mut seen: Vec<String> = vec![];
    let mut out = vec![];
    for b in list {
        let login = get(db, &b.login_id)?.ok_or_else(|| HttpError::bad_request(format!("No git login {}", b.login_id)))?;
        if seen.contains(&login.host) {
            return Err(HttpError::bad_request(format!("Two logins for {}: one per host", login.host)));
        }
        seen.push(login.host.clone());
        out.push((login.host, login.id, b.agents == Some(true)));
    }
    let (col, id) = owner.column();
    crate::db::tx(db, || -> ApiResult<()> {
        db.execute(&format!("DELETE FROM git_login_bindings WHERE {col} = ?"), [id])?;
        for (host, login_id, agents) in &out {
            db.execute(
                &format!("INSERT INTO git_login_bindings (login_id, host, {col}, agents) VALUES (?, ?, ?, ?)"),
                rusqlite::params![login_id, host, id, *agents as i64],
            )?;
        }
        Ok(())
    })
}

/// The project cloned with a chosen login keeps it (agents off).
pub fn bind_login(db: &Connection, project_id: &str, login_id: &str) -> rusqlite::Result<()> {
    if let Some(login) = get(db, login_id)? {
        db.execute("DELETE FROM git_login_bindings WHERE project_id = ? AND host = ?", (project_id, &login.host))?;
        db.execute(
            "INSERT INTO git_login_bindings (login_id, host, project_id, agents) VALUES (?, ?, ?, 0)",
            (&login.id, &login.host, project_id),
        )?;
    }
    Ok(())
}

/// The author to write into a repository whose `origin` is on this host.
pub fn author_for(db: &Connection, owner: Option<Owner>, host: &str) -> rusqlite::Result<Option<(String, String)>> {
    // half an author (a name with somebody else's e-mail) is worse than none
    Ok(resolve_login(db, owner, host)?
        .login
        .filter(|l| !l.author_name.is_empty() && !l.author_email.is_empty())
        .map(|l| (l.author_name, l.author_email)))
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Login {
    username: String,
    password: String,
}

/// `-c` options and environment that make one git run use stored logins.
#[derive(Default, Debug)]
pub struct GitAuth {
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

/// Which logins a git run uses: the owner's (see `resolve_login`, `None` — no login), or
/// exactly one login for its host / none at all (a clone with a chosen login).
pub(crate) enum Pick<'a> {
    Owner(Option<Owner<'a>>),
    Login(Option<&'a Row>),
}

static HTTPS_URL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?is)^(https?)://(?:[^@/]+@)?([A-Za-z0-9_.-]+)(?::([0-9]+))?(?:/(.*))?$").unwrap());
static LOOPBACK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^127(\.[0-9]{1,3}){3}$").unwrap());
static QUERY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)[?#].*$").unwrap());

/// `localhost` and 127.x.x.x: the only hosts a login goes to over plain http (nobody listens in between).
pub fn is_loopback(host: &str) -> bool {
    host == "localhost" || LOOPBACK.is_match(host)
}

/// Where a login may go: an https address (http on this machine only).
#[derive(Debug, Clone, PartialEq)]
pub struct HttpsTarget {
    pub host: String,
    /// `host`, or `host:port` for a port that is not the scheme's own.
    pub key: String,
    /// The repository's path on the host, without `.git` and the slashes around it.
    pub path: String,
    pub https: bool,
}

/// `host` or `host:port` of an address: a port that is the scheme's own (or not a number) is left out.
fn host_key(host: &str, port: Option<&str>, https: bool) -> String {
    match port.and_then(|p| p.parse::<u64>().ok()) {
        Some(p) if p != if https { 443 } else { 80 } => format!("{host}:{p}"),
        _ => host.to_string(),
    }
}

pub fn https_target(url: &str) -> Option<HttpsTarget> {
    let m = HTTPS_URL.captures(js_trim(url))?;
    let https = m[1].eq_ignore_ascii_case("https");
    let host = m[2].to_lowercase();
    if !https && !is_loopback(&host) {
        return None;
    }
    let key = host_key(&host, m.get(3).map(|p| p.as_str()), https);
    let path = QUERY.replace(m.get(4).map_or("", |p| p.as_str()), "");
    let path = path.trim_end_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path).to_string();
    Some(HttpsTarget { host, key, path, https })
}

/// `-c` options and environment that make git use the stored logins for these remote
/// URLs. The first empty `credential.helper` clears helpers from every config level
/// (including the repository's own), so the login isn't also passed to them on
/// `store`. A login goes only to the address a remote names: over https (http on this machine
/// only), to that port. Nothing is returned when no login is stored for these hosts, and git
/// keeps the user's own helpers.
pub(crate) fn git_auth_for(db: &Connection, data_dir: &Path, urls: &[String], pick: Pick) -> ApiResult<GitAuth> {
    let mut creds = BTreeMap::new();
    let mut keys = None;
    for t in urls.iter().filter_map(|u| https_target(u)) {
        if creds.contains_key(&t.key) {
            continue;
        }
        let row = match &pick {
            Pick::Owner(o) => resolve_login(db, *o, &t.host)?.login,
            Pick::Login(l) => l.filter(|l| l.host == t.host).cloned(),
        };
        let Some(r) = row else { continue };
        if keys.is_none() {
            keys = Some(secrets::keys(data_dir)?);
        }
        // secret key rotated without the old one: behave as if nothing is stored
        if let Ok(password) = secrets::decrypt(keys.as_ref().expect("keys"), NS, &r.host, &r.secret) {
            creds.insert(t.key, Login { username: r.username, password });
        }
    }
    if creds.is_empty() {
        return Ok(GitAuth::default());
    }
    let exe = std::env::current_exe().map_err(|e| HttpError::new(500, format!("Cannot locate the hubness binary: {e}")))?;
    let json = serde_json::to_string(&creds).map_err(|e| HttpError::new(500, e.to_string()))?;
    Ok(GitAuth {
        args: vec![
            "-c".into(),
            "credential.helper=".into(),
            "-c".into(),
            format!("credential.helper=!{} {HELPER_COMMAND}", crate::proc::shq_always(&crate::paths::to_string(&exe))),
        ],
        env: vec![(CREDENTIALS_ENV.into(), json)],
    })
}

/// The agent's credential helper for one host (the same text as `agentHelper` in git-auth.ts):
/// plain sh, so it works inside the sandbox too; the login is in the turn's environment.
pub fn agent_helper(i: usize) -> String {
    format!(r#"!f() {{ test "$1" = get && printf 'username=%s\npassword=%s\n' "$HUB_GIT_USER_{i}" "$HUB_GIT_PASS_{i}"; }}; f"#)
}

/// What an agent's turn gets: environment and a paragraph for its context ('' — nothing).
#[derive(Default, Debug)]
pub struct AgentAccess {
    pub env: Vec<(String, String)>,
    pub context: String,
}

static SECTION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\[\s*([A-Za-z0-9_.-]+)").unwrap());
static URL_LINE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(?:url|pushurl)\s*=\s*(.*)$").unwrap());
static COMMENT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s[#;].*$").unwrap());

/// The remote URLs in the text of a git config file (`[remote "x"] url = …`, `pushurl = …`).
pub fn remote_urls_in_config(text: &str) -> Vec<String> {
    let mut out = vec![];
    let mut remote = false;
    for raw in text.split('\n') {
        let line = js_trim(raw);
        if let Some(m) = SECTION.captures(line) {
            remote = m[1].eq_ignore_ascii_case("remote");
            continue;
        }
        let Some(m) = URL_LINE.captures(line).filter(|_| remote) else { continue };
        let url = COMMENT.replace(&m[1], "");
        let url = js_trim(&url);
        let url = url.strip_prefix('"').and_then(|u| u.strip_suffix('"')).map_or(url, js_trim);
        if !url.is_empty() {
            out.push(url.to_string());
        }
    }
    out
}

/// The remote URLs of a repository, read from its config file without starting git (a turn's
/// start can't wait). A linked worktree's config is its main repository's.
pub fn repo_remote_urls(dir: &Path) -> Vec<String> {
    let read = || -> std::io::Result<String> {
        let mut git_dir: PathBuf = dir.join(".git");
        if git_dir.is_file() {
            let pointer = std::fs::read_to_string(&git_dir)?;
            git_dir = dir.join(js_trim(pointer.trim_start_matches("gitdir:")));
            if let Ok(common) = std::fs::read_to_string(git_dir.join("commondir")) {
                git_dir = git_dir.join(js_trim(&common));
            }
        }
        std::fs::read_to_string(git_dir.join("config"))
    };
    read().map(|text| remote_urls_in_config(&text)).unwrap_or_default()
}

/// The remote URLs of a project's repository (see `repo_remote_urls`).
fn project_remote_urls(db: &Connection, project_id: &str) -> Vec<String> {
    let path: Option<String> = db.query_row("SELECT path FROM projects WHERE id = ?", [project_id], |r| r.get(0)).optional().ok().flatten();
    path.map(|p| repo_remote_urls(Path::new(&p))).unwrap_or_default()
}

// a repository path that can stand in a config key as it is
static KEY_PATH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_.~%+-]+(/[A-Za-z0-9_.~%+-]+)*$").unwrap());

/// The logins an agent's turn may use: the owners' bindings marked `agents`. Git gets them
/// through `GIT_CONFIG_*`, scoped by URL: an empty helper first clears the user's own helpers
/// for that address, other hosts keep theirs.
/// - each host once (the first owner wins), also on the ports the projects' remotes name
///   (git matches the port exactly);
/// - a repository whose project uses another login for that host — or none for agents — gets
///   its own answer for its path, so a group session pushes each member with its own login.
pub fn agent_git_access(db: &Connection, data_dir: &Path, owners: &[Owner]) -> ApiResult<AgentAccess> {
    let allowed = |o: Owner, host: &str| -> rusqlite::Result<Option<Row>> {
        let r = resolve_login(db, Some(o), host)?;
        Ok(r.login.filter(|_| r.agents))
    };
    let mut picked: Vec<(String, Row)> = vec![];
    for o in owners {
        let mut hosts: Vec<String> = bindings_of(db, *o)?.into_iter().map(|b| b.host).collect();
        if let Owner::Project(p) = o {
            hosts.extend(bindings_of_project_groups(db, p)?.into_iter().map(|b| b.host));
        }
        for host in hosts {
            if picked.iter().any(|(h, _)| *h == host) {
                continue;
            }
            if let Some(login) = allowed(*o, &host)? {
                picked.push((host, login));
            }
        }
    }
    if picked.is_empty() {
        return Ok(AgentAccess::default());
    }
    // URL scopes (what follows `https://`) and whose login answers there: hosts first, then the
    // repositories — git lets a longer match replace a shorter one, in this order
    let mut wide: Vec<(String, Option<Row>)> = picked.iter().map(|(h, l)| (h.clone(), Some(l.clone()))).collect();
    let mut repos: Vec<(String, Option<Row>)> = vec![];
    for o in owners {
        let Owner::Project(project) = o else { continue };
        for t in project_remote_urls(db, project).iter().filter_map(|u| https_target(u)) {
            let Some(host) = picked.iter().find(|(h, _)| *h == t.host).map(|(_, l)| l.clone()).filter(|_| t.https) else { continue };
            if !wide.iter().any(|(scope, _)| *scope == t.key) {
                wide.push((t.key.clone(), Some(host.clone())));
            }
            let own = allowed(*o, &t.host)?;
            if own.as_ref().is_some_and(|l| l.id == host.id) || !KEY_PATH.is_match(&t.path) {
                continue;
            }
            for scope in [format!("{}/{}", t.key, t.path), format!("{}/{}.git", t.key, t.path)] {
                if !repos.iter().any(|(s, _)| *s == scope) {
                    repos.push((scope, own.clone()));
                }
            }
        }
    }
    let keys = secrets::keys(data_dir)?;
    let mut env = vec![];
    let mut lines = vec![];
    // the logins already in the environment: its id and its number (`None` — it can't be decrypted)
    let mut index: Vec<(String, Option<usize>)> = vec![];
    let mut n: i64 = std::env::var("GIT_CONFIG_COUNT").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0);
    let hosts = wide.len();
    for (at, (scope, login)) in wide.into_iter().chain(repos).enumerate() {
        let i = match &login {
            None => None,
            Some(login) => {
                let known = index.iter().find(|(id, _)| *id == login.id).map(|(_, i)| *i);
                let i = known.unwrap_or_else(|| {
                    let i = secrets::decrypt(&keys, NS, &login.host, &login.secret).ok().map(|password| {
                        let i = index.len();
                        env.push((format!("HUB_GIT_USER_{i}"), login.username.clone()));
                        env.push((format!("HUB_GIT_PASS_{i}"), password));
                        i
                    });
                    index.push((login.id.clone(), i));
                    i
                });
                // a login the secret key no longer opens: as if it were not there
                let Some(i) = i else { continue };
                Some(i)
            }
        };
        for value in std::iter::once(String::new()).chain(i.map(agent_helper)) {
            env.push((format!("GIT_CONFIG_KEY_{n}"), format!("credential.https://{scope}.helper")));
            env.push((format!("GIT_CONFIG_VALUE_{n}"), value));
            n += 1;
        }
        // told once per host and per repository (not per port or spelling)
        let repo = at >= hosts;
        if (repo && scope.ends_with(".git")) || (!repo && !picked.iter().any(|(h, _)| *h == scope)) {
            continue;
        }
        lines.push(match &login {
            Some(login) => {
                let who = if login.account.is_empty() { &login.username } else { &login.account }.replace(['`', '\r', '\n'], "");
                let name = if login.name.is_empty() { String::new() } else { format!(" ({})", login.name.replace('\n', " ")) };
                format!("- {scope} — as `{who}`{name}")
            }
            None => format!("- {scope} — no login for agents (this repository's own choice)"),
        });
    }
    if lines.is_empty() {
        return Ok(AgentAccess::default());
    }
    env.push(("GIT_CONFIG_COUNT".into(), n.to_string()));
    let context = format!(
        "## Git logins\nGit in this session can fetch and push over HTTPS to these hosts with the login the hub holds for this project (no need to ask for a token; don't print or store it):\n{}",
        lines.join("\n")
    );
    Ok(AgentAccess { env, context })
}

static MISSING_HTTPS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)could not read (?:Username|Password) for '(https?)://([^'/]+)").unwrap());
static FAILED_HTTPS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)Authentication failed for '(https?)://([^'/]+)").unwrap());
static HTTP_STATUS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)unable to access '(https?)://([^'/]+)[^']*': The requested URL returned error: (401|403)").unwrap());
static PUBLICKEY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(?:[A-Za-z0-9_.-]+@)?([A-Za-z0-9_.-]+): Permission denied \(publickey").unwrap());
static HOSTKEY_FAILED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)Host key verification failed").unwrap());
static HOSTKEY_FOR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)host key is known for ([A-Za-z0-9_.-]+)").unwrap());

/// Recognise "access refused" in git's output of a network operation.
pub fn auth_problem(output: &str, remote_hosts: &[String]) -> Option<GitAuthProblem> {
    let host_of = |s: &str| normalize_host(s).unwrap_or_else(|| s.to_string());
    let problem = |host: String, protocol, reason| Some(GitAuthProblem { host, protocol, reason });
    if let Some(m) = MISSING_HTTPS.captures(output) {
        return problem(host_of(&m[2]), GitAuthProtocol::Https, GitAuthReason::Missing);
    }
    if let Some(m) = FAILED_HTTPS.captures(output) {
        return problem(host_of(&m[2]), GitAuthProtocol::Https, GitAuthReason::Rejected);
    }
    if let Some(m) = HTTP_STATUS.captures(output) {
        return problem(host_of(&m[2]), GitAuthProtocol::Https, GitAuthReason::Rejected);
    }
    if let Some(m) = PUBLICKEY.captures(output) {
        return problem(host_of(&m[1]), GitAuthProtocol::Ssh, GitAuthReason::Missing);
    }
    if HOSTKEY_FAILED.is_match(output) {
        let host = match HOSTKEY_FOR.captures(output) {
            Some(m) => m[1].to_string(),
            None if remote_hosts.len() == 1 => remote_hosts[0].clone(),
            None => String::new(),
        };
        return problem(host, GitAuthProtocol::Ssh, GitAuthReason::Hostkey);
    }
    None
}

/// The git credential helper started by git for the hub's own git runs (see
/// `git_auth_for`). Answers `get` from `HUB_GIT_CREDENTIALS` (`{host: {username, password}}`),
/// which the hub puts only into the environment of that git process. `store` / `erase`
/// are ignored: logins are managed in the hub settings.
pub fn credential_helper(action: &str, input: &mut impl Read, output: &mut impl Write) -> std::io::Result<()> {
    if action != "get" {
        return Ok(());
    }
    let mut text = String::new();
    input.read_to_string(&mut text)?;
    let mut fields = BTreeMap::new();
    for line in text.split('\n') {
        if let Some(i) = line.find('=').filter(|&i| i > 0) {
            fields.insert(&line[..i], &line[i + 1..]);
        }
    }
    // a login goes over https (plain http on this machine only), to the very port the hub named
    let protocol = fields.get("protocol").copied().unwrap_or("");
    let host = fields.get("host").copied().unwrap_or("").to_lowercase();
    let (name, port) = match host.rsplit_once(':') {
        Some((name, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => (name, Some(port)),
        _ => (host.as_str(), None),
    };
    if protocol != "https" && !(protocol == "http" && is_loopback(name)) {
        return Ok(());
    }
    let key = host_key(name, port, protocol == "https");
    // malformed: answer nothing, git reports the access error itself
    let creds: BTreeMap<String, Login> =
        std::env::var(CREDENTIALS_ENV).ok().and_then(|v| serde_json::from_str(&v).ok()).unwrap_or_default();
    if let Some(c) = creds.get(&key) {
        write!(output, "username={}\npassword={}\n", c.username, c.password)?;
    }
    Ok(())
}

// ---------- routes (System → Git access; project / group bindings) ----------

use axum::extract::{Path as UrlPath, State};
use axum::http::StatusCode;
use axum::routing::{get as route_get, post};
use axum::{Json, Router};

use crate::AppState;
use crate::http::JsonBody;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/git-logins", route_get(list_route).post(create_route))
        .route("/git-logins/gh-login", post(gh_login_route))
        .route("/git-logins/{id}", route_get(get_route).patch(update_route).delete(delete_route))
        .route("/git-logins/{id}/check", post(crate::git_login_check::check_route))
        .route("/git-logins/{id}/avatar", route_get(crate::git_login_check::avatar_route))
        .route("/projects/{id}/git-logins", route_get(project_get).put(project_put))
        .route("/groups/{id}/git-logins", route_get(group_get).put(group_put))
}

async fn list_route(State(s): State<AppState>) -> ApiResult<Json<Vec<GitLoginInfo>>> {
    s.with(|db, _| list(db))
}

async fn get_route(State(s): State<AppState>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<GitLoginInfo>> {
    s.with(|db, _| login_info(db, &id))
}

/// A body field that must be a string when given (zod's `z.string()`).
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct LoginBody {
    host: Option<String>,
    name: Option<String>,
    username: Option<String>,
    kind: Option<serde_json::Value>,
    secret: Option<String>,
    author_name: Option<String>,
    author_email: Option<String>,
}

impl LoginBody {
    fn input(self) -> ApiResult<GitLoginInput> {
        let kind = match &self.kind {
            None => None,
            Some(v) => Some(match v.as_str() {
                Some("token") => GitLoginKind::Token,
                Some("password") => GitLoginKind::Password,
                _ => return Err(HttpError::bad_request("kind: kind must be token or password")),
            }),
        };
        Ok(GitLoginInput {
            host: self.host,
            name: self.name,
            username: self.username,
            kind,
            secret: self.secret,
            author_name: self.author_name,
            author_email: self.author_email,
        })
    }
}

async fn create_route(State(s): State<AppState>, JsonBody(b): JsonBody<LoginBody>) -> ApiResult<(StatusCode, Json<GitLoginInfo>)> {
    // required by the body schema: the field's own message comes from `create`
    for (field, given) in
        [("host", b.host.is_some()), ("username", b.username.is_some()), ("kind", b.kind.is_some()), ("secret", b.secret.is_some())]
    {
        if !given {
            return Err(HttpError::bad_request(format!("{field}: Invalid input: expected string, received undefined")));
        }
    }
    let input = b.input()?;
    Ok((StatusCode::CREATED, s.with(|db, cfg| create(db, &cfg.data_dir, &input))?))
}

async fn update_route(
    State(s): State<AppState>,
    UrlPath(id): UrlPath<String>,
    JsonBody(b): JsonBody<LoginBody>,
) -> ApiResult<Json<GitLoginInfo>> {
    let input = b.input()?;
    s.with(|db, cfg| update(db, &cfg.data_dir, &id, &input))
}

async fn delete_route(State(s): State<AppState>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Vec<GitLoginInfo>>> {
    s.with(|db, _| delete(db, &id))
}

#[derive(serde::Deserialize)]
struct BindingsBody {
    bindings: Vec<BindingInput>,
}

fn check_bindings(b: &BindingsBody) -> ApiResult<()> {
    if b.bindings.len() > 100 {
        return Err(HttpError::bad_request("bindings: Too big: expected array to have <=100 items"));
    }
    Ok(())
}

/// Hosts of all remotes (https and ssh) of these repositories, each once.
async fn hosts_of(paths: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for p in paths {
        for h in crate::git::remote_hosts(Path::new(&p)).await {
            if !out.contains(&h) {
                out.push(h);
            }
        }
    }
    out
}

async fn project_get(State(s): State<AppState>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<GitLoginsOf>> {
    let p = { crate::catalog::project_or_404(&*s.db()?, &id)? };
    let hosts = hosts_of(vec![p.path]).await;
    s.with(|db, _| logins_of(db, Owner::Project(&id), &hosts))
}

async fn project_put(
    State(s): State<AppState>,
    UrlPath(id): UrlPath<String>,
    JsonBody(b): JsonBody<BindingsBody>,
) -> ApiResult<Json<GitLoginsOf>> {
    check_bindings(&b)?;
    let p = {
        let db = s.db()?;
        let p = crate::catalog::project_or_404(&db, &id)?;
        set_bindings(&db, Owner::Project(&id), &b.bindings)?;
        p
    };
    crate::git::sync_author(&s, &p.path, Some(&p.id)).await;
    let hosts = hosts_of(vec![p.path]).await;
    s.with(|db, _| logins_of(db, Owner::Project(&id), &hosts))
}

fn group_members(s: &AppState, id: &str) -> ApiResult<Vec<hubness_core::Project>> {
    let db = s.db()?;
    let g = crate::catalog::group_or_404(&db, id)?;
    crate::catalog::group_projects(&db, &g)
}

async fn group_get(State(s): State<AppState>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<GitLoginsOf>> {
    let members = group_members(&s, &id)?;
    let hosts = hosts_of(members.into_iter().map(|p| p.path).collect()).await;
    s.with(|db, _| logins_of(db, Owner::Group(&id), &hosts))
}

async fn group_put(
    State(s): State<AppState>,
    UrlPath(id): UrlPath<String>,
    JsonBody(b): JsonBody<BindingsBody>,
) -> ApiResult<Json<GitLoginsOf>> {
    check_bindings(&b)?;
    let members = group_members(&s, &id)?;
    set_bindings(&*s.db()?, Owner::Group(&id), &b.bindings)?;
    for p in &members {
        crate::git::sync_author(&s, &p.path, Some(&p.id)).await;
    }
    let hosts = hosts_of(members.into_iter().map(|p| p.path).collect()).await;
    s.with(|db, _| logins_of(db, Owner::Group(&id), &hosts))
}

// ---------- sign-in with the GitHub CLI ----------

/// The gh the hub downloads when the host has none (GitHub's release archives).
const GH_VERSION: &str = "2.83.1";

/// `<data>/gh`: the downloaded gh (`bin/gh`) and a throwaway config for one sign-in.
fn gh_root(data_dir: &Path) -> std::path::PathBuf {
    data_dir.join("gh")
}

/// The sign-in as a shell script (the same text as `ghLoginScript` in `git-auth.ts`):
/// `gh auth login --web` prints a one-time code and the device page, then waits for the
/// approval. The config is a throwaway folder and the token is kept in it (not the system
/// keyring); `ssh` + `--skip-ssh-key` keeps gh away from the git config.
pub fn gh_login_script(root: &str, host: &str) -> String {
    use crate::proc::shq;
    let bin = format!("{root}/bin/gh");
    let dl = format!("{root}/dl");
    let base = format!("https://github.com/cli/cli/releases/download/v{GH_VERSION}/gh_{GH_VERSION}_");
    [
        "set -e".to_string(),
        "fetch() { if command -v curl >/dev/null 2>&1; then curl -fsSL \"$1\"; else wget -qO- \"$1\"; fi; }".into(),
        "if command -v gh >/dev/null 2>&1; then GH=gh; else".into(),
        format!("  GH={}", shq(&bin)),
        "  if [ ! -x \"$GH\" ]; then".into(),
        "    case \"$(uname -s)-$(uname -m)\" in".into(),
        "      Linux-x86_64) A=linux_amd64 ;; Linux-aarch64|Linux-arm64) A=linux_arm64 ;; Darwin-arm64) A=macOS_arm64 ;; Darwin-x86_64) A=macOS_amd64 ;;".into(),
        "      *) echo 'No GitHub CLI for this platform: install gh'; exit 1 ;;".into(),
        "    esac".into(),
        format!("    echo \"Downloading the GitHub CLI {GH_VERSION}…\""),
        format!("    rm -rf {d} && mkdir -p {d} {b}", d = shq(&dl), b = shq(&format!("{root}/bin"))),
        "    case \"$A\" in".into(),
        format!("      macOS*) fetch \"{base}$A.zip\" > {z} && (cd {d} && unzip -q gh.zip) ;;", z = shq(&format!("{dl}/gh.zip")), d = shq(&dl)),
        format!("      *) fetch \"{base}$A.tar.gz\" | tar -xz -C {} ;;", shq(&dl)),
        "    esac".into(),
        format!("    cp {}/gh_{GH_VERSION}_\"$A\"/bin/gh \"$GH\"", shq(&dl)),
        format!("    rm -rf {}", shq(&dl)),
        "  fi".into(),
        "fi".into(),
        format!("export GH_CONFIG_DIR={}", shq(&format!("{root}/config"))),
        "rm -rf \"$GH_CONFIG_DIR\"".into(),
        format!(
            "BROWSER=true GH_BROWSER=true \"$GH\" auth login --hostname {} --git-protocol ssh --skip-ssh-key --web --scopes workflow --insecure-storage </dev/null",
            shq(host)
        ),
    ]
    .join("\n")
}

/// After a successful sign-in: the token and the account name from gh. It renews the login
/// asked for (`login_id`), else the host's login of that account, else becomes a new login;
/// the throwaway gh config is removed either way.
fn gh_collect(db: &Connection, data_dir: &Path, host: &str, login_id: Option<&str>) -> ApiResult<()> {
    let root = gh_root(data_dir);
    let config = root.join("config");
    let own = root.join("bin").join("gh");
    let gh = if own.is_file() { own } else { std::path::PathBuf::from("gh") };
    let run = |args: &[&str]| -> Option<String> {
        let out = crate::proc::exec(&gh, args).envs([("GH_CONFIG_DIR", &config)]).timeout(std::time::Duration::from_secs(60)).run_sync();
        let text = out.out.trim().to_string();
        (out.ok() && !text.is_empty()).then_some(text)
    };
    let token = run(&["auth", "token", "--hostname", host]);
    let login = run(&["api", "--hostname", host, "user", "--jq", ".login"]);
    let _ = std::fs::remove_dir_all(&config);
    let token = token.ok_or_else(|| HttpError::new(502, "gh signed in but gave no token"))?;
    let username = login.unwrap_or_else(|| "git".into());
    let asked = match login_id {
        Some(id) => get(db, id)?.filter(|r| r.host == host),
        None => None,
    };
    let same = match asked {
        Some(r) => Some(r),
        None => rows(db)?.into_iter().find(|r| r.host == host && (r.username == username || r.account == username)),
    };
    let input = GitLoginInput {
        host: Some(host.to_string()),
        username: Some(username),
        kind: Some(GitLoginKind::Token),
        secret: Some(token),
        ..Default::default()
    };
    match same {
        Some(r) => update(db, data_dir, &r.id, &GitLoginInput { host: None, ..input }).map(|_| ()),
        None => create(db, data_dir, &input).map(|_| ()),
    }
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct GhBody {
    host: Option<String>,
    login_id: Option<String>,
    #[serde(flatten)]
    size: crate::runs::TermSize,
}

/// Sign in to a GitHub host with the GitHub CLI (a terminal job); on success the token is
/// saved (see `gh_collect`).
async fn gh_login_route(State(s): State<AppState>, JsonBody(b): JsonBody<GhBody>) -> ApiResult<(StatusCode, Json<hubness_core::JobInfo>)> {
    b.size.check()?;
    let host = normalize_host(b.host.as_deref().unwrap_or("")).ok_or_else(|| HttpError::bad_request("host: a domain like github.com"))?;
    let data_dir = s.config().data_dir.clone();
    let root = gh_root(&data_dir).to_string_lossy().into_owned();
    let db = s.db.clone();
    let h = host.clone();
    let login_id = b.login_id.clone();
    let on_exit: crate::terminal::ExitFn = Box::new(move |code| {
        if code != Some(0) {
            let _ = std::fs::remove_dir_all(gh_root(&data_dir).join("config"));
            return;
        }
        let db = db.lock().unwrap_or_else(|e| e.into_inner());
        if let Err(e) = gh_collect(&db, &data_dir, &h, login_id.as_deref()) {
            eprintln!("hubness: gh sign-in for {h}: {}", e.message);
        }
    });
    let job = crate::terminal::start_job(crate::terminal::JobOpts {
        title: format!("gh · {host}"),
        command: gh_login_script(&root, &host),
        display: Some(format!("gh auth login --hostname {host} --web")),
        cols: b.size.cols,
        rows: b.size.rows,
        on_exit: Some(on_exit),
        ..Default::default()
    });
    Ok((StatusCode::CREATED, Json(job)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gh_login_keeps_away_from_the_keyring_and_git_config() {
        let s = gh_login_script("/d/gh", "github.com");
        assert!(s.contains("--insecure-storage") && s.contains("--git-protocol ssh --skip-ssh-key"));
        assert!(s.contains("gh_2.83.1_"));
        if let Ok(out) = std::env::var("HUBNESS_PRINT_GH_SCRIPT") {
            std::fs::write(out, &s).unwrap();
        }
    }

    #[test]
    fn normalizes_hosts() {
        assert_eq!(normalize_host("https://user@GitLab.example.com:8443/x").as_deref(), Some("gitlab.example.com"));
        assert_eq!(normalize_host(" github.com ").as_deref(), Some("github.com"));
        assert_eq!(normalize_host("bad_host"), None);
        assert_eq!(normalize_host(""), None);
    }

    #[test]
    fn reads_a_git_credential_encrypted_by_the_typescript_server() {
        // produced by apps/server/src/git-auth.ts setGitCredential('github.com', {kind: 'token', secret: 'ghp_tökén'})
        // with HUBNESS_SECRET_KEY = the material below
        let keys = secrets::keys_from(&["test-key-material-that-is-32-chars-long!"]);
        let blob = "v1:08cd82e9:S/cVGSBkHljvqpRp:yzjHwGw+uxnbcaUDD8PDWg==:HjasIpX/B7At/YE=";
        assert_eq!(secrets::decrypt(&keys, NS, "github.com", blob).unwrap(), "ghp_tökén");
        assert!(secrets::decrypt(&keys, NS, "gitlab.com", blob).is_err(), "bound to the host");
    }

    #[test]
    fn recognises_access_refusals() {
        let p = auth_problem("fatal: could not read Username for 'https://GitHub.com': terminal prompts disabled", &[]).unwrap();
        assert_eq!((p.host.as_str(), p.protocol, p.reason), ("github.com", GitAuthProtocol::Https, GitAuthReason::Missing));
        let p = auth_problem("remote: x\nfatal: Authentication failed for 'https://gitlab.com/a/b.git/'", &[]).unwrap();
        assert_eq!(p.reason, GitAuthReason::Rejected);
        let p = auth_problem("fatal: unable to access 'https://h.io/a/': The requested URL returned error: 403", &[]).unwrap();
        assert_eq!((p.host.as_str(), p.reason), ("h.io", GitAuthReason::Rejected));
        let p = auth_problem("git@github.com: Permission denied (publickey).", &[]).unwrap();
        assert_eq!((p.host.as_str(), p.protocol), ("github.com", GitAuthProtocol::Ssh));
        let p = auth_problem("Host key verification failed.", &["only.example".into()]).unwrap();
        assert_eq!((p.host.as_str(), p.reason), ("only.example", GitAuthReason::Hostkey));
        assert!(auth_problem("fatal: not a git repository", &[]).is_none());
    }

    #[test]
    fn helper_answers_get_only() {
        let mut out = vec![];
        credential_helper("store", &mut "protocol=https\nhost=x\n".as_bytes(), &mut out).unwrap();
        assert!(out.is_empty());
        credential_helper("get", &mut "protocol=ssh\nhost=x\n".as_bytes(), &mut out).unwrap();
        assert!(out.is_empty());
    }

    #[test]
    fn a_login_goes_over_https_to_the_port_the_remote_names() {
        let t = |url: &str| https_target(url).map(|t| (t.host, t.key, t.path, t.https));
        let some = |host: &str, key: &str, path: &str, https: bool| Some((host.to_string(), key.to_string(), path.to_string(), https));
        assert_eq!(t("https://Git.Example.com/acme/api.git"), some("git.example.com", "git.example.com", "acme/api", true));
        assert_eq!(t("https://me@git.example.com:8443/acme/api/"), some("git.example.com", "git.example.com:8443", "acme/api", true));
        assert_eq!(t("https://git.example.com:443/x.git").unwrap().1, "git.example.com", "the scheme's own port");
        assert_eq!(t("http://git.example.com/acme/api.git"), None, "plain http to another machine: no login");
        assert_eq!(t("http://127.0.0.1:3000/r.git").unwrap().1, "127.0.0.1:3000");
        assert_eq!(t("http://localhost/r.git").unwrap().1, "localhost");
        assert_eq!(t("git@git.example.com:acme/api.git"), None);

        // the helper answers for exactly the address the hub named (one test: it reads the process environment)
        let creds =
            r#"{"git.example.com:8443":{"username":"alice","password":"tok3n"},"127.0.0.1:3000":{"username":"l","password":"local"}}"#;
        // SAFETY: no other test of this crate reads or writes this variable
        unsafe { std::env::set_var(CREDENTIALS_ENV, creds) };
        let fill = |protocol: &str, host: &str| {
            let mut out = vec![];
            credential_helper("get", &mut format!("protocol={protocol}\nhost={host}\n").as_bytes(), &mut out).unwrap();
            String::from_utf8(out).unwrap()
        };
        assert_eq!(fill("https", "git.example.com:8443"), "username=alice\npassword=tok3n\n");
        assert_eq!(fill("https", "GIT.example.com:8443"), "username=alice\npassword=tok3n\n");
        assert_eq!(fill("https", "git.example.com"), "", "another port of the host");
        assert_eq!(fill("https", "git.example.com:9000"), "");
        assert_eq!(fill("http", "git.example.com:8443"), "", "never over plain http");
        assert_eq!(fill("https", "sub.git.example.com:8443"), "");
        assert_eq!(fill("http", "127.0.0.1:3000"), "username=l\npassword=local\n", "this machine");
        unsafe { std::env::remove_var(CREDENTIALS_ENV) };
    }

    #[test]
    fn remote_urls_are_read_from_a_config_file() {
        let text = "[core]\n\tbare = false\n[remote \"origin\"]\n\turl = https://git.example.com:8443/acme/api.git\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n\tpushurl = \"https://git.example.com:8443/acme/api.git\" # same\n[branch \"main\"]\n\tremote = origin\n[url \"x\"]\n\tinsteadOf = y\n";
        assert_eq!(remote_urls_in_config(text), ["https://git.example.com:8443/acme/api.git", "https://git.example.com:8443/acme/api.git"]);
    }

    /// What git would answer for an address with the turn's variables: the scopes are matched
    /// the way git does (host and port exactly, the path by whole segments, the longest wins).
    fn answer(access: &AgentAccess, host: &str, path: &str) -> String {
        let get = |k: &str| access.env.iter().find(|(key, _)| key == k).map(|(_, v)| v.clone());
        let n: usize = get("GIT_CONFIG_COUNT").and_then(|v| v.parse().ok()).unwrap_or(0);
        let mut best: Option<(usize, String)> = None;
        for i in 0..n {
            let key = get(&format!("GIT_CONFIG_KEY_{i}")).unwrap();
            let scope = key.strip_prefix("credential.https://").and_then(|k| k.strip_suffix(".helper")).unwrap();
            let (scope_host, scope_path) = scope.split_once('/').unwrap_or((scope, ""));
            let fits = scope_host == host && (scope_path.is_empty() || path == scope_path || path.starts_with(&format!("{scope_path}/")));
            if fits && best.as_ref().is_none_or(|(len, _)| scope.len() >= *len) {
                best = Some((scope.len(), get(&format!("GIT_CONFIG_VALUE_{i}")).unwrap()));
            }
        }
        let helper = best.map(|(_, v)| v).unwrap_or_default();
        (0..4).find(|i| helper == agent_helper(*i)).and_then(|i| get(&format!("HUB_GIT_PASS_{i}"))).unwrap_or_default()
    }

    #[test]
    fn the_agents_login_per_port_and_per_repository_of_a_group_session() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let db = Connection::open_in_memory().unwrap();
        crate::db::init(&db).unwrap();
        let login = |name: &str, secret: &str| {
            let b = GitLoginInput {
                host: Some("git.example.com".into()),
                name: Some(name.into()),
                username: Some(name.to_lowercase()),
                kind: Some(GitLoginKind::Token),
                secret: Some(secret.into()),
                ..Default::default()
            };
            create(&db, &data, &b).unwrap().id
        };
        let (one, two) = (login("One", "tok-one"), login("Two", "tok-two"));
        let project = |name: &str, remote: &str| {
            let dir = tmp.path().join(name);
            std::fs::create_dir_all(dir.join(".git")).unwrap();
            std::fs::write(dir.join(".git/config"), format!("[remote \"origin\"]\n\turl = {remote}\n")).unwrap();
            db.execute(
                "INSERT INTO projects (id, name, path, created_at, updated_at) VALUES (?, ?, ?, 't', 't')",
                (name, name, crate::paths::to_string(&dir)),
            )
            .unwrap();
            name.to_string()
        };
        let api = project("api", "https://git.example.com:8443/acme/api.git");
        let web = project("web", "https://git.example.com:8443/acme/web.git");
        let docs = project("docs", "https://git.example.com:8443/acme/docs");
        db.execute("INSERT INTO project_groups (id, name, created_at, updated_at) VALUES ('g', 'G', 't', 't')", []).unwrap();
        for p in [&api, &web, &docs] {
            db.execute("INSERT INTO group_members (group_id, project_id) VALUES ('g', ?)", [p]).unwrap();
        }
        let bind = |project: &str, login_id: &str, agents: bool| {
            set_bindings(&db, Owner::Project(project), &[BindingInput { login_id: login_id.into(), agents: Some(agents) }]).unwrap()
        };

        // a project session: the host's login also answers on the remote's port
        bind(&api, &one, true);
        let single = agent_git_access(&db, &data, &[Owner::Project(&api)]).unwrap();
        assert_eq!(answer(&single, "git.example.com:8443", "acme/api.git"), "tok-one");
        assert_eq!(answer(&single, "git.example.com", "acme/api.git"), "tok-one");
        assert_eq!(answer(&single, "git.example.com:9000", "acme/api.git"), "", "a port no remote names");
        assert_eq!(single.context.lines().filter(|l| l.starts_with("- ")).collect::<Vec<_>>(), ["- git.example.com — as `one` (One)"]);

        // a group session: api pushes as One, web as Two, docs (bound, but not for agents) with nothing
        bind(&web, &two, true);
        bind(&docs, &two, false);
        let owners = [Owner::Group("g"), Owner::Project(&api), Owner::Project(&web), Owner::Project(&docs)];
        let access = agent_git_access(&db, &data, &owners).unwrap();
        assert_eq!(answer(&access, "git.example.com:8443", "acme/api.git"), "tok-one");
        assert_eq!(answer(&access, "git.example.com:8443", "acme/web.git"), "tok-two");
        assert_eq!(answer(&access, "git.example.com:8443", "acme/web"), "tok-two");
        assert_eq!(answer(&access, "git.example.com:8443", "acme/web/info/refs"), "tok-two");
        assert_eq!(answer(&access, "git.example.com:8443", "acme/docs"), "", "its own binding is not for agents");
        assert_eq!(answer(&access, "git.example.com:8443", "acme/docs.git"), "");
        assert_eq!(answer(&access, "git.example.com:8443", "acme/other.git"), "tok-one", "the rest of the host: the first owner's login");
        assert!(access.context.contains("\n- git.example.com:8443/acme/web — as `two` (Two)"));
        assert!(access.context.contains("\n- git.example.com:8443/acme/docs — no login for agents"));
        let config: String = access.env.iter().filter(|(k, _)| k.starts_with("GIT_CONFIG_")).map(|(_, v)| v.as_str()).collect();
        assert!(!config.contains("tok-"), "the secrets are only in their own variables");
        // the same keys, in the same order, as git-auth.ts gives (hosts, their ports, then the repositories)
        let keys: Vec<&str> = access.env.iter().filter(|(k, _)| k.starts_with("GIT_CONFIG_KEY_")).map(|(_, v)| v.as_str()).collect();
        assert_eq!(
            keys,
            [
                "credential.https://git.example.com.helper",
                "credential.https://git.example.com.helper",
                "credential.https://git.example.com:8443.helper",
                "credential.https://git.example.com:8443.helper",
                "credential.https://git.example.com:8443/acme/web.helper",
                "credential.https://git.example.com:8443/acme/web.helper",
                "credential.https://git.example.com:8443/acme/web.git.helper",
                "credential.https://git.example.com:8443/acme/web.git.helper",
                "credential.https://git.example.com:8443/acme/docs.helper",
                "credential.https://git.example.com:8443/acme/docs.git.helper",
            ]
        );
    }

    #[test]
    fn a_login_is_used_only_where_it_was_picked() {
        let tmp = tempfile::tempdir().unwrap();
        let db = Connection::open_in_memory().unwrap();
        crate::db::init(&db).unwrap();
        let login = |username: &str| {
            let b = GitLoginInput {
                host: Some("github.com".into()),
                username: Some(username.into()),
                kind: Some(GitLoginKind::Token),
                secret: Some(format!("tok-{username}")),
                ..Default::default()
            };
            create(&db, tmp.path(), &b).unwrap().id
        };
        let (first, second) = (login("first"), login("second"));
        assert_eq!(list(&db).unwrap().iter().map(|l| l.id.as_str()).collect::<Vec<_>>(), [&first, &second], "in the order they were added");
        for p in ["p", "q"] {
            db.execute(
                "INSERT INTO projects (id, name, path, created_at, updated_at) VALUES (?, ?, ?, 't', 't')",
                (p, p, format!("/r/{p}")),
            )
            .unwrap();
        }
        db.execute("INSERT INTO project_groups (id, name, created_at, updated_at) VALUES ('g', 'G', 't', 't')", []).unwrap();
        db.execute("INSERT INTO group_members (group_id, project_id) VALUES ('g', 'q')", []).unwrap();
        let urls = ["https://github.com/acme/api.git".to_string()];

        // the host has logins, nobody picked one: no login, with a project and without
        for owner in [None, Some(Owner::Project("p")), Some(Owner::Project("q")), Some(Owner::Group("g"))] {
            let r = resolve_login(&db, owner, "github.com").unwrap();
            assert!(r.login.is_none() && !r.agents && r.source == GitLoginSource::None && r.group_id.is_none());
            assert!(git_auth_for(&db, tmp.path(), &urls, Pick::Owner(owner)).unwrap().args.is_empty());
        }
        let of = logins_of(&db, Owner::Project("p"), &["github.com".to_string()]).unwrap();
        assert_eq!(of.effective.len(), 1);
        assert_eq!((of.effective[0].login_id.as_deref(), of.effective[0].source), (None, GitLoginSource::None));

        // the project's own, and the group's for its members
        bind_login(&db, "p", &second).unwrap();
        set_bindings(&db, Owner::Group("g"), &[BindingInput { login_id: first.clone(), agents: None }]).unwrap();
        let r = resolve_login(&db, Some(Owner::Project("p")), "github.com").unwrap();
        assert_eq!((r.login.map(|l| l.id), r.source), (Some(second.clone()), GitLoginSource::Project));
        let r = resolve_login(&db, Some(Owner::Project("q")), "github.com").unwrap();
        assert_eq!((r.login.map(|l| l.id), r.source, r.group_id.as_deref()), (Some(first.clone()), GitLoginSource::Group, Some("g")));
        assert!(resolve_login(&db, None, "github.com").unwrap().login.is_none(), "a run without a project still has none");

        // a deleted login leaves its project without one: nothing takes its place
        delete(&db, &second).unwrap();
        assert!(resolve_login(&db, Some(Owner::Project("p")), "github.com").unwrap().login.is_none());
    }

    #[test]
    fn an_emptied_author_is_remembered_until_one_is_given_again() {
        let tmp = tempfile::tempdir().unwrap();
        let db = Connection::open_in_memory().unwrap();
        crate::db::init(&db).unwrap();
        let b = GitLoginInput {
            host: Some("github.com".into()),
            username: Some("me".into()),
            kind: Some(GitLoginKind::Token),
            secret: Some("ghp".into()),
            author_name: Some("Me".into()),
            author_email: Some("me@example.com".into()),
            ..Default::default()
        };
        let id = create(&db, tmp.path(), &b).unwrap().id;
        let cleared =
            || db.query_row("SELECT COUNT(*) FROM kv WHERE key = ?", [author_cleared_key(&id)], |r| r.get::<_, i64>(0)).unwrap() == 1;
        let author = |name: &str, email: &str| GitLoginInput {
            author_name: Some(name.into()),
            author_email: Some(email.into()),
            ..Default::default()
        };
        assert!(!cleared());
        update(&db, tmp.path(), &id, &author("", "")).unwrap();
        assert!(cleared(), "emptied by the person");
        update(&db, tmp.path(), &id, &GitLoginInput { name: Some("Home".into()), ..author("", "") }).unwrap();
        assert!(cleared(), "the form saved again as it is");
        update(&db, tmp.path(), &id, &author("Me", "me@example.com")).unwrap();
        assert!(!cleared());
        update(&db, tmp.path(), &id, &author("", "")).unwrap();
        delete(&db, &id).unwrap();
        assert!(!cleared(), "gone with the login");
    }
}
