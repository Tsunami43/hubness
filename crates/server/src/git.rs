//! Git panel of a project — a port of `git.ts` and `routes/git.ts`: status, diff, branches,
//! log, stashes and operations. Every call runs the `git` CLI with prompts, optional locks
//! and editors disabled and a C locale (the output is parsed).

use std::collections::HashMap;
use std::path::Path;
use std::process::Stdio;
use std::sync::LazyLock;
use std::time::Duration;

use hubness_core::{GitBranch, GitCommit, GitFile, GitLogResponse, GitOpResult, GitRepoState, GitStash, GitStatus};
use regex::Regex;

use crate::AppState;
use crate::git_auth::{self, GitAuth};
use crate::git_providers::parse_remote;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
const LONG_TIMEOUT: Duration = Duration::from_secs(120);

pub struct Exec {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// Put before every hub git call: a sandboxed agent can write `.git/config` and hooks, and the
/// hub runs git outside the sandbox, so programs the repository names are never started. Only
/// https, http, ssh and local-path transports are used (no remote helper such as `ext::`).
/// Enough for calls that only list or read config (`ls-files`, `check-ignore`, `config`);
/// everything else goes through `guarded` below, which also handles what can't be switched off
/// with a fixed option (see `repo_guard`).
pub const SAFE_ARGS: [&str; 18] = [
    "-c",
    "core.fsmonitor=false",
    "-c",
    "core.hooksPath=/dev/null",
    "-c",
    "core.askPass=",
    "-c",
    "submodule.recurse=false",
    "-c",
    "protocol.allow=never",
    "-c",
    "protocol.https.allow=always",
    "-c",
    "protocol.http.allow=always",
    "-c",
    "protocol.ssh.allow=always",
    "-c",
    "protocol.file.allow=always",
];

/// Keys of a repository's own config (`.git/config`, a worktree's, files they include) that start
/// a program or send the connection elsewhere. The same expression as `NAMED` in git.ts.
const NAMED: &str = r"^(filter\..*\.(clean|smudge|process)|merge\..*\.driver|gpg\.(.*\.)?program|gpg\.ssh\.defaultkeycommand|http\..*|url\..*|credential\..*|remote\..*\.(proxy|proxyauthmethod|vcs|uploadpack|receivepack)|core\.gitproxy|protocol\..*)$";
static FILTER_KEY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)^filter\.(.*)\.(clean|smudge|process)$").unwrap());

/// What the repository's own config would make git do, and how the hub's git avoids it.
#[derive(Debug, Default, PartialEq)]
pub struct RepoGuard {
    /// `-c` options that switch the repository's filters off (reads show the stored content).
    pub args: Vec<String>,
    /// The key that keeps the hub from changing files and commits here (a filter, merge driver or signing program).
    pub write: Option<String>,
    /// The key that keeps the hub from fetching, pulling and pushing here (a proxy, URL rewrite, credential helper…).
    pub net: Option<String>,
    /// Nothing can run: the config can't be read, or a key can't be overridden.
    pub fatal: Option<String>,
}

/// The message of an operation the hub refuses (the same text as `blockedMessage` in git.ts).
pub fn blocked_message(key: &str) -> String {
    format!(
        "This repository's own git config sets {key}, which starts a program or sends the connection elsewhere, so hubness doesn't run this here. Remove it (git config --unset-all '{key}') or set it in your global git config instead."
    )
}

/// A `credential.*` key that starts no program of the repository's choosing: anything but a
/// helper, and a helper that is one of git's own by name (`credential.helper = store` is what
/// people set by hand). The same rule as `harmlessCredentialKey` in git.ts.
pub fn harmless_credential_key(key: &str, value: &str) -> bool {
    key.starts_with("credential.")
        && (!key.ends_with(".helper")
            || ["", "store", "cache", "osxkeychain", "manager", "manager-core", "libsecret", "wincred"].contains(&value))
}

/// Read what the repository's own config names. A value that the user's global or system config
/// also holds is the user's own (git-lfs set up both ways) and is left alone. The rest: filters
/// are switched off for this run, and operations that would need them — or that would carry a
/// login past a proxy or a rewritten URL — are refused with the key in the message.
pub async fn repo_guard(cwd: &Path) -> RepoGuard {
    let r = run(cwd, &["config", "--show-scope", "--includes", "-z", "--get-regexp", NAMED], DEFAULT_TIMEOUT, &[]).await;
    let mut guard = RepoGuard::default();
    if r.code == 1 && r.stdout.is_empty() {
        return guard;
    }
    if r.code != 0 {
        let why = r.stderr.trim();
        guard.fatal = Some(if why.is_empty() { "git config failed".to_string() } else { why.to_string() });
        return guard;
    }
    let parts: Vec<&str> = r.stdout.split('\0').collect();
    let mut own: Vec<(&str, &str)> = vec![];
    let mut outside: HashMap<&str, Vec<&str>> = HashMap::new();
    for [scope, entry] in parts.as_chunks::<2>().0 {
        let (key, value) = entry.split_once('\n').unwrap_or((entry, ""));
        if *scope == "local" || *scope == "worktree" {
            own.push((key, value));
        } else {
            outside.entry(key).or_default().push(value);
        }
    }
    let mut filters: Vec<&str> = vec![];
    for (key, value) in own {
        if outside.get(key).is_some_and(|v| v.contains(&value)) || harmless_credential_key(key, value) {
            continue;
        }
        if let Some(m) = FILTER_KEY.captures(key) {
            let name = m.get(1).map_or("", |g| g.as_str());
            // `-c name=value` ends the name at the first "=": such a driver can't be switched off
            if name.contains(['=', '\n']) {
                return RepoGuard { fatal: Some(blocked_message(key)), ..RepoGuard::default() };
            }
            let back = outside.get(key).and_then(|v| v.last()).copied().unwrap_or("");
            guard.args.extend(["-c".to_string(), format!("{key}={back}")]);
            if !filters.contains(&name) {
                filters.push(name);
            }
        }
        let slot = if ["filter.", "merge.", "gpg."].iter().any(|p| key.starts_with(p)) { &mut guard.write } else { &mut guard.net };
        if slot.is_none() {
            *slot = Some(key.to_string());
        }
    }
    // a required filter that is switched off would fail the run
    for name in filters {
        guard.args.extend(["-c".to_string(), format!("filter.{name}.required=false")]);
    }
    guard
}

/// The git subcommand of an argument list (after the leading `-c name=value` pairs): its
/// position, its name and the word after it.
fn subcommand<'a>(args: &[&'a str]) -> (usize, &'a str, &'a str) {
    let mut at = 0;
    while args.get(at) == Some(&"-c") {
        at += 2;
    }
    (at, args.get(at).copied().unwrap_or(""), args.get(at + 1).copied().unwrap_or(""))
}

#[derive(PartialEq)]
enum CallKind {
    /// None of the repository's programs: refs and config only.
    Plain,
    /// Filters, when files are compared.
    Read,
    /// The connection.
    Net,
    /// Everything else, also any call nobody classified.
    Write,
}

/// How much of the repository's config a git call meets.
fn call_kind(name: &str, sub: &str) -> CallKind {
    match (name, sub) {
        ("stash", "list") => CallKind::Plain,
        ("stash", "show") => CallKind::Read,
        ("config" | "rev-parse" | "for-each-ref" | "symbolic-ref" | "remote" | "branch" | "log", _) => CallKind::Plain,
        ("status" | "diff" | "show", _) => CallKind::Read,
        ("fetch" | "pull" | "push", _) => CallKind::Net,
        _ => CallKind::Write,
    }
}

/// No external diff program and no textconv, whatever the repository's attributes and config say.
fn without_diff_programs<'a>(args: &[&'a str]) -> Vec<&'a str> {
    let (at, name, sub) = subcommand(args);
    let stash_show = name == "stash" && sub == "show";
    if !(matches!(name, "diff" | "show" | "log") || stash_show) {
        return args.to_vec();
    }
    let after = (at + if stash_show { 2 } else { 1 }).min(args.len());
    [&args[..after], &["--no-ext-diff", "--no-textconv"], &args[after..]].concat()
}

/// Run git in `cwd` with the fixed options (`SAFE_ARGS`) only: for calls that read refs or
/// config, and for folders that are not a project's repository. Like Node's `execFile`: a
/// failure to start, a signal or a timeout is exit code 1, and a failed run without stderr
/// reports `Command failed: git …`.
pub async fn run(cwd: &Path, args: &[&str], timeout: Duration, extra_env: &[(String, String)]) -> Exec {
    let mut cmd = tokio::process::Command::new("git");
    cmd.args(SAFE_ARGS)
        .args(args)
        .current_dir(cwd)
        .env_clear()
        .envs(crate::config::child_env())
        // GIT_EDITOR=true: --continue and merges keep the prepared message instead of waiting for an editor
        .envs([("GIT_TERMINAL_PROMPT", "0"), ("GIT_OPTIONAL_LOCKS", "0"), ("GIT_EDITOR", "true"), ("LC_ALL", "C")])
        .envs(extra_env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let failed = |stderr: String| Exec { code: 1, stdout: String::new(), stderr };
    let child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return failed(format!("spawn git: {e}")),
    };
    let out = match tokio::time::timeout(timeout, child.wait_with_output()).await {
        Ok(Ok(out)) => out,
        Ok(Err(e)) => return failed(e.to_string()),
        Err(_) => return failed(format!("Command failed: git {} (timed out)", args.join(" "))),
    };
    let code = out.status.code().unwrap_or(1);
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let mut stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    if code != 0 && stderr.is_empty() {
        stderr = format!("Command failed: git {}\n", args.join(" "));
    }
    Exec { code, stdout, stderr }
}

/// Every git the hub runs in a project's repository. A call that compares or changes files, or
/// talks to a remote, first reads what the repository's own config names (`repo_guard`) and is
/// refused, or runs with it switched off.
async fn guarded(cwd: &Path, args: &[&str], timeout: Duration, extra_env: &[(String, String)]) -> Exec {
    let (_, name, sub) = subcommand(args);
    let kind = call_kind(name, sub);
    let mut off: Vec<String> = vec![];
    if kind != CallKind::Plain {
        let guard = repo_guard(cwd).await;
        let key = match kind {
            CallKind::Read | CallKind::Plain => None,
            // a pull also checks files out
            CallKind::Net => guard.net.or(if name == "pull" { guard.write } else { None }),
            CallKind::Write => guard.write,
        };
        if let Some(stderr) = guard.fatal.or(key.map(|k| blocked_message(&k))) {
            return Exec { code: 1, stdout: String::new(), stderr };
        }
        off = guard.args;
    }
    let full: Vec<&str> = off.iter().map(String::as_str).chain(without_diff_programs(args)).collect();
    run(cwd, &full, timeout, extra_env).await
}

async fn git(cwd: &Path, args: &[&str]) -> Exec {
    guarded(cwd, args, DEFAULT_TIMEOUT, &[]).await
}

fn op(r: Exec) -> GitOpResult {
    let sep = if !r.stderr.is_empty() && !r.stdout.is_empty() { "\n" } else { "" };
    GitOpResult { ok: r.code == 0, output: format!("{}{sep}{}", r.stdout, r.stderr).trim().to_string(), auth: None }
}

static REMOTE_URL_KEY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)^remote\.(.*)\.(?:url|pushurl)$").unwrap());

/// The remotes (by name) with their fetch and push URLs.
async fn remotes(cwd: &Path) -> Vec<(String, Vec<String>)> {
    let r = git(cwd, &["config", "-z", "--get-regexp", r"^remote\..*\.(url|pushurl)$"]).await;
    let mut out: Vec<(String, Vec<String>)> = vec![];
    for entry in r.stdout.split('\0') {
        let Some((key, value)) = entry.split_once('\n') else { continue };
        let (Some(m), url) = (REMOTE_URL_KEY.captures(key), value.trim()) else { continue };
        if url.is_empty() {
            continue;
        }
        match out.iter_mut().find(|(name, _)| *name == m[1]) {
            Some((_, urls)) => urls.push(url.to_string()),
            None => out.push((m[1].to_string(), vec![url.to_string()])),
        }
    }
    out
}

/// Fetch and push URLs of all remotes.
async fn remote_urls(cwd: &Path) -> Vec<String> {
    remotes(cwd).await.into_iter().flat_map(|(_, urls)| urls).collect()
}

static LOCAL_PATH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(/|\.\.?/|file://)").unwrap());
static HELPER_URL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^[a-z0-9+.-]+::").unwrap());

/// An address the hub fetches from: https / http, ssh (also `git@host:path`) or a local path —
/// not `git://`, not a remote helper (`ext::…`, `anything::…`).
pub fn fetchable(url: &str) -> bool {
    if LOCAL_PATH.is_match(url) {
        return true;
    }
    !url.to_ascii_lowercase().starts_with("git://") && !HELPER_URL.is_match(url) && parse_remote(url).is_some()
}

/// Network options: no `ext::` transport and an ssh command from outside the repository —
/// `GIT_SSH_COMMAND` (wins over config by itself), else the user's global / system
/// `core.sshCommand`, else `GIT_SSH`, else plain ssh.
async fn network_args(cwd: &Path) -> Vec<String> {
    let mut args = vec!["-c".to_string(), "protocol.ext.allow=never".to_string()];
    if std::env::var_os("GIT_SSH_COMMAND").is_some_and(|v| !v.is_empty()) {
        return args;
    }
    let mut ssh = String::new();
    for scope in ["--global", "--system"] {
        if ssh.is_empty() {
            ssh = git(cwd, &["config", scope, "--get", "core.sshCommand"]).await.stdout.trim().to_string();
        }
    }
    if ssh.is_empty() {
        ssh = std::env::var("GIT_SSH").ok().filter(|v| !v.is_empty()).map(|v| crate::proc::shq(&v)).unwrap_or_else(|| "ssh".into());
    }
    args.extend(["-c".to_string(), format!("core.sshCommand={ssh}")]);
    args
}

/// Hosts of all remotes (https and ssh), each once.
pub async fn remote_hosts(cwd: &Path) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for h in remote_urls(cwd).await.iter().filter_map(|u| parse_remote(u).map(|r| r.host)) {
        if !h.is_empty() && !out.contains(&h) {
            out.push(h);
        }
    }
    out
}

/// In the repository's config: what the hub wrote as the author (`Name <e-mail>`), so it can take it back.
const AUTHOR_MARK: &str = "hubness.author";

/// The commit author of the login the project pushes `origin` with (see `author_for`),
/// written to the repository's own config when it differs: commits from the Git panel, the
/// agent and the terminal all carry it. Only a whole author is written (a name and an e-mail),
/// and only when the folder is the repository's top level (a folder inside somebody else's
/// repository is not the project's to configure). What the hub wrote is marked
/// (`hubness.author`): when no login with an author applies any more, it is taken back —
/// unless it was changed by hand since.
pub async fn sync_author(s: &AppState, cwd: impl AsRef<Path>, project_id: Option<&str>) {
    let cwd = cwd.as_ref();
    if !cwd.join(".git").exists() {
        return;
    }
    let r = git(cwd, &["config", "--local", "-z", "--get-regexp", r"^(remote\..*\.url|user\.name|user\.email|hubness\.author)$"]).await;
    let mut now: HashMap<&str, &str> = HashMap::new();
    let mut first: Option<&str> = None;
    for entry in r.stdout.split('\0') {
        let Some((key, value)) = entry.split_once('\n') else { continue };
        now.insert(key, value);
        if key.starts_with("remote.") && first.is_none() {
            first = Some(value);
        }
    }
    let host = now.get("remote.origin.url").copied().or(first).and_then(|url| parse_remote(url.trim())).map(|r| r.host);
    let author = match host {
        Some(host) => {
            let Ok(db) = s.db() else { return };
            git_auth::author_for(&db, project_id.map(git_auth::Owner::Project), &host).ok().flatten()
        }
        None => None,
    };
    let mark = now.get(AUTHOR_MARK).copied();
    match author {
        Some((name, email)) => {
            let whole = format!("{name} <{email}>");
            for (key, value) in [("user.name", name.as_str()), ("user.email", email.as_str()), (AUTHOR_MARK, whole.as_str())] {
                if now.get(key).copied() != Some(value) {
                    // `--` before the name: a value that starts with "-" is not an option
                    git(cwd, &["config", "--local", "--", key, value]).await;
                }
            }
        }
        None => {
            let Some(mark) = mark else { return };
            let current = format!("{} <{}>", now.get("user.name").copied().unwrap_or(""), now.get("user.email").copied().unwrap_or(""));
            if current == mark {
                for key in ["user.name", "user.email"] {
                    git(cwd, &["config", "--local", "--unset-all", key]).await;
                }
            }
            git(cwd, &["config", "--local", "--unset-all", AUTHOR_MARK]).await;
        }
    }
}

/// Fetch / pull / push: with the logins the project uses for the remotes' hosts; an access refusal is recognised.
async fn network_op(s: &AppState, cwd: &Path, args: &[&str], project_id: Option<&str>) -> crate::error::ApiResult<GitOpResult> {
    let urls = remote_urls(cwd).await;
    let auth: GitAuth = {
        let db = s.db()?;
        git_auth::git_auth_for(&db, &s.config.data_dir, &urls, git_auth::Pick::Owner(project_id.map(git_auth::Owner::Project)))?
    };
    let net = network_args(cwd).await;
    let full: Vec<&str> = net.iter().chain(&auth.args).map(String::as_str).chain(args.iter().copied()).collect();
    let res = op(guarded(cwd, &full, LONG_TIMEOUT, &auth.env).await);
    if res.ok {
        return Ok(res);
    }
    let mut hosts: Vec<String> = vec![];
    for h in urls.iter().filter_map(|u| parse_remote(u).map(|r| r.host)) {
        if !h.is_empty() && !hosts.contains(&h) {
            hosts.push(h);
        }
    }
    let auth = git_auth::auth_problem(&res.output, &hosts);
    Ok(GitOpResult { auth, ..res })
}

pub async fn is_repo(cwd: &Path) -> bool {
    let r = git(cwd, &["rev-parse", "--is-inside-work-tree"]).await;
    r.code == 0 && r.stdout.trim() == "true"
}

static AHEAD_BEHIND: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\+([0-9]+) -([0-9]+)").unwrap());

pub async fn status(cwd: &Path) -> GitStatus {
    let mut st = GitStatus {
        is_repo: false,
        branch: None,
        upstream: None,
        ahead: 0,
        behind: 0,
        detached: false,
        files: vec![],
        state: None,
        stashes: 0,
    };
    let r = git(cwd, &["status", "--porcelain=v2", "--branch", "-z", "--untracked-files=all"]).await;
    if r.code != 0 {
        return st;
    }
    let (git_dir, stash) = tokio::join!(git(cwd, &["rev-parse", "--absolute-git-dir"]), git(cwd, &["stash", "list", "--format=%gd"]));
    st.is_repo = true;
    st.state = repo_state(git_dir.stdout.trim());
    st.stashes = stash.stdout.split('\n').filter(|l| !l.is_empty()).count();
    let parts: Vec<&str> = r.stdout.split('\0').collect();
    let mut i = 0;
    while i < parts.len() {
        let line = parts[i];
        // the n-th space-separated field; the last one (a path) may contain spaces
        let field = |n: usize, count: usize| line.splitn(count, ' ').nth(n).unwrap_or("").to_string();
        if let Some(h) = line.strip_prefix("# branch.head ") {
            st.detached = h == "(detached)";
            st.branch = (!st.detached).then(|| h.to_string());
        } else if let Some(u) = line.strip_prefix("# branch.upstream ") {
            st.upstream = Some(u.to_string());
        } else if line.starts_with("# branch.ab ") {
            if let Some(m) = AHEAD_BEHIND.captures(line) {
                st.ahead = m[1].parse().unwrap_or(0);
                st.behind = m[2].parse().unwrap_or(0);
            }
        } else if line.starts_with("1 ") {
            st.files.push(file(&field(1, 9), field(8, 9)));
        } else if line.starts_with("2 ") {
            let mut g = file(&field(1, 10), field(9, 10));
            i += 1;
            g.from = parts.get(i).map(|s| s.to_string());
            st.files.push(g);
        } else if line.starts_with("u ") {
            st.files.push(GitFile { conflicted: true, ..file(&field(1, 11), field(10, 11)) });
        } else if let Some(p) = line.strip_prefix("? ") {
            st.files.push(GitFile {
                path: p.to_string(),
                index: " ".into(),
                worktree: "?".into(),
                untracked: true,
                conflicted: false,
                from: None,
            });
        }
        i += 1;
    }
    st
}

/// Half-done operation, from the marker files git leaves in .git.
fn repo_state(git_dir: &str) -> Option<GitRepoState> {
    if git_dir.is_empty() {
        return None;
    }
    let has = |f: &str| Path::new(git_dir).join(f).exists();
    if has("rebase-merge") || has("rebase-apply") {
        Some(GitRepoState::Rebase)
    } else if has("MERGE_HEAD") {
        Some(GitRepoState::Merge)
    } else if has("CHERRY_PICK_HEAD") {
        Some(GitRepoState::CherryPick)
    } else if has("REVERT_HEAD") {
        Some(GitRepoState::Revert)
    } else {
        None
    }
}

fn file(xy: &str, path: String) -> GitFile {
    let norm = |c: Option<char>| match c {
        Some('.') | None => " ".to_string(),
        Some(c) => c.to_string(),
    };
    let mut chars = xy.chars();
    GitFile { path, index: norm(chars.next()), worktree: norm(chars.next()), untracked: false, conflicted: false, from: None }
}

/// Unified diff of a single file or of all changes.
pub async fn diff(cwd: &Path, path: Option<&str>, staged: bool, untracked: bool) -> String {
    if let (Some(path), true) = (path, untracked) {
        // exit code 1 means "there are differences"
        return git(cwd, &["diff", "--no-index", "--no-color", "--", "/dev/null", path]).await.stdout;
    }
    let mut args = vec!["diff", "--no-color", "--no-ext-diff"];
    if staged {
        args.push("--cached");
    }
    if let Some(p) = path {
        args.extend(["--", p]);
    }
    git(cwd, &args).await.stdout
}

pub async fn branches(cwd: &Path) -> Vec<GitBranch> {
    let r = git(
        cwd,
        &[
            "for-each-ref",
            "--sort=-committerdate",
            "--format=%(refname)%00%(refname:short)%00%(HEAD)%00%(upstream:short)%00%(committerdate:relative)",
            "refs/heads",
            "refs/remotes",
        ],
    )
    .await;
    if r.code != 0 {
        return vec![];
    }
    r.stdout
        .split('\n')
        .filter(|l| !l.is_empty())
        .map(|l| l.split('\0').collect::<Vec<_>>())
        .filter(|f| !f[0].ends_with("/HEAD"))
        .map(|f| {
            let at = |i: usize| f.get(i).copied().unwrap_or("");
            GitBranch {
                name: at(1).to_string(),
                current: at(2) == "*",
                remote: at(0).starts_with("refs/remotes/"),
                upstream: Some(at(3).to_string()).filter(|u| !u.is_empty()),
                last_commit: at(4).to_string(),
            }
        })
        .collect()
}

/// JavaScript's `String(n)` for the numbers `log` can get (integers, or a stray fraction).
fn js_num(n: f64) -> String {
    if n.fract() == 0.0 && n.abs() < 1e21 { format!("{}", n as i64) } else { format!("{n}") }
}

/// `limit` is what `Math.min(2000, Number(query) || 150)` gives.
pub async fn log(cwd: &Path, limit: f64, all: bool) -> GitLogResponse {
    const S: &str = "\x1f";
    let format = format!("--format=%H{S}%h{S}%P{S}%s{S}%an{S}%ad{S}%D");
    let n = js_num(limit + 1.0);
    let mut args = vec!["log"];
    if all {
        args.push("--all");
    }
    args.extend(["--topo-order", "--date=relative", &format, "-n", &n]);
    let r = git(cwd, &args).await;
    if r.code != 0 {
        return GitLogResponse { commits: vec![], more: false };
    }
    let mut commits: Vec<GitCommit> = r
        .stdout
        .split('\n')
        .filter(|l| !l.is_empty())
        .map(|line| {
            let f: Vec<&str> = line.split(S).collect();
            let at = |i: usize| f.get(i).copied().unwrap_or("").to_string();
            let refs = at(6);
            GitCommit {
                hash: at(0),
                short: at(1),
                parents: at(2).split(' ').filter(|p| !p.is_empty()).map(String::from).collect(),
                subject: at(3),
                author: at(4),
                date: at(5),
                refs: if refs.is_empty() { vec![] } else { refs.split(", ").map(String::from).collect() },
            }
        })
        .collect();
    let len = commits.len();
    let more = len as f64 > limit;
    // Array.prototype.slice(0, limit)
    let end = limit.trunc();
    let end = if end < 0.0 { (len as f64 + end).max(0.0) as usize } else { (end as usize).min(len) };
    commits.truncate(end);
    GitLogResponse { commits, more }
}

/// Patch of one commit (first parent for merges) or one stash entry.
pub async fn show(cwd: &Path, rev: &str) -> String {
    if !valid_rev(rev) {
        return String::new();
    }
    let r = if rev.starts_with("stash@") {
        git(cwd, &["stash", "show", "-p", "--include-untracked", "--no-color", rev]).await
    } else {
        git(cwd, &["show", "--format=", "--no-color", "--diff-merges=first-parent", rev]).await
    };
    r.stdout
}

static STASH_PREFIX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^On [^:]+: ").unwrap());

pub async fn stashes(cwd: &Path) -> Vec<GitStash> {
    const S: &str = "\x1f";
    let r = git(cwd, &["stash", "list", &format!("--format=%gd{S}%gs{S}%cr")]).await;
    if r.code != 0 {
        return vec![];
    }
    r.stdout
        .split('\n')
        .filter(|l| !l.is_empty())
        .map(|l| {
            let f: Vec<&str> = l.split(S).collect();
            let at = |i: usize| f.get(i).copied().unwrap_or("");
            GitStash { reference: at(0).to_string(), message: STASH_PREFIX.replace(at(1), "").into_owned(), date: at(2).to_string() }
        })
        .collect()
}

/// Branch / commit / stash names from the UI: no options, no shell-ish characters.
pub fn valid_rev(rev: &str) -> bool {
    let ok_char = |c: char| c.is_ascii_alphanumeric() || "_./@{}^~-".contains(c);
    (1..=200).contains(&rev.len()) && rev.chars().all(ok_char) && !rev.starts_with('-') && !rev.contains("..")
}

fn bad(what: &str) -> GitOpResult {
    GitOpResult::fail(format!("Invalid {what}"))
}

static REMOTE_BRANCH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^([^/]+)/(.+)$").unwrap());
static STASH_REF: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^stash@\{[0-9]+\}$").unwrap());

/// The operations of `POST /projects/:id/git/:op` (`ops` in git.ts).
pub mod ops {
    use super::*;
    use crate::error::ApiResult;

    /// Every remote with an address the hub fetches from (see `fetchable`); the others are left out.
    pub async fn fetch(s: &AppState, cwd: &Path, project_id: Option<&str>) -> ApiResult<GitOpResult> {
        let names: Vec<String> = remotes(cwd)
            .await
            .into_iter()
            .filter(|(name, urls)| !name.starts_with('-') && urls.iter().all(|u| fetchable(u)))
            .map(|(name, _)| name)
            .collect();
        if names.is_empty() {
            return Ok(GitOpResult { ok: true, output: String::new(), auth: None });
        }
        let args: Vec<&str> = ["fetch", "--prune", "--multiple"].into_iter().chain(names.iter().map(String::as_str)).collect();
        network_op(s, cwd, &args, project_id).await
    }

    pub async fn pull(s: &AppState, cwd: &Path, project_id: Option<&str>) -> ApiResult<GitOpResult> {
        network_op(s, cwd, &["pull", "--ff-only"], project_id).await
    }

    pub async fn push(s: &AppState, cwd: &Path, project_id: Option<&str>) -> ApiResult<GitOpResult> {
        let st = status(cwd).await;
        let Some(branch) = st.branch else { return Ok(GitOpResult::fail("Detached HEAD — nothing to push")) };
        if st.upstream.is_some() {
            return network_op(s, cwd, &["push"], project_id).await;
        }
        network_op(s, cwd, &["push", "-u", "origin", &branch], project_id).await
    }

    pub async fn commit(s: &AppState, cwd: &Path, message: &str, all: bool, project_id: Option<&str>) -> GitOpResult {
        if crate::git_providers::js_trim(message).is_empty() {
            return GitOpResult::fail("Empty commit message");
        }
        sync_author(s, cwd, project_id).await;
        if all {
            let a = git(cwd, &["add", "-A"]).await;
            if a.code != 0 {
                return op(a);
            }
        }
        op(git(cwd, &["commit", "-m", message]).await)
    }

    fn with_paths<'a>(head: &[&'a str], paths: &'a [String]) -> Vec<&'a str> {
        head.iter().copied().chain(paths.iter().map(String::as_str)).collect()
    }

    pub async fn stage(cwd: &Path, paths: &[String]) -> GitOpResult {
        op(git(cwd, &with_paths(&["add", "--"], paths)).await)
    }

    pub async fn unstage(cwd: &Path, paths: &[String]) -> GitOpResult {
        let r = git(cwd, &with_paths(&["restore", "--staged", "--"], paths)).await;
        if r.code == 0 {
            return op(r);
        }
        // repository without commits — no HEAD yet
        op(git(cwd, &with_paths(&["rm", "--cached", "-r", "--quiet", "--"], paths)).await)
    }

    pub async fn checkout(cwd: &Path, branch: &str, create: bool) -> GitOpResult {
        if !valid_rev(branch) {
            return bad("branch");
        }
        if create {
            return op(git(cwd, &["switch", "-c", branch]).await);
        }
        if let Some(m) = REMOTE_BRANCH.captures(branch) {
            let local = git(cwd, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{}", &m[2])]).await;
            let is_remote = git(cwd, &["rev-parse", "--verify", "--quiet", &format!("refs/remotes/{branch}")]).await;
            if local.code != 0 && is_remote.code == 0 {
                return op(git(cwd, &["switch", "--track", branch]).await);
            }
        }
        op(git(cwd, &["switch", branch]).await)
    }

    pub async fn branch_at(cwd: &Path, name: &str, rev: &str) -> GitOpResult {
        if !valid_rev(name) || !valid_rev(rev) {
            return bad("branch or commit");
        }
        op(git(cwd, &["switch", "-c", name, rev]).await)
    }

    pub async fn delete_branch(cwd: &Path, branch: &str, force: bool) -> GitOpResult {
        if !valid_rev(branch) {
            return bad("branch");
        }
        op(git(cwd, &["branch", if force { "-D" } else { "-d" }, branch]).await)
    }

    pub async fn merge(cwd: &Path, branch: &str, no_ff: bool) -> GitOpResult {
        if !valid_rev(branch) {
            return bad("branch");
        }
        let mut args = vec!["merge", "--no-edit"];
        if no_ff {
            args.push("--no-ff");
        }
        args.push(branch);
        op(guarded(cwd, &args, LONG_TIMEOUT, &[]).await)
    }

    pub async fn rebase(cwd: &Path, onto: &str) -> GitOpResult {
        if !valid_rev(onto) {
            return bad("branch");
        }
        op(guarded(cwd, &["rebase", onto], LONG_TIMEOUT, &[]).await)
    }

    pub async fn reset(cwd: &Path, rev: &str, mode: &str) -> GitOpResult {
        if !valid_rev(rev) {
            return bad("commit");
        }
        if !["soft", "mixed", "hard"].contains(&mode) {
            return bad("mode");
        }
        op(git(cwd, &["reset", &format!("--{mode}"), rev]).await)
    }

    pub async fn cherry_pick(cwd: &Path, rev: &str) -> GitOpResult {
        if !valid_rev(rev) {
            return bad("commit");
        }
        op(git(cwd, &["cherry-pick", rev]).await)
    }

    pub async fn revert(cwd: &Path, rev: &str) -> GitOpResult {
        if !valid_rev(rev) {
            return bad("commit");
        }
        op(git(cwd, &["revert", "--no-edit", rev]).await)
    }

    /// Continue or abort whatever operation is half-done.
    pub async fn proceed(cwd: &Path, action: &str) -> GitOpResult {
        let st = status(cwd).await;
        let Some(state) = st.state else { return GitOpResult::fail("Nothing in progress") };
        if action == "continue" && st.files.iter().any(|f| f.conflicted) {
            return GitOpResult::fail("Resolve and stage all conflicted files first");
        }
        op(guarded(cwd, &[state.command(), &format!("--{action}")], LONG_TIMEOUT, &[]).await)
    }

    /// Throw away local changes of files: tracked ones back to HEAD, untracked ones deleted.
    pub async fn discard(cwd: &Path, paths: &[String]) -> GitOpResult {
        let st = status(cwd).await;
        let untracked: Vec<String> = st.files.iter().filter(|f| f.untracked && paths.contains(&f.path)).map(|f| f.path.clone()).collect();
        let tracked: Vec<String> = paths.iter().filter(|p| !untracked.contains(p)).cloned().collect();
        if !tracked.is_empty() {
            let r = git(cwd, &with_paths(&["restore", "--source=HEAD", "--staged", "--worktree", "--"], &tracked)).await;
            if r.code != 0 {
                return op(r);
            }
        }
        if !untracked.is_empty() {
            return op(git(cwd, &with_paths(&["clean", "-f", "-q", "--"], &untracked)).await);
        }
        GitOpResult { ok: true, output: String::new(), auth: None }
    }

    pub async fn stash_push(cwd: &Path, message: &str, untracked: bool) -> GitOpResult {
        let message = crate::git_providers::js_trim(message);
        let mut args = vec!["stash", "push"];
        if untracked {
            args.push("--include-untracked");
        }
        if !message.is_empty() {
            args.extend(["-m", message]);
        }
        op(git(cwd, &args).await)
    }

    pub async fn stash(cwd: &Path, action: &str, reference: &str) -> GitOpResult {
        if !STASH_REF.is_match(reference) {
            return bad("stash");
        }
        op(git(cwd, &["stash", action, reference]).await)
    }
}

/// Repository info: remote origin, current branch, default branch (origin/HEAD, else main/master).
pub struct RepoBasics {
    pub is_repo: bool,
    pub remote_url: Option<String>,
    pub branch: Option<String>,
    pub default_branch: Option<String>,
}

pub async fn repo_basics(cwd: &Path) -> RepoBasics {
    if !is_repo(cwd).await {
        return RepoBasics { is_repo: false, remote_url: None, branch: None, default_branch: None };
    }
    let (remote, branch, head) = tokio::join!(
        git(cwd, &["remote", "get-url", "origin"]),
        git(cwd, &["symbolic-ref", "--quiet", "--short", "HEAD"]),
        git(cwd, &["symbolic-ref", "--quiet", "--short", "refs/remotes/origin/HEAD"]),
    );
    let trimmed = |r: &Exec| Some(r.stdout.trim().to_string()).filter(|s| r.code == 0 && !s.is_empty());
    let mut default_branch = trimmed(&head).map(|h| h.strip_prefix("origin/").map(String::from).unwrap_or(h)).filter(|h| !h.is_empty());
    if default_branch.is_none() {
        for b in ["main", "master"] {
            if git(cwd, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{b}")]).await.code == 0 {
                default_branch = Some(b.to_string());
                break;
            }
        }
    }
    RepoBasics { is_repo: true, remote_url: trimmed(&remote), branch: trimmed(&branch), default_branch }
}

// ---------- routes ----------

use axum::body::Bytes;
use axum::extract::{Path as UrlPath, Query, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{Map, Value, json};

use crate::error::{ApiResult, HttpError};

pub fn routes() -> Router<AppState> {
    Router::new().route("/projects/{id}/git/{op}", get(read_route).post(op_route))
}

/// Project repository folder (a project = exactly one repository).
fn root_path(s: &AppState, id: &str) -> ApiResult<std::path::PathBuf> {
    Ok(s.with(|db, _| crate::catalog::project_or_404(db, id))?.0.path.into())
}

/// `Number(v)` of JavaScript for a query value (`undefined` → NaN).
fn js_number_of(v: Option<&str>) -> f64 {
    let Some(v) = v else { return f64::NAN };
    let t = crate::git_providers::js_trim(v);
    if t.is_empty() {
        return 0.0;
    }
    match t {
        "Infinity" | "+Infinity" => f64::INFINITY,
        "-Infinity" => f64::NEG_INFINITY,
        _ if t.chars().all(|c| c.is_ascii_digit() || "+-.eE".contains(c)) => t.parse().unwrap_or(f64::NAN),
        _ => f64::NAN,
    }
}

/// GET routes of the git panel (one path pattern shares `POST /git/:op`).
async fn read_route(
    State(s): State<AppState>,
    UrlPath((id, what)): UrlPath<(String, String)>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult<Response> {
    let qs = |k: &str| q.get(k).map(String::as_str);
    if !["status", "diff", "branches", "log", "show", "stashes"].contains(&what.as_str()) {
        return Err(HttpError::not_found("Not found"));
    }
    let cwd = root_path(&s, &id)?;
    Ok(match what.as_str() {
        "status" => Json(status(&cwd).await).into_response(),
        "diff" => {
            let path = qs("path").filter(|p| !p.is_empty());
            let untracked = qs("untracked") == Some("1");
            // `git diff --no-index` reads any path, not only the repository's
            if let (Some(p), true) = (path, untracked) {
                crate::files::safe_join(&cwd, p)?;
            }
            Json(json!({ "diff": diff(&cwd, path, qs("staged") == Some("1"), untracked).await })).into_response()
        }
        "branches" => Json(branches(&cwd).await).into_response(),
        "log" => {
            let n = js_number_of(Some(qs("limit").unwrap_or("150")));
            let limit = if n.is_nan() || n == 0.0 { 150.0 } else { n.min(2000.0) };
            Json(log(&cwd, limit, qs("all") != Some("0")).await).into_response()
        }
        "show" => Json(json!({ "diff": show(&cwd, qs("rev").unwrap_or("")).await })).into_response(),
        _ => Json(stashes(&cwd).await).into_response(),
    })
}

/// One body for every operation: each op reads the fields it needs (no body = defaults).
#[derive(Default)]
struct GitOp {
    message: Option<String>,
    all: Option<bool>,
    paths: Option<Vec<String>>,
    branch: Option<String>,
    create: Option<bool>,
    rev: Option<String>,
    mode: Option<String>,
    force: Option<bool>,
    no_ff: Option<bool>,
    untracked: Option<bool>,
    action: Option<String>,
}

fn js_type(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn expected(field: &str, want: &str, got: &Value) -> HttpError {
    HttpError::bad_request(format!("{field}: Invalid input: expected {want}, received {}", js_type(got)))
}

/// Check the body like the zod schema of routes/git.ts (field order = the first issue reported).
fn parse_op_body(raw: Value) -> ApiResult<GitOp> {
    let Value::Object(obj) = raw else {
        return Err(HttpError::bad_request(format!("Invalid input: expected object, received {}", js_type(&raw))));
    };
    let get = |k: &str| obj.get(k);
    let string = |k: &str, max: Option<usize>| -> ApiResult<Option<String>> {
        match get(k) {
            None => Ok(None),
            Some(Value::String(s)) => match max {
                Some(m) if s.encode_utf16().count() > m => {
                    Err(HttpError::bad_request(format!("{k}: Too big: expected string to have <={m} characters")))
                }
                _ => Ok(Some(s.clone())),
            },
            Some(v) => Err(expected(k, "string", v)),
        }
    };
    let boolean = |k: &str| -> ApiResult<Option<bool>> {
        match get(k) {
            None => Ok(None),
            Some(Value::Bool(b)) => Ok(Some(*b)),
            Some(v) => Err(expected(k, "boolean", v)),
        }
    };
    let message = string("message", Some(100_000))?;
    let all = boolean("all")?;
    let paths = match get("paths") {
        None => None,
        Some(Value::Array(a)) => {
            let mut out = vec![];
            for (i, v) in a.iter().enumerate() {
                match v {
                    Value::String(s) => out.push(s.clone()),
                    v => return Err(expected(&format!("paths.{i}"), "string", v)),
                }
            }
            Some(out)
        }
        Some(v) => return Err(expected("paths", "array", v)),
    };
    let branch = string("branch", Some(500))?;
    let create = boolean("create")?;
    let rev = string("rev", Some(500))?;
    let mode = match get("mode") {
        None => None,
        Some(Value::String(m)) if ["soft", "mixed", "hard"].contains(&m.as_str()) => Some(m.clone()),
        Some(_) => return Err(HttpError::bad_request(r#"mode: Invalid option: expected one of "soft"|"mixed"|"hard""#)),
    };
    let force = boolean("force")?;
    let no_ff = boolean("noFf")?;
    let untracked = boolean("untracked")?;
    let action = string("action", None)?;
    Ok(GitOp { message, all, paths, branch, create, rev, mode, force, no_ff, untracked, action })
}

/// Lenient body: no body / not JSON / broken JSON counts as `{}`.
fn lenient_body(headers: &HeaderMap, body: &Bytes) -> Value {
    let is_json = headers.get(axum::http::header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).is_some_and(|v| v.contains("json"));
    if !is_json {
        return Value::Object(Map::new());
    }
    serde_json::from_slice(body).unwrap_or_else(|_| Value::Object(Map::new()))
}

/// A required list of paths: a 400 naming the field, like the TS `need(Paths, …)`.
fn need_paths(paths: Option<Vec<String>>) -> ApiResult<Vec<String>> {
    match paths {
        None => Err(HttpError::bad_request("paths: Invalid input: expected array, received undefined")),
        Some(p) if p.is_empty() => Err(HttpError::bad_request("paths: paths are required")),
        Some(p) => Ok(p),
    }
}

async fn op_route(
    State(s): State<AppState>,
    UrlPath((id, name)): UrlPath<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<Json<GitOpResult>> {
    let cwd = root_path(&s, &id)?;
    let b = parse_op_body(lenient_body(&headers, &body))?;
    let text = |v: &Option<String>| v.clone().unwrap_or_default();
    let res = match name.as_str() {
        "fetch" => ops::fetch(&s, &cwd, Some(&id)).await?,
        "pull" => ops::pull(&s, &cwd, Some(&id)).await?,
        "push" => ops::push(&s, &cwd, Some(&id)).await?,
        "commit" => ops::commit(&s, &cwd, &text(&b.message), b.all.unwrap_or(true), Some(&id)).await,
        "stage" => ops::stage(&cwd, &need_paths(b.paths)?).await,
        "unstage" => ops::unstage(&cwd, &need_paths(b.paths)?).await,
        "checkout" => {
            let branch = crate::git_providers::js_trim(b.branch.as_deref().unwrap_or("")).to_string();
            if branch.is_empty() {
                return Err(HttpError::bad_request("branch: Branch is required"));
            }
            ops::checkout(&cwd, &branch, b.create.unwrap_or(false)).await
        }
        "branch-at" => {
            let name = crate::git_providers::js_trim(b.branch.as_deref().unwrap_or("")).to_string();
            ops::branch_at(&cwd, &name, &text(&b.rev)).await
        }
        "delete-branch" => ops::delete_branch(&cwd, &text(&b.branch), b.force.unwrap_or(false)).await,
        "merge" => ops::merge(&cwd, &text(&b.branch), b.no_ff.unwrap_or(false)).await,
        "rebase" => ops::rebase(&cwd, &text(&b.branch)).await,
        "reset" => ops::reset(&cwd, &text(&b.rev), b.mode.as_deref().unwrap_or("mixed")).await,
        "cherry-pick" => ops::cherry_pick(&cwd, &text(&b.rev)).await,
        "revert" => ops::revert(&cwd, &text(&b.rev)).await,
        "continue" | "abort" => ops::proceed(&cwd, &name).await,
        "discard" => ops::discard(&cwd, &need_paths(b.paths)?).await,
        "stash-push" => ops::stash_push(&cwd, &text(&b.message), b.untracked.unwrap_or(true)).await,
        "stash" => {
            let action = match b.action.as_deref() {
                Some(a @ ("apply" | "pop" | "drop")) => a,
                _ => return Err(HttpError::bad_request("action: action: apply | pop | drop")),
            };
            ops::stash(&cwd, action, &text(&b.rev)).await
        }
        _ => return Err(HttpError::not_found("Unknown git operation")),
    };
    Ok(Json(res))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_revs() {
        for ok in ["main", "feature/x", "HEAD~2", "stash@{0}", "v1.2^"] {
            assert!(valid_rev(ok), "{ok}");
        }
        for bad in ["", "-x", "a..b", "a b", "x;rm", &"a".repeat(201)] {
            assert!(!valid_rev(bad), "{bad}");
        }
    }

    #[test]
    fn op_body_like_the_zod_schema() {
        assert!(parse_op_body(json!({})).is_ok());
        assert_eq!(parse_op_body(json!({ "all": "yes" })).err().unwrap().message, "all: Invalid input: expected boolean, received string");
        assert_eq!(
            parse_op_body(json!({ "paths": [1] })).err().unwrap().message,
            "paths.0: Invalid input: expected string, received number"
        );
        assert!(parse_op_body(json!({ "mode": "x" })).is_err());
        assert!(parse_op_body(json!([])).is_err());
        let b = parse_op_body(json!({ "message": "m", "noFf": true, "extra": 1 })).unwrap();
        assert_eq!((b.message.as_deref(), b.no_ff), (Some("m"), Some(true)));
    }

    #[test]
    fn query_numbers_like_javascript() {
        assert_eq!(js_number_of(Some("10")), 10.0);
        assert_eq!(js_number_of(Some("")), 0.0);
        assert!(js_number_of(Some("abc")).is_nan());
        assert_eq!(js_num(151.0), "151");
    }
    #[test]
    fn calls_are_classified_and_diffs_run_no_program() {
        let kind = |args: &[&str]| {
            let (_, name, sub) = subcommand(args);
            call_kind(name, sub)
        };
        assert!(kind(&["config", "--get", "x"]) == CallKind::Plain && kind(&["stash", "list"]) == CallKind::Plain);
        assert!(kind(&["status"]) == CallKind::Read && kind(&["stash", "show", "-p"]) == CallKind::Read);
        assert!(kind(&["-c", "a=b", "-c", "c=d", "fetch", "--prune"]) == CallKind::Net);
        assert!(kind(&["add", "-A"]) == CallKind::Write && kind(&["stash", "pop"]) == CallKind::Write);
        assert!(kind(&["some-new-command"]) == CallKind::Write, "nobody classified it: the strict kind");
        assert_eq!(without_diff_programs(&["diff", "--cached"]), ["diff", "--no-ext-diff", "--no-textconv", "--cached"]);
        assert_eq!(without_diff_programs(&["-c", "a=b", "show", "HEAD"]), ["-c", "a=b", "show", "--no-ext-diff", "--no-textconv", "HEAD"]);
        assert_eq!(without_diff_programs(&["stash", "show", "-p"]), ["stash", "show", "--no-ext-diff", "--no-textconv", "-p"]);
        assert_eq!(without_diff_programs(&["commit", "-m", "x"]), ["commit", "-m", "x"]);
    }

    #[test]
    fn only_addresses_the_hub_fetches_from() {
        for ok in [
            "https://github.com/a/b.git",
            "http://127.0.0.1:3000/a/b.git",
            "git@github.com:a/b.git",
            "ssh://git@host:2222/a/b.git",
            "/srv/git/b.git",
            "../b.git",
            "file:///srv/git/b.git",
        ] {
            assert!(fetchable(ok), "{ok}");
        }
        for bad in ["git://host/a/b.git", "ext::sh -c \"x\"", "foo::https://host/a/b"] {
            assert!(!fetchable(bad), "{bad}");
        }
    }

    fn sh(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git").arg("-C").arg(dir).args(args).output().unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn repo(dir: &Path) {
        std::fs::create_dir_all(dir).unwrap();
        sh(dir, &["init", "-q", "-b", "main"]);
        sh(dir, &["config", "user.email", "t@example.com"]);
        sh(dir, &["config", "user.name", "T"]);
        std::fs::write(dir.join(".gitattributes"), "* filter=hubtest diff=hubtest merge=hubtest\n").unwrap();
        std::fs::write(dir.join("a.txt"), "one\n").unwrap();
        sh(dir, &["add", "-A"]);
        sh(dir, &["commit", "-qm", "first"]);
    }

    #[tokio::test]
    async fn what_the_repository_config_names_is_switched_off_or_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("repo");
        repo(&dir);
        let marker = tmp.path().join("marker");
        let program = |tag: &str| format!("sh -c 'echo {tag} >> {}; cat' --", marker.display());
        assert_eq!(repo_guard(&dir).await, RepoGuard::default(), "a plain repository: nothing to guard");

        for k in ["clean", "smudge", "process"] {
            sh(&dir, &["config", &format!("filter.hubtest.{k}"), &program("filter")]);
        }
        sh(&dir, &["config", "filter.hubtest.required", "true"]);
        sh(&dir, &["config", "diff.hubtest.textconv", &format!("sh -c 'echo textconv >> {}; cat \"$1\"' --", marker.display())]);
        sh(&dir, &["config", "diff.hubtest.command", &program("diff-command")]);
        let guard = repo_guard(&dir).await;
        assert_eq!(
            guard.args,
            ["filter.hubtest.clean=", "filter.hubtest.smudge=", "filter.hubtest.process=", "filter.hubtest.required=false"]
                .iter()
                .flat_map(|c| ["-c".to_string(), c.to_string()])
                .collect::<Vec<_>>()
        );
        assert_eq!((guard.write.as_deref(), guard.net.as_deref(), guard.fatal.as_deref()), (Some("filter.hubtest.clean"), None, None));

        // reads run without the programs (the size changed: git compares the content)
        std::fs::write(dir.join("a.txt"), "one and two\n").unwrap();
        assert_eq!(status(&dir).await.files.len(), 1);
        assert!(diff(&dir, None, false, false).await.contains("+one and two"));
        assert!(show(&dir, "HEAD").await.contains("filter=hubtest"));
        // … and what would need the filter is refused, naming the key
        let refused = blocked_message("filter.hubtest.clean");
        assert_eq!(ops::stage(&dir, &["a.txt".to_string()]).await.output, refused);
        assert_eq!(ops::stash_push(&dir, "", true).await.output, refused);
        assert_eq!(ops::checkout(&dir, "other", true).await.output, refused);
        for k in ["clean", "smudge", "process", "required"] {
            sh(&dir, &["config", "--unset", &format!("filter.hubtest.{k}")]);
        }

        // a merge driver, and a signing program from an included file
        sh(&dir, &["config", "merge.hubtest.driver", &program("merge")]);
        assert_eq!(ops::merge(&dir, "main", false).await.output, blocked_message("merge.hubtest.driver"));
        sh(&dir, &["config", "--unset", "merge.hubtest.driver"]);
        let included = tmp.path().join("included");
        std::fs::write(&included, format!("[gpg]\n\tprogram = {}\n", marker.display())).unwrap();
        sh(&dir, &["config", "include.path", &included.display().to_string()]);
        assert_eq!(repo_guard(&dir).await.write.as_deref(), Some("gpg.program"));
        sh(&dir, &["config", "--unset", "include.path"]);

        // the network
        for (key, value, shown) in [
            ("remote.origin.uploadpack", "x", "remote.origin.uploadpack"),
            ("http.proxy", "http://127.0.0.1:9", "http.proxy"),
            ("http.https://example.com/.sslVerify", "false", "http.https://example.com/.sslverify"),
            ("url.https://elsewhere.example/.insteadOf", "https://example.com/", "url.https://elsewhere.example/.insteadof"),
            ("credential.helper", "x", "credential.helper"),
            ("core.gitProxy", "x", "core.gitproxy"),
            ("protocol.ext.allow", "always", "protocol.ext.allow"),
        ] {
            sh(&dir, &["config", key, value]);
            let guard = repo_guard(&dir).await;
            assert_eq!((guard.net.as_deref(), guard.write.as_deref()), (Some(shown), None), "{key}");
            assert_eq!(guarded(&dir, &["-c", "a=b", "fetch", "--prune"], DEFAULT_TIMEOUT, &[]).await.stderr, blocked_message(shown));
            assert_eq!(guarded(&dir, &["push"], DEFAULT_TIMEOUT, &[]).await.stderr, blocked_message(shown));
            sh(&dir, &["config", "--unset", key]);
        }
        // a helper of git's own, set by hand, and other credential settings start nothing of the repository's
        for (key, value) in
            [("credential.helper", "store"), ("credential.https://example.com.helper", "cache"), ("credential.useHttpPath", "true")]
        {
            sh(&dir, &["config", key, value]);
            assert_eq!(repo_guard(&dir).await.net, None, "{key}");
            sh(&dir, &["config", "--unset", key]);
        }
        assert!(!marker.exists(), "no program of the repository ran");
    }

    #[tokio::test]
    async fn the_author_is_whole_marked_taken_back_and_only_in_the_projects_own_repository() {
        let tmp = tempfile::tempdir().unwrap();
        let config = crate::Config::new(0, "127.0.0.1".into(), &tmp.path().join("data"), &tmp.path().join("hub"), &tmp.path().join("web"));
        let state = AppState::open(config).unwrap();
        let dir = tmp.path().join("repo");
        repo(&dir);
        sh(&dir, &["config", "--unset", "user.name"]);
        sh(&dir, &["config", "--unset", "user.email"]);
        sh(&dir, &["remote", "add", "origin", "https://github.com/acme/author.git"]);
        let login = |name: &str, email: &str| hubness_core::GitLoginInput {
            host: Some("github.com".into()),
            username: Some("me".into()),
            kind: Some(hubness_core::GitLoginKind::Token),
            secret: Some("ghp".into()),
            author_name: Some(name.into()),
            author_email: Some(email.into()),
            ..Default::default()
        };
        let data = state.config.data_dir.clone();
        let id = git_auth::create(&state.db().unwrap(), &data, &login("Me", "")).unwrap().id;
        state
            .db()
            .unwrap()
            .execute(
                "INSERT INTO projects (id, name, path, created_at, updated_at) VALUES ('p', 'author', ?, 't', 't')",
                [dir.to_string_lossy()],
            )
            .unwrap();
        let author = |name: &str, email: &str| {
            let b = hubness_core::GitLoginInput { author_name: Some(name.into()), author_email: Some(email.into()), ..Default::default() };
            git_auth::update(&state.db().unwrap(), &data, &id, &b).unwrap();
        };
        let now = || ["user.name", "user.email", "hubness.author"].map(|k| sh(&dir, &["config", "--local", "--get", k]));

        // a login the project did not pick writes no author
        author("Me", "me@home.example");
        sync_author(&state, &dir, Some("p")).await;
        assert_eq!(now(), ["", "", ""], "a login nobody picked is not used");
        git_auth::bind_login(&state.db().unwrap(), "p", &id).unwrap();
        author("Me", "");
        sync_author(&state, &dir, Some("p")).await;
        assert_eq!(now(), ["", "", ""], "half an author is not written");
        author("--global", "me@home.example");
        sync_author(&state, &dir, Some("p")).await;
        assert_eq!(now(), ["--global", "me@home.example", "--global <me@home.example>"], "a name that starts with a dash is a value");
        author("Me", "me@home.example");
        sync_author(&state, &dir, Some("p")).await;
        assert_eq!(now(), ["Me", "me@home.example", "Me <me@home.example>"]);

        // a folder inside the repository is not a repository of its own
        let inner = dir.join("packages/inner");
        std::fs::create_dir_all(&inner).unwrap();
        author("Other", "other@example.com");
        sync_author(&state, &inner, Some("p")).await;
        assert_eq!(now()[0], "Me", "the outer repository is left alone");
        author("Me", "me@home.example");

        // no login with an author any more: what the hub wrote is taken back
        author("", "");
        sync_author(&state, &dir, Some("p")).await;
        assert_eq!(now(), ["", "", ""]);
        // … but not what was changed by hand since
        author("Me", "me@home.example");
        sync_author(&state, &dir, Some("p")).await;
        sh(&dir, &["config", "user.email", "by-hand@example.com"]);
        git_auth::delete(&state.db().unwrap(), &id).unwrap();
        sync_author(&state, &dir, Some("p")).await;
        assert_eq!(now(), ["Me", "by-hand@example.com", ""]);
    }
}
