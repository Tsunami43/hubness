//! Git logins — a port of `git-auth.ts` and `git-credential-helper.ts`.
//!
//! Several logins (token or login + password over https) per host. One of a host's logins is
//! its default; a project or a group may pick another one for a host (its binding), and the
//! login a project uses for a host is: the project's own → one of its groups' → the host's
//! default → none. The hub's own git runs (fetch / pull / push from the Git panel, clone) get
//! it through our credential helper (`hubness git-credential-helper`) via the environment of
//! that one git process — never via argv. An agent gets a project's login only when its
//! binding says so (`agents`), and then only for that host (`agent_git_access`). The secret
//! is encrypted like project secrets (`secrets.rs`, same rows as the TS server), the host
//! being its context.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::LazyLock;

use hubness_core::{
    GitAuthProblem, GitAuthProtocol, GitAuthReason, GitLoginBinding, GitLoginChoice, GitLoginInfo, GitLoginInput, GitLoginKind,
    GitLoginSource, GitLoginStatus, GitLoginsOf,
};
use regex::Regex;
use rusqlite::{Connection, OptionalExtension};

use crate::db::now;
use crate::error::{ApiResult, HttpError};
use crate::git_providers::{js_trim, parse_remote};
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
    pub is_default: bool,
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

const COLS: &str = "id, host, name, username, kind, secret, is_default, author_name, author_email, created_at, updated_at, check_status, checked_at, check_error, account, avatar IS NOT NULL";

fn to_row(r: &rusqlite::Row) -> rusqlite::Result<Row> {
    Ok(Row {
        id: r.get(0)?,
        host: r.get(1)?,
        name: r.get(2)?,
        username: r.get(3)?,
        kind: r.get(4)?,
        secret: r.get(5)?,
        is_default: r.get(6)?,
        author_name: r.get(7)?,
        author_email: r.get(8)?,
        created_at: r.get(9)?,
        updated_at: r.get(10)?,
        check_status: r.get(11)?,
        checked_at: r.get(12)?,
        check_error: r.get(13)?,
        account: r.get(14)?,
        has_avatar: r.get(15)?,
    })
}

/// By host, the default first, then in the order they were added.
pub(crate) fn rows(db: &Connection) -> rusqlite::Result<Vec<Row>> {
    let mut st = db.prepare(&format!("SELECT {COLS} FROM git_logins ORDER BY host, is_default DESC, created_at, id"))?;
    st.query_map([], to_row)?.collect()
}

pub(crate) fn get(db: &Connection, id: &str) -> rusqlite::Result<Option<Row>> {
    db.query_row(&format!("SELECT {COLS} FROM git_logins WHERE id = ?"), [id], to_row).optional()
}

fn default_of(db: &Connection, host: &str) -> rusqlite::Result<Option<Row>> {
    db.query_row(&format!("SELECT {COLS} FROM git_logins WHERE host = ? AND is_default = 1"), [host], to_row).optional()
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
        is_default: r.is_default,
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

/// Make it the host's default (the previous one stops being it).
fn make_default(db: &Connection, id: &str, host: &str) -> rusqlite::Result<()> {
    db.execute("UPDATE git_logins SET is_default = 0 WHERE host = ? AND id != ?", (host, id))?;
    db.execute("UPDATE git_logins SET is_default = 1 WHERE id = ?", [id])?;
    Ok(())
}

/// A host with logins always has a default: the oldest one when none is.
fn ensure_default(db: &Connection, host: &str) -> rusqlite::Result<()> {
    if default_of(db, host)?.is_some() {
        return Ok(());
    }
    let first: Option<String> =
        db.query_row("SELECT id FROM git_logins WHERE host = ? ORDER BY created_at, id LIMIT 1", [host], |r| r.get(0)).optional()?;
    if let Some(id) = first {
        db.execute("UPDATE git_logins SET is_default = 1 WHERE id = ?", [id])?;
    }
    Ok(())
}

/// `POST /git-logins`: a host's first login becomes its default.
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
        if b.is_default == Some(true) {
            make_default(db, &id, &host)?;
        }
        ensure_default(db, &host)?;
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
    if b.is_default == Some(false) && row.is_default {
        return Err(HttpError::bad_request("A host keeps a default login: make another one the default"));
    }
    let blob = match &secret {
        Some(s) => Some(secrets::encrypt(&secrets::keys(data_dir)?, NS, &row.host, s)?),
        None => None,
    };
    crate::db::tx(db, || -> ApiResult<()> {
        db.execute(
            "UPDATE git_logins SET name = ?, author_name = ?, author_email = ? WHERE id = ?",
            (&name, &author_name, &author_email, id),
        )?;
        if let Some(blob) = &blob {
            // a new login is a new question: what the last check said no longer holds
            db.execute(
                "UPDATE git_logins SET username = ?, kind = ?, secret = ?, updated_at = ?, check_status = '', checked_at = NULL, check_error = '', account = '', avatar = NULL, avatar_type = '' WHERE id = ?",
                rusqlite::params![username, kind.as_str(), blob, now(), id],
            )?;
        }
        if b.is_default == Some(true) {
            make_default(db, id, &row.host)?;
        }
        Ok(())
    })?;
    login_info(db, id)
}

/// `DELETE /git-logins/:id`: its bindings go with it; another login of the host becomes the default.
pub fn delete(db: &Connection, id: &str) -> ApiResult<Vec<GitLoginInfo>> {
    if let Some(row) = get(db, id)? {
        crate::db::tx(db, || -> ApiResult<()> {
            db.execute("DELETE FROM git_logins WHERE id = ?", [id])?;
            ensure_default(db, &row.host)?;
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

/// The login of an owner for a host: the project's own → one of its groups' → the host's default.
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
    Ok(match default_of(db, host)? {
        Some(d) => Resolved { login: Some(d), agents: false, source: GitLoginSource::Default, group_id: None },
        None => Resolved { login: None, agents: false, source: GitLoginSource::None, group_id: None },
    })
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
    Ok(resolve_login(db, owner, host)?
        .login
        .filter(|l| !l.author_name.is_empty() || !l.author_email.is_empty())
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

/// Which logins a git run uses: the owner's (see `resolve_login`, `None` — the hosts'
/// defaults), or exactly one login for its host / none at all (a clone with a chosen login).
pub(crate) enum Pick<'a> {
    Owner(Option<Owner<'a>>),
    Login(Option<&'a Row>),
}

/// `-c` options and environment that make git use the stored logins for these remote
/// URLs. The first empty `credential.helper` clears helpers from every config level
/// (including the repository's own), so the login isn't also passed to them on
/// `store`. Nothing is returned when no login is stored for these hosts, and git
/// keeps the user's own helpers.
pub(crate) fn git_auth_for(db: &Connection, data_dir: &Path, urls: &[String], pick: Pick) -> ApiResult<GitAuth> {
    let mut hosts: Vec<String> = urls
        .iter()
        .filter(|u| {
            let t = js_trim(u).to_ascii_lowercase();
            t.starts_with("http://") || t.starts_with("https://")
        })
        .filter_map(|u| parse_remote(u).map(|r| r.host))
        .filter(|h| !h.is_empty())
        .collect();
    hosts.sort();
    hosts.dedup();
    let mut creds = BTreeMap::new();
    let mut keys = None;
    for host in hosts {
        let row = match &pick {
            Pick::Owner(o) => resolve_login(db, *o, &host)?.login,
            Pick::Login(l) => l.filter(|l| l.host == host).cloned(),
        };
        let Some(r) = row else { continue };
        if keys.is_none() {
            keys = Some(secrets::keys(data_dir)?);
        }
        // secret key rotated without the old one: behave as if nothing is stored
        if let Ok(password) = secrets::decrypt(keys.as_ref().expect("keys"), NS, &r.host, &r.secret) {
            creds.insert(host, Login { username: r.username, password });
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

/// The logins an agent's turn may use: the owners' bindings marked `agents`, each host once
/// (the first owner wins). Git gets them through `GIT_CONFIG_*` for exactly those hosts: an
/// empty helper first clears the user's own helpers for that host, other hosts keep theirs.
pub fn agent_git_access(db: &Connection, data_dir: &Path, owners: &[Owner]) -> ApiResult<AgentAccess> {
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
            let r = resolve_login(db, Some(*o), &host)?;
            if let Some(login) = r.login
                && r.agents
                && r.source != GitLoginSource::Default
            {
                picked.push((host, login));
            }
        }
    }
    if picked.is_empty() {
        return Ok(AgentAccess::default());
    }
    let keys = secrets::keys(data_dir)?;
    let mut env = vec![];
    let mut lines = vec![];
    let mut n: i64 = std::env::var("GIT_CONFIG_COUNT").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0);
    let mut i = 0usize;
    for (host, login) in picked {
        let Ok(password) = secrets::decrypt(&keys, NS, &login.host, &login.secret) else { continue };
        env.push((format!("HUB_GIT_USER_{i}"), login.username.clone()));
        env.push((format!("HUB_GIT_PASS_{i}"), password));
        for value in [String::new(), agent_helper(i)] {
            env.push((format!("GIT_CONFIG_KEY_{n}"), format!("credential.https://{host}.helper")));
            env.push((format!("GIT_CONFIG_VALUE_{n}"), value));
            n += 1;
        }
        let who = if login.account.is_empty() { &login.username } else { &login.account };
        let name = if login.name.is_empty() { String::new() } else { format!(" ({})", login.name.replace('\n', " ")) };
        lines.push(format!("- {host} — as `{who}`{name}"));
        i += 1;
    }
    if i == 0 {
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
    if !matches!(fields.get("protocol").copied(), Some("https" | "http")) {
        return Ok(());
    }
    let host = fields.get("host").copied().unwrap_or("").to_lowercase();
    let host = PORT.replace(&host, "");
    // malformed: answer nothing, git reports the access error itself
    let creds: BTreeMap<String, Login> =
        std::env::var(CREDENTIALS_ENV).ok().and_then(|v| serde_json::from_str(&v).ok()).unwrap_or_default();
    if let Some(c) = creds.get(host.as_ref()) {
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
    is_default: Option<bool>,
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
            is_default: self.is_default,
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
}
