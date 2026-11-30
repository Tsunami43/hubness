//! Running official CLIs for System pages (C locale, no colors, with a timeout).
//! Arguments go straight to the program (no shell).

use std::time::Duration;

/// Default timeout of a command.
pub const TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug, Clone, Default)]
pub struct CmdResult {
    pub code: i32,
    pub out: String,
    pub err: String,
}

impl CmdResult {
    /// stdout + stderr, trimmed (what the UI shows for an action).
    pub fn output(&self) -> String {
        format!("{}{}", self.out, self.err).trim().to_string()
    }
}

/// Run `cmd args…` with the default timeout.
pub async fn sh(cmd: &str, args: &[&str]) -> CmdResult {
    sh_timeout(cmd, args, TIMEOUT).await
}

/// Run `cmd args…`: a missing binary is code 127, a killed or timed-out process code 1
/// (with the output read so far).
pub async fn sh_timeout(cmd: &str, args: &[&str], timeout: Duration) -> CmdResult {
    let r = crate::proc::exec(cmd, args).envs([("LC_ALL", "C"), ("SYSTEMD_COLORS", "0")]).timeout(timeout).run().await;
    match r.error {
        Some(e) => CmdResult { code: 127, out: r.out, err: e },
        None => CmdResult { code: r.code.unwrap_or(1), out: r.out, err: r.err },
    }
}

/// Whether `bin` is a file in one of the PATH folders.
pub fn on_path(bin: &str) -> bool {
    crate::proc::which(bin).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn runs_without_a_shell() {
        let r = sh("printf", &["%s", "$HOME; echo hi"]).await;
        assert_eq!(r.code, 0);
        assert_eq!(r.out, "$HOME; echo hi");
        assert_eq!(sh("definitely-not-a-command-xyz", &[]).await.code, 127);
        let slow = sh_timeout("sleep", &["5"], Duration::from_millis(100)).await;
        assert_eq!(slow.code, 1);
        assert!(on_path("sh"));
        assert!(!on_path("definitely-not-a-command-xyz"));
    }
}
