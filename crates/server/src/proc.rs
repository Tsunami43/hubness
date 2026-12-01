//! One-shot child processes ("run and capture"), PATH lookup and shell quoting — the one place
//! for them (`proc.ts` in the TS server). Children always get `config::child_env()` (no hub
//! settings or secrets) plus the extra variables; stdin is closed unless input is given (some
//! CLIs otherwise wait for input and print nothing). Arguments go straight to the program (no
//! shell). Interactive and streaming processes (pty jobs, agents, ripgrep) spawn on their own.

use std::ffi::{OsStr, OsString};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Default timeout of a command.
pub const TIMEOUT: Duration = Duration::from_secs(20);
/// How long to wait for the pipes after the process ended: a grandchild may keep one open.
const PIPE_GRACE: Duration = Duration::from_secs(2);

/// Which streams to collect; the other one goes to /dev/null.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Capture {
    #[default]
    Both,
    Out,
    Err,
}

/// What a run gave.
#[derive(Debug, Clone, Default)]
pub struct Output {
    /// Exit code; `None` when the process failed to start or was killed (timeout, signal).
    pub code: Option<i32>,
    pub out: String,
    pub err: String,
    /// Why the process failed to start.
    pub error: Option<String>,
    /// Killed after the timeout.
    pub timed_out: bool,
}

impl Output {
    pub fn ok(&self) -> bool {
        self.code == Some(0)
    }

    /// stdout + stderr, trimmed.
    pub fn text(&self) -> String {
        format!("{}{}", self.out, self.err).trim().to_string()
    }

    fn failed(e: std::io::Error) -> Self {
        Self { error: Some(e.to_string()), ..Self::default() }
    }
}

/// A command to run once: `exec(cmd, args)`, options, then `.run().await` or `.run_sync()`.
#[derive(Debug, Clone)]
pub struct Exec {
    cmd: OsString,
    args: Vec<OsString>,
    timeout: Duration,
    env: Vec<(OsString, OsString)>,
    cwd: Option<PathBuf>,
    capture: Capture,
    input: Option<Vec<u8>>,
}

/// Run `cmd args…` with the child environment, a 20 s timeout and both streams collected.
pub fn exec<I, S>(cmd: impl AsRef<OsStr>, args: I) -> Exec
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    Exec {
        cmd: cmd.as_ref().to_owned(),
        args: args.into_iter().map(|a| a.as_ref().to_owned()).collect(),
        timeout: TIMEOUT,
        env: Vec::new(),
        cwd: None,
        capture: Capture::Both,
        input: None,
    }
}

impl Exec {
    pub fn arg(mut self, arg: impl AsRef<OsStr>) -> Self {
        self.args.push(arg.as_ref().to_owned());
        self
    }

    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.args.extend(args.into_iter().map(|a| a.as_ref().to_owned()));
        self
    }

    /// Killed after this long.
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Variables added on top of the child environment.
    pub fn envs<I, K, V>(mut self, vars: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: AsRef<OsStr>,
        V: AsRef<OsStr>,
    {
        self.env.extend(vars.into_iter().map(|(k, v)| (k.as_ref().to_owned(), v.as_ref().to_owned())));
        self
    }

    pub fn cwd(mut self, dir: impl AsRef<Path>) -> Self {
        self.cwd = Some(dir.as_ref().to_owned());
        self
    }

    pub fn capture(mut self, capture: Capture) -> Self {
        self.capture = capture;
        self
    }

    /// Written to stdin (closed after it).
    pub fn input(mut self, input: impl Into<Vec<u8>>) -> Self {
        self.input = Some(input.into());
        self
    }

    fn pipes(&self) -> [Stdio; 3] {
        let pipe = |on: bool| if on { Stdio::piped() } else { Stdio::null() };
        [pipe(self.input.is_some()), pipe(self.capture != Capture::Err), pipe(self.capture != Capture::Out)]
    }

    fn std_command(&self) -> std::process::Command {
        let mut c = std::process::Command::new(&self.cmd);
        let [stdin, stdout, stderr] = self.pipes();
        c.args(&self.args).env_clear().envs(crate::config::child_env()).envs(self.env.iter().cloned());
        c.stdin(stdin).stdout(stdout).stderr(stderr);
        if let Some(dir) = &self.cwd {
            c.current_dir(dir);
        }
        c
    }

    pub async fn run(self) -> Output {
        let mut c = tokio::process::Command::from(self.std_command());
        c.kill_on_drop(true);
        let mut child = match c.spawn() {
            Ok(ch) => ch,
            Err(e) => return Output::failed(e),
        };
        if let (Some(mut stdin), Some(input)) = (child.stdin.take(), self.input) {
            tokio::spawn(async move {
                let _ = stdin.write_all(&input).await;
            });
        }
        let read = |pipe: Option<Box<dyn tokio::io::AsyncRead + Unpin + Send>>| {
            tokio::spawn(async move {
                let mut buf = Vec::new();
                if let Some(mut p) = pipe {
                    let _ = p.read_to_end(&mut buf).await;
                }
                String::from_utf8_lossy(&buf).into_owned()
            })
        };
        let out = read(child.stdout.take().map(|p| Box::new(p) as _));
        let err = read(child.stderr.take().map(|p| Box::new(p) as _));
        let mut timed_out = false;
        let code = match tokio::time::timeout(self.timeout, child.wait()).await {
            Ok(Ok(status)) => status.code(),
            Ok(Err(_)) => None,
            Err(_) => {
                let _ = child.kill().await;
                timed_out = true;
                None
            }
        };
        let collect = |h: tokio::task::JoinHandle<String>| async move {
            tokio::time::timeout(PIPE_GRACE, h).await.ok().and_then(Result::ok).unwrap_or_default()
        };
        Output { code, out: collect(out).await, err: collect(err).await, error: None, timed_out }
    }

    /// `run` for the places that can't wait (startup probes, worker threads, exit hooks).
    pub fn run_sync(self) -> Output {
        let mut child = match self.std_command().spawn() {
            Ok(ch) => ch,
            Err(e) => return Output::failed(e),
        };
        if let (Some(mut stdin), Some(input)) = (child.stdin.take(), self.input) {
            std::thread::spawn(move || {
                let _ = stdin.write_all(&input);
            });
        }
        let read = |pipe: Option<Box<dyn Read + Send>>| {
            let (tx, rx) = mpsc::channel();
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                if let Some(mut p) = pipe {
                    let _ = p.read_to_end(&mut buf);
                }
                let _ = tx.send(String::from_utf8_lossy(&buf).into_owned());
            });
            rx
        };
        let out = read(child.stdout.take().map(|p| Box::new(p) as _));
        let err = read(child.stderr.take().map(|p| Box::new(p) as _));
        let started = Instant::now();
        let mut timed_out = false;
        let code = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status.code(),
                Ok(None) if started.elapsed() < self.timeout => std::thread::sleep(Duration::from_millis(10)),
                waited => {
                    timed_out = matches!(waited, Ok(None));
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
            }
        };
        let collect = |rx: mpsc::Receiver<String>| rx.recv_timeout(PIPE_GRACE).unwrap_or_default();
        Output { code, out: collect(out), err: collect(err), error: None, timed_out }
    }
}

/// A lazy command wrapper of mise (Omarchy puts `~/.local/share/mise/command-wrappers` first
/// on PATH): running one makes mise download and install its own copy of the tool.
pub fn is_lazy_wrapper(path: &Path) -> bool {
    path.to_string_lossy().contains("/mise/command-wrappers/")
}

/// Where `bin` is on PATH: the first real file, else a lazy mise wrapper when that is all there
/// is (check with `is_lazy_wrapper` before running it for a mere status), else nothing.
pub fn which(bin: &str) -> Option<PathBuf> {
    which_in(&std::env::var_os("PATH")?, bin)
}

/// `which` over the given PATH value.
pub fn which_in(path: &OsStr, bin: &str) -> Option<PathBuf> {
    let mut wrapper = None;
    for dir in std::env::split_paths(path).filter(|d| !d.as_os_str().is_empty()) {
        let p = dir.join(bin);
        if !p.is_file() {
            continue;
        }
        if !is_lazy_wrapper(&p) {
            return Some(p);
        }
        wrapper.get_or_insert(p);
    }
    wrapper
}

/// A word for sh: plain words as they are, anything else in single quotes ('a'\''b').
pub fn shq(s: &str) -> String {
    let plain = !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"_@%+=:,./-".contains(&b));
    if plain { s.to_string() } else { shq_always(s) }
}

/// A word for sh, always in single quotes (text other code expects verbatim).
pub fn shq_always(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn runs_without_a_shell_with_timeouts_and_input() {
        let r = exec("printf", ["%s", "$HOME; echo hi"]).run().await;
        assert_eq!((r.code, r.out.as_str(), r.error.is_none()), (Some(0), "$HOME; echo hi", true));
        let missing = exec("definitely-not-a-command-xyz", [""; 0]).run().await;
        assert!(missing.code.is_none() && missing.error.is_some());
        let slow = exec("sleep", ["5"]).timeout(Duration::from_millis(100)).run().await;
        assert!(slow.code.is_none() && slow.error.is_none() && slow.timed_out);
        let fed = exec("cat", [""; 0]).input("fed").run().await;
        assert_eq!(fed.out, "fed");

        let sync = exec("sh", ["-c", "cat; echo oops >&2"]).input("fed").run_sync();
        assert_eq!((sync.code, sync.out.as_str(), sync.err.as_str()), (Some(0), "fed", "oops\n"));
        let only_out = exec("sh", ["-c", "echo out; echo err >&2"]).capture(Capture::Out).run_sync();
        assert_eq!((only_out.out.as_str(), only_out.err.as_str()), ("out\n", ""));
        let slow = exec("sleep", ["5"]).timeout(Duration::from_millis(100)).run_sync();
        assert!(slow.code.is_none() && slow.timed_out);
        assert!(exec("definitely-not-a-command-xyz", [""; 0]).run_sync().error.is_some());
    }

    #[test]
    fn real_installs_win_over_lazy_mise_wrappers() {
        let dir = tempfile::tempdir().unwrap();
        let wrappers = dir.path().join("mise/command-wrappers/bin");
        let local = dir.path().join("bin");
        for d in [&wrappers, &local] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(wrappers.join("tool"), "").unwrap();
        std::fs::write(wrappers.join("only-wrapped"), "").unwrap();
        std::fs::write(local.join("tool"), "").unwrap();
        let path = OsString::from(format!("{}:{}", wrappers.display(), local.display()));
        assert_eq!(which_in(&path, "tool"), Some(local.join("tool")));
        assert_eq!(which_in(&path, "only-wrapped"), Some(wrappers.join("only-wrapped")));
        assert_eq!(which_in(&path, "missing"), None);
        assert!(which("sh").is_some());
    }

    #[test]
    fn shell_quoting() {
        assert_eq!(shq("/usr/bin/ssh"), "/usr/bin/ssh");
        assert_eq!(shq("it's here"), r"'it'\''s here'");
        assert_eq!(shq(""), "''");
        assert_eq!(shq("a b"), "'a b'");
        assert_eq!(shq_always("/usr/bin/ssh"), "'/usr/bin/ssh'");
    }
}
