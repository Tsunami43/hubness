//! Sign-in with user accounts (see `users.rs`).
//!
//! - No account yet (first run): the hub listens on a loopback address only (the server
//!   refuses anything else) and answers nothing but health and `/api/auth/*`.
//!   `/api/auth/status` reports `setup: true`; the account is created from this machine
//!   (`POST /api/auth/setup`) or with `hubness user add <name>`. There is no open mode: a
//!   sandboxed agent shares the host network, so trusting loopback would let it drive the
//!   whole API (and switch its own project out of the sandbox).
//! - With the account every `/api` request and every preview port needs a session:
//!   - API clients (the TUI, scripts) send `Authorization: Bearer <token>` from
//!     `POST /api/auth/login`;
//!   - browsers get the same session as an HttpOnly cookie (EventSource can't send headers).
//! - The hub's MCP server of an agent session calls the hub back with a random token of that
//!   session, passed in its environment. The agent can read it (the MCP server is its child,
//!   maybe in the same sandbox), so it opens only that session's MCP routes
//!   (`POST /api/sessions/<id>/{pane,browser}`), never the rest of the API.
//!
//! The hub doesn't do TLS: across untrusted networks put it behind an HTTPS reverse proxy or
//! a VPN.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use axum::extract::{ConnectInfo, Request};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json};
use hubness_core::{AuthStatus, LoginResponse, User};
use rusqlite::Connection;
use serde::Deserialize;
use serde_json::json;

use crate::AppState;
use crate::config::Config;
use crate::error::{ApiResult, HttpError};
use crate::http::JsonBody;
use crate::users;

pub const COOKIE: &str = "hubness_session";
/// The cookies of the agents' headless browser on the preview ports start with this (see
/// `preview_cookie`, `preview_pass`).
pub const PREVIEW_COOKIE: &str = "hubness_preview";
/// The hub's own cookies all start with this: a previewed app may not set one (`preview.rs`).
pub const COOKIE_PREFIX: &str = "hubness_";
const COOKIE_MAX_AGE: u64 = 30 * 24 * 3600;

static DB: OnceLock<Arc<Mutex<Connection>>> = OnceLock::new();
/// `HUBNESS_HOST` and `HUBNESS_ALLOWED_HOSTS`, lower case (see `known_host`).
static HOSTS: OnceLock<Vec<String>> = OnceLock::new();
/// Session id → the token of its MCP server (see `agent_token`), for the life of the process.
static AGENT_TOKENS: Mutex<Option<HashMap<String, String>>> = Mutex::new(None);

/// Turn sign-in on for this process: the database with the accounts and the host names the
/// hub is known by. Until it is called (tests that build the router directly) nothing is checked.
pub fn init(db: Arc<Mutex<Connection>>, config: &Config) -> std::io::Result<()> {
    let _ = HOSTS.set(std::iter::once(config.host.to_ascii_lowercase()).chain(config.allowed_hosts.iter().cloned()).collect());
    let _ = DB.set(db);
    Ok(())
}

/// The name of a Host header: lower case, without the port, the IPv6 brackets or a final dot.
fn host_name(host: &str) -> String {
    let h = host.trim().to_ascii_lowercase();
    let name = match h.strip_prefix('[') {
        // brackets that never close are no address
        Some(rest) => rest.split_once(']').map_or("", |(name, _)| name),
        None => h.rsplit_once(':').filter(|(_, port)| port.bytes().all(|b| b.is_ascii_digit())).map_or(h.as_str(), |(name, _)| name),
    };
    name.strip_suffix('.').unwrap_or(name).to_string()
}

fn allowed_host(host: &str, extra: &[String]) -> bool {
    let name = host_name(host);
    name == "localhost" || name.parse::<IpAddr>().is_ok() || extra.contains(&name)
}

/// DNS rebinding protection for the first-run setup of a hub without an account: a page of
/// another site can point its own name at 127.0.0.1 and become same-origin with the hub, but
/// the browser still sends that name as Host. Allowed: localhost, an IP address (a page can't
/// be same-origin with one it doesn't serve), `HUBNESS_HOST` and `HUBNESS_ALLOWED_HOSTS`.
/// (With accounts a rebound page has no session cookie: sign-in protects the hub.)
fn known_host(headers: &HeaderMap) -> bool {
    match headers.get(header::HOST) {
        // no Host at all is not a browser
        None => true,
        // bytes outside ASCII are no name the hub is known by
        Some(v) => v.to_str().is_ok_and(|h| allowed_host(h, HOSTS.get().map_or(&[], Vec::as_slice))),
    }
}

/// The token the hub MCP server of `session_id` calls the hub back with (passed only in its
/// environment). It opens nothing but that session's MCP routes (`agent_route`).
pub fn agent_token(session_id: &str) -> Option<String> {
    let mut map = AGENT_TOKENS.lock().unwrap_or_else(|e| e.into_inner());
    let map = map.get_or_insert_with(HashMap::new);
    if let Some(t) = map.get(session_id) {
        return Some(t.clone());
    }
    let t = users::random_token().ok()?;
    map.insert(session_id.to_string(), t.clone());
    Some(t)
}

fn is_agent_token(token: &str) -> bool {
    AGENT_TOKENS.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|m| m.values().any(|t| eq(t, token)))
}

/// The session of an MCP route (`/sessions/<id>/pane|browser|hub`, `/sessions/<id>/hub/<tools
/// or a request id>`, with or without `/api`).
fn agent_route(path: &str) -> Option<&str> {
    let rest = path.strip_prefix("/api").unwrap_or(path).strip_prefix("/sessions/")?;
    let (id, tail) = rest.split_once('/')?;
    let hub = tail == "hub" || tail.strip_prefix("hub/").is_some_and(|t| !t.is_empty() && !t.contains('/'));
    (!id.is_empty() && (matches!(tail, "pane" | "browser") || hub)).then_some(id)
}

/// Who makes a request.
#[derive(Clone, Debug)]
pub enum Principal {
    /// Sign-in is not turned on in this process (tests that build the router directly).
    Open,
    /// The hub MCP server of an agent session, on that session's MCP routes only.
    Agent,
    /// A signed-in user and the session token used.
    User { user: User, token: String },
}

/// What the guard learned about a request, for the handlers.
#[derive(Clone, Debug)]
pub struct Caller {
    pub principal: Option<Principal>,
    /// The peer is this machine and no proxy forwarded the request.
    pub local: bool,
    pub ip: Option<IpAddr>,
}

impl Caller {
    fn user(&self) -> Option<&User> {
        match &self.principal {
            Some(Principal::User { user, .. }) => Some(user),
            _ => None,
        }
    }

    fn token(&self) -> Option<&str> {
        match &self.principal {
            Some(Principal::User { token, .. }) => Some(token),
            _ => None,
        }
    }
}

fn db() -> Option<std::sync::MutexGuard<'static, Connection>> {
    DB.get().map(|d| d.lock().unwrap_or_else(|e| e.into_inner()))
}

fn eq(a: &str, b: &str) -> bool {
    // constant time for equal lengths; the length of a token is not a secret
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Every value the request carries for the cookie `name`. A browser sends all cookies of a
/// name (the one with the longest path first), and any page of the host — a previewed app
/// on another port too — can add its own: the first one is not necessarily the hub's.
fn cookie_values<'a>(headers: &'a HeaderMap, name: &'a str) -> impl Iterator<Item = &'a str> {
    headers.get_all(header::COOKIE).iter().filter_map(|v| v.to_str().ok()).flat_map(|v| v.split(';')).filter_map(move |kv| {
        let (k, v) = kv.trim().split_once('=')?;
        (k == name).then_some(v)
    })
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer ")).map(str::trim)
}

/// The principal behind one token.
fn principal_for(db: &Connection, token: &str) -> Option<Principal> {
    if token.is_empty() {
        return None;
    }
    users::session_user(db, token).ok().flatten().map(|user| Principal::User { user, token: token.to_string() })
}

/// The principal behind the request's credentials (bearer header first, then the session
/// cookies — a few at most are looked up, however many a page planted).
fn authenticate(db: &Connection, headers: &HeaderMap) -> Option<Principal> {
    bearer(headers).into_iter().chain(cookie_values(headers, COOKIE).take(8)).find_map(|t| principal_for(db, t))
}

/// `authenticate`, plus an agent's session token on its own session's MCP routes.
fn identify(db: &Connection, headers: &HeaderMap, path: &str) -> Option<Principal> {
    authenticate(db, headers).or_else(|| {
        let (id, token) = (agent_route(path)?, bearer(headers)?);
        let own = AGENT_TOKENS.lock().unwrap_or_else(|e| e.into_inner()).as_ref()?.get(id).is_some_and(|t| eq(t, token));
        own.then_some(Principal::Agent)
    })
}

fn has_users(db: &Connection) -> bool {
    users::count(db).map(|n| n > 0).unwrap_or(true)
}

/// Is the peer this machine (and not a local reverse proxy relaying someone else)?
fn local_peer(req: &Request) -> (bool, Option<IpAddr>) {
    let ip = req.extensions().get::<ConnectInfo<SocketAddr>>().map(|c| c.0.ip());
    let forwarded = ["x-forwarded-for", "forwarded", "x-real-ip"].iter().any(|h| req.headers().contains_key(*h));
    (ip.is_some_and(|ip| ip.is_loopback()) && !forwarded, ip)
}

/// The name of the cookie with the pass of one preview port. Cookies are shared by every port
/// of a host and the agents' sessions share one browser: one name for all ports would let the
/// preview one session opens take the pass of another session's page away.
pub fn preview_cookie(port: u16) -> String {
    format!("{PREVIEW_COOKIE}_{port}")
}

/// What lets the agents' headless browser through the preview proxy of one port on a hub with
/// accounts. It is not a hub credential: `/api` never reads this cookie, and the value opens
/// nothing but that one preview port — so a previewed app that gets to see it (cookies are
/// shared by every port of a host) learns nothing it can use against the hub.
pub fn preview_pass(port: u16) -> String {
    use sha2::{Digest, Sha256};
    static SECRET: std::sync::LazyLock<String> =
        std::sync::LazyLock::new(|| users::random_token().unwrap_or_else(|_| uuid::Uuid::new_v4().to_string()));
    Sha256::digest(format!("{}:{port}", *SECRET)).iter().map(|b| format!("{b:02x}")).collect()
}

fn preview_authorized(db: &Connection, headers: &HeaderMap, port: u16) -> bool {
    authenticate(db, headers).is_some() || cookie_values(headers, &preview_cookie(port)).any(|v| eq(v, &preview_pass(port)))
}

/// May the request use the preview of `port`? Preview ports listen on the hub's own address:
/// the browser's hub session, or the agents' browser with its pass.
pub fn authorized(headers: &HeaderMap, port: u16) -> bool {
    let Some(db) = db() else { return true };
    preview_authorized(&db, headers, port)
}

/// Drop the hub's own credentials (and the preview passes) before a request goes to a
/// previewed app.
pub fn strip_credentials(headers: &mut HeaderMap) {
    if bearer(headers).is_some_and(|t| is_agent_token(t) || db().is_some_and(|db| principal_for(&db, t).is_some())) {
        headers.remove(header::AUTHORIZATION);
    }
    let rest: Vec<String> = headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .map(str::trim)
        .filter(|kv| !kv.is_empty() && !kv.starts_with(COOKIE_PREFIX))
        .map(String::from)
        .collect();
    headers.remove(header::COOKIE);
    if !rest.is_empty()
        && let Ok(v) = HeaderValue::from_str(&rest.join("; "))
    {
        headers.insert(header::COOKIE, v);
    }
}

/// Drop the cookies of the hub's own names from what a previewed app sets. Cookies ignore the
/// port: an app (or a script in it) that set `hubness_session` with a longer path would shadow
/// the real session and sign the user out of the hub for good.
pub fn strip_set_cookies(headers: &mut HeaderMap) {
    let own = |v: &HeaderValue| v.as_bytes().trim_ascii_start().starts_with(COOKIE_PREFIX.as_bytes());
    if !headers.get_all(header::SET_COOKIE).iter().any(own) {
        return;
    }
    let kept: Vec<HeaderValue> = headers.get_all(header::SET_COOKIE).iter().filter(|v| !own(v)).cloned().collect();
    headers.remove(header::SET_COOKIE);
    for v in kept {
        headers.append(header::SET_COOKIE, v);
    }
}

/// `/api` guard: everything but health and the auth routes needs a session (before the
/// account exists nothing else is open). The handlers get a `Caller`.
pub async fn guard(mut req: Request, next: Next) -> Response {
    let (local, ip) = local_peer(&req);
    // `None` until `init` (tests building the router directly): nothing is checked
    let checked = db().map(|db| (identify(&db, req.headers(), req.uri().path()), has_users(&db)));
    let Some((principal, users_exist)) = checked else {
        req.extensions_mut().insert(Caller { principal: Some(Principal::Open), local, ip });
        return next.run(req).await;
    };
    let path = req.uri().path();
    // the first-run setup is this machine's alone, and a page of another site can only come
    // from this machine's browser: the Host check is for local callers. Anyone else (a phone
    // through Tailscale Serve or a proxy, under whatever name) can't create the account anyway
    // and is told where to create it; what the hub is — health, the auth status — is no secret.
    let about = matches!(path, "/health" | "/auth/status" | "/api/health" | "/api/auth/status");
    if !users_exist && local && !about && !known_host(req.headers()) {
        return HttpError::new(403, "This host name is not allowed: add it to HUBNESS_ALLOWED_HOSTS").into_response();
    }
    let open = path == "/health" || path.starts_with("/auth/") || path == "/api/health" || path.starts_with("/api/auth/");
    if !open && principal.is_none() {
        let msg = if users_exist {
            "Sign in to hubness"
        } else {
            "This hub has no account yet: create it in the web app on the hub's machine or with `hubness user add <name>`"
        };
        return HttpError::new(401, msg).into_response();
    }
    req.extensions_mut().insert(Caller { principal, local, ip });
    next.run(req).await
}

pub fn routes() -> axum::Router<AppState> {
    axum::Router::new()
        .route("/auth/status", get(status))
        .route("/auth/login", post(login))
        .route("/auth/setup", post(setup))
        .route("/auth/logout", post(logout))
}

fn with_db<T>(f: impl FnOnce(&Connection) -> ApiResult<T>) -> ApiResult<T> {
    match db() {
        Some(db) => f(&db),
        None => Err(HttpError::new(503, "Accounts are not available on this server")),
    }
}

/// Hash a password off the async threads.
async fn hash(password: String) -> ApiResult<String> {
    tokio::task::spawn_blocking(move || users::hash_password(&password)).await.map_err(|e| HttpError::new(500, e.to_string()))?
}

/// Password checks at a time: each takes a core and argon2's memory (~19 MiB), and anyone
/// who reaches the hub can ask for one.
static CHECKS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
/// How long a sign-in waits for its turn before it is told to come back.
const CHECK_WAIT: Duration = Duration::from_secs(15);

/// Does the password match? `None` — too many sign-ins at once, this one was not checked.
async fn verify(password: String, hash: Option<String>) -> Option<bool> {
    let _turn = tokio::time::timeout(CHECK_WAIT, CHECKS.acquire()).await.ok()?.ok()?;
    Some(tokio::task::spawn_blocking(move || users::verify_password(&password, hash.as_deref())).await.unwrap_or(false))
}

async fn status(Extension(c): Extension<Caller>) -> Json<AuthStatus> {
    // sign-in is always required; `setup` until the account exists
    let Some(db) = db() else { return Json(AuthStatus { required: false, setup: false, user: None }) };
    Json(AuthStatus { required: true, setup: !has_users(&db), user: c.user().cloned() })
}

#[derive(Deserialize)]
struct Credentials {
    username: String,
    password: String,
}

fn cookie(headers: &HeaderMap, value: &str, max_age: u64) -> String {
    // Secure when the hub is reached through an HTTPS proxy
    let https = headers.get("x-forwarded-proto").and_then(|v| v.to_str().ok()).is_some_and(|p| p.eq_ignore_ascii_case("https"));
    format!("{COOKIE}={value}; Path=/; HttpOnly; SameSite=Lax; Max-Age={max_age}{}", if https { "; Secure" } else { "" })
}

/// A new session: the token in the body for API clients, the cookie for browsers.
fn signed_in(headers: &HeaderMap, user: User) -> ApiResult<Response> {
    let token = with_db(|db| users::create_session(db, &user.id))?;
    let set = cookie(headers, &token, COOKIE_MAX_AGE);
    Ok((StatusCode::OK, [(header::SET_COOKIE, set)], Json(LoginResponse { token, user })).into_response())
}

// ----- failed sign-ins: a growing back-off per username + address -----
//
// After a few failures the next attempts are slowed down, one at a time, and a wrong password
// is answered 429. The right password still signs in: behind a proxy (Tailscale Serve) and for
// this machine's own processes every client has the same address, so refusing outright would
// let anyone — a sandboxed agent too — keep the owner out with five wrong guesses.

const FREE_ATTEMPTS: u32 = 5;
const MAX_LOCK: Duration = Duration::from_secs(15 * 60);
/// The pause before a slowed-down attempt is checked.
const SLOW_PAUSE: Duration = Duration::from_secs(2);
/// Slowed-down attempts are checked one at a time, whatever they name.
static SLOW: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

static FAILURES: Mutex<Option<HashMap<String, (u32, Instant)>>> = Mutex::new(None);

fn limit_key(username: &str, ip: Option<IpAddr>) -> String {
    format!("{}|{}", username.trim().to_lowercase(), ip.map(|i| i.to_string()).unwrap_or_default())
}

/// Seconds the back-off of `key` still lasts.
fn locked_for(key: &str) -> Option<u64> {
    let map = FAILURES.lock().unwrap_or_else(|e| e.into_inner());
    let (n, until) = map.as_ref()?.get(key)?;
    let now = Instant::now();
    (*n >= FREE_ATTEMPTS && *until > now).then(|| (*until - now).as_secs().max(1))
}

/// Count an attempt before its password is checked (a success takes the count back with
/// `clear_failures`), so a burst of parallel guesses can't all pass as "the first few".
/// Returns the seconds of back-off the attempt ran into.
fn count_attempt(key: &str) -> Option<u64> {
    let mut map = FAILURES.lock().unwrap_or_else(|e| e.into_inner());
    let map = map.get_or_insert_with(HashMap::new);
    let now = Instant::now();
    if map.len() > 10_000 {
        map.retain(|_, (_, until)| *until + MAX_LOCK > now);
    }
    let e = map.entry(key.to_string()).or_insert((0, now));
    let locked = (e.0 >= FREE_ATTEMPTS && e.1 > now).then(|| (e.1 - now).as_secs().max(1));
    e.0 += 1;
    if e.0 >= FREE_ATTEMPTS {
        // 30 s after the fifth failure, doubling up to 15 minutes
        let lock = Duration::from_secs(30u64.saturating_mul(1 << (e.0 - FREE_ATTEMPTS).min(10))).min(MAX_LOCK);
        e.1 = now + lock;
    } else {
        e.1 = now;
    }
    locked
}

fn clear_failures(key: &str) {
    if let Some(map) = FAILURES.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        map.remove(key);
    }
}

fn too_many(secs: u64) -> HttpError {
    HttpError::new(429, format!("Too many failed sign-ins: try again in {secs} s"))
}

async fn login(headers: HeaderMap, Extension(c): Extension<Caller>, JsonBody(b): JsonBody<Credentials>) -> ApiResult<Response> {
    let key = limit_key(&b.username, c.ip);
    let found = with_db(|db| Ok(users::find(db, &b.username)?))?;
    let (user, hash) = found.map(|(u, h)| (Some(u), Some(h))).unwrap_or((None, None));
    let locked = count_attempt(&key);
    // in the back-off: one attempt at a time, after a pause
    let _slow = match locked {
        Some(secs) => {
            let Ok(Ok(turn)) = tokio::time::timeout(CHECK_WAIT, SLOW.acquire()).await else { return Err(too_many(secs)) };
            tokio::time::sleep(SLOW_PAUSE).await;
            Some(turn)
        }
        None => None,
    };
    let Some(right) = verify(b.password, hash).await else {
        return Err(HttpError::new(429, "Too many sign-ins at once: try again in a moment"));
    };
    let Some(user) = user.filter(|_| right) else {
        return Err(match locked_for(&key).filter(|_| locked.is_some()) {
            Some(secs) => too_many(secs),
            None => HttpError::new(401, "Wrong username or password"),
        });
    };
    clear_failures(&key);
    signed_in(&headers, user)
}

/// The first account, from this machine only (anyone else could otherwise claim the hub).
async fn setup(headers: HeaderMap, Extension(c): Extension<Caller>, JsonBody(b): JsonBody<Credentials>) -> ApiResult<Response> {
    if with_db(|db| Ok(has_users(db)))? {
        return Err(HttpError::new(409, "The hub already has accounts: sign in"));
    }
    if !c.local {
        return Err(HttpError::new(403, "The first account can only be created on the hub's machine (or with `hubness user add <name>`)"));
    }
    let username = users::check_username(&b.username)?;
    users::check_password(&b.password)?;
    let hash = hash(b.password).await?;
    let user = with_db(|db| users::create_first(db, &username, &hash))?;
    signed_in(&headers, user)
}

async fn logout(headers: HeaderMap, Extension(c): Extension<Caller>) -> Response {
    if let Some(token) = c.token() {
        let _ = with_db(|db| Ok(users::delete_session(db, token)?));
    }
    (StatusCode::OK, [(header::SET_COOKIE, cookie(&headers, "", 0))], Json(json!({ "ok": true }))).into_response()
}

/// Is the address a loopback one (127.0.0.0/8, ::1, localhost)?
pub fn is_loopback(host: &str) -> bool {
    host == "localhost" || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cookies_and_loopback() {
        let mut h = HeaderMap::new();
        h.insert(header::COOKIE, HeaderValue::from_static("a=1; hubness_session=abc; b=2"));
        assert_eq!(cookie_values(&h, COOKIE).collect::<Vec<_>>(), ["abc"]);
        assert!(is_loopback("127.0.0.1") && is_loopback("::1") && is_loopback("localhost"));
        assert!(!is_loopback("0.0.0.0") && !is_loopback("192.168.1.5"));
        assert!(cookie(&h, "t", 10).contains("HttpOnly; SameSite=Lax"));
    }

    #[test]
    fn the_preview_pass_opens_one_preview_port_and_never_the_api() {
        let db = Connection::open_in_memory().unwrap();
        crate::db::init(&db).unwrap();
        let cookie = |v: String| {
            let mut h = HeaderMap::new();
            h.insert(header::COOKIE, HeaderValue::from_str(&v).unwrap());
            h
        };
        let pass = preview_pass(8790);
        assert_eq!(pass.len(), 64);
        assert_eq!(pass, preview_pass(8790));
        assert_ne!(pass, preview_pass(8791), "a pass is for one port");
        assert!(!preview_authorized(&db, &HeaderMap::new(), 8790), "no account yet: previews are closed like the API");
        let mut local = HeaderMap::new();
        local.insert(header::HOST, HeaderValue::from_static("127.0.0.1:8790"));
        assert!(!preview_authorized(&db, &local, 8790), "loopback is not trusted (a sandboxed agent shares it)");

        let user = users::create_first(&db, "alice", "$argon2id$v=19$m=8,t=1,p=1$c2FsdHNhbHQ$aGFzaA").unwrap();
        let session = users::create_session(&db, &user.id).unwrap();
        assert!(!preview_authorized(&db, &HeaderMap::new(), 8790));
        let (name, other) = (preview_cookie(8790), preview_cookie(8791));
        assert_eq!(name, "hubness_preview_8790");
        assert!(preview_authorized(&db, &cookie(format!("{name}={pass}")), 8790), "the agents' browser");
        assert!(!preview_authorized(&db, &cookie(format!("{name}={pass}")), 8791), "not another preview");
        assert!(!preview_authorized(&db, &cookie(format!("{other}={pass}")), 8791), "nor under its name");
        assert!(!preview_authorized(&db, &cookie(format!("{name}=nope")), 8790));
        // two sessions' pages in the one browser: each port keeps its own pass
        let both = cookie(format!("{name}={pass}; {other}={}", preview_pass(8791)));
        assert!(preview_authorized(&db, &both, 8790) && preview_authorized(&db, &both, 8791));
        assert!(preview_authorized(&db, &cookie(format!("{COOKIE}={session}")), 8790), "the user's own browser");

        // the API knows nothing of the pass, under either cookie name or as a bearer token
        assert!(authenticate(&db, &cookie(format!("{name}={pass}"))).is_none());
        assert!(authenticate(&db, &cookie(format!("{COOKIE}={pass}"))).is_none());
        assert!(authenticate(&db, &cookie(format!("{name}={session}"))).is_none(), "nor does it read that cookie at all");
        let mut bearer = HeaderMap::new();
        bearer.insert(header::AUTHORIZATION, HeaderValue::from_str(&format!("Bearer {pass}")).unwrap());
        assert!(authenticate(&db, &bearer).is_none());

        // nothing of the hub's goes on to the previewed app
        let mut h = cookie(format!("a=1; {COOKIE}={session}; {name}={pass}; {other}=x; b=2"));
        strip_credentials(&mut h);
        assert_eq!(h.get(header::COOKIE).unwrap(), "a=1; b=2");
        let mut only = cookie(format!("{name}={pass}"));
        strip_credentials(&mut only);
        assert!(only.get(header::COOKIE).is_none());
    }

    #[test]
    fn host_names_a_browser_may_address_the_hub_by() {
        let extra = ["hub.example".to_string()];
        for host in
            ["localhost", "localhost:8787", "LOCALHOST.", "127.0.0.1:8787", "[::1]:8787", "192.168.1.5", "hub.example", "Hub.Example:443"]
        {
            assert!(allowed_host(host, &extra), "{host}");
        }
        for host in
            ["evil.example", "evil.example:8787", "localhost.evil.example", "127.0.0.1.evil.example", "[evil]", "[127.0.0.1", "[::1", ""]
        {
            assert!(!allowed_host(host, &extra), "{host}");
        }
        let with = |host: &[u8]| {
            let mut h = HeaderMap::new();
            h.insert(header::HOST, HeaderValue::from_bytes(host).unwrap());
            h
        };
        assert!(known_host(&HeaderMap::new()), "no Host at all is not a browser");
        assert!(known_host(&with(b"localhost:8787")) && !known_host(&with(b"evil.example")));
        assert!(!known_host(&with(b"localhost\xff")), "a Host that is not ASCII is no known name");
    }

    #[test]
    fn an_agent_token_opens_only_its_own_sessions_mcp_routes() {
        let db = Connection::open_in_memory().unwrap();
        crate::db::init(&db).unwrap();
        users::create_first(&db, "alice", "$argon2id$v=19$m=8,t=1,p=1$c2FsdHNhbHQ$aGFzaA").unwrap();
        let token = agent_token("s-own").unwrap();
        assert_eq!(agent_token("s-own").unwrap(), token, "one token per session");
        assert_ne!(agent_token("s-other").unwrap(), token);
        let mut h = HeaderMap::new();
        h.insert(header::AUTHORIZATION, HeaderValue::from_str(&format!("Bearer {token}")).unwrap());

        for path in [
            "/sessions/s-own/pane",
            "/sessions/s-own/browser",
            "/api/sessions/s-own/pane",
            "/sessions/s-own/hub",
            "/api/sessions/s-own/hub/tools",
            "/api/sessions/s-own/hub/hub%3Aabc",
        ] {
            assert!(matches!(identify(&db, &h, path), Some(Principal::Agent)), "{path}");
        }
        for path in [
            "/sessions/s-other/pane",
            "/sessions/s-other/browser",
            "/sessions/s-own",
            "/sessions/s-own/messages",
            "/sessions/s-own/pane/x",
            "/sessions//pane",
            "/sessions/s-other/hub",
            "/sessions/s-own/hub/",
            "/sessions/s-own/hub/x/y",
            "/sessions/s-own/approvals/hub:abc",
            "/projects",
            "/projects/p1/environment",
            "/settings",
            "/system/overview",
        ] {
            assert!(identify(&db, &h, path).is_none(), "{path}");
        }
        // nor as a session cookie, nor on a preview port
        let mut c = HeaderMap::new();
        c.insert(header::COOKIE, HeaderValue::from_str(&format!("{COOKIE}={token}")).unwrap());
        assert!(identify(&db, &c, "/sessions/s-own/pane").is_none());
        assert!(!preview_authorized(&db, &h, 8790));
    }

    #[test]
    fn failed_sign_ins_back_off() {
        let key = limit_key(" Someone ", None);
        assert_eq!(key, "someone|");
        for _ in 0..FREE_ATTEMPTS {
            assert_eq!(count_attempt(&key), None, "a few typos are free");
        }
        assert!(locked_for(&key).is_some_and(|s| s <= 30));
        assert!(count_attempt(&key).is_some(), "the next one runs into the back-off");
        assert!(locked_for(&key).is_some_and(|s| s > 30), "and makes it longer");
        clear_failures(&key);
        assert_eq!(locked_for(&key), None);
        assert_eq!(count_attempt(&key), None, "a sign-in starts the count again");
        clear_failures(&key);
    }

    #[test]
    fn a_planted_session_cookie_does_not_hide_the_real_one() {
        let db = Connection::open_in_memory().unwrap();
        crate::db::init(&db).unwrap();
        let user = users::create_first(&db, "alice", "$argon2id$v=19$m=8,t=1,p=1$c2FsdHNhbHQ$aGFzaA").unwrap();
        let session = users::create_session(&db, &user.id).unwrap();
        // a previewed app (the same host, another port) set its own `hubness_session; Path=/api`:
        // the browser sends that one first
        let mut h = HeaderMap::new();
        h.insert(header::COOKIE, HeaderValue::from_str(&format!("{COOKIE}=planted; a=1; {COOKIE}={session}")).unwrap());
        assert!(authenticate(&db, &h).is_some(), "the real session still signs in");
        assert!(preview_authorized(&db, &h, 8790));
        let mut many = HeaderMap::new();
        many.insert(header::COOKIE, HeaderValue::from_str(&format!("{}{COOKIE}={session}", format!("{COOKIE}=x; ").repeat(8))).unwrap());
        assert!(authenticate(&db, &many).is_none(), "a bounded number of lookups per request");

        // and the proxy never passes such a cookie on from the app
        let mut res = HeaderMap::new();
        for v in ["sid=1; Path=/", "hubness_session=planted; Path=/api", " hubness_preview_8790=x", "theme=dark"] {
            res.append(header::SET_COOKIE, HeaderValue::from_static(v));
        }
        strip_set_cookies(&mut res);
        let left: Vec<_> = res.get_all(header::SET_COOKIE).iter().map(|v| v.to_str().unwrap()).collect();
        assert_eq!(left, ["sid=1; Path=/", "theme=dark"]);
    }

    #[tokio::test]
    async fn password_checks_are_bounded() {
        let hash = tokio::task::spawn_blocking(|| users::hash_password("correct horse").unwrap()).await.unwrap();
        // a burst: never more than the limit at once, and all of them get an answer
        let burst: Vec<_> = (0..6).map(|_| tokio::spawn(verify("wrong horse".into(), Some(hash.clone())))).collect();
        tokio::task::yield_now().await;
        assert!(CHECKS.available_permits() <= 2);
        for b in burst {
            assert_eq!(b.await.unwrap(), Some(false));
        }
        assert_eq!(CHECKS.available_permits(), 2);
        assert_eq!(verify("correct horse".into(), Some(hash)).await, Some(true));
    }
}
