//! Hub settings from `HUBNESS_*` environment variables (same names and defaults as the
//! TypeScript server, so both can run on the same data folder).

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use crate::paths::resolve;

#[derive(Debug, Clone)]
pub struct Config {
    pub port: u16,
    pub host: String,
    /// Host names the hub is reached by besides loopback and IP addresses
    /// (`HUBNESS_ALLOWED_HOSTS`, comma-separated: a reverse proxy's domain).
    pub allowed_hosts: Vec<String>,
    pub data_dir: PathBuf,
    pub db_path: PathBuf,
    pub logs_dir: PathBuf,
    pub chats_dir: PathBuf,
    /// Hub working folder: inbox for new chats, projects, home — the system project.
    pub hub_home: PathBuf,
    pub inbox_dir: PathBuf,
    pub projects_dir: PathBuf,
    pub home_project_dir: PathBuf,
    /// The built web app (`pnpm build`), served from the same origin.
    pub web_dist: PathBuf,
    /// `HUBNESS_WEB_DIST` was set: serve that folder even when the web app is embedded.
    pub web_dist_explicit: bool,
}

impl Config {
    /// Read the settings. `.env` in the current folder is loaded first (it never overrides
    /// variables that are already set). Relative defaults resolve against the current folder,
    /// which is the repository root when started via `cargo run` there.
    pub fn from_env() -> anyhow::Result<Self> {
        let _ = dotenvy::dotenv();
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        let port = match var("HUBNESS_PORT") {
            Some(p) => p.parse().map_err(|_| anyhow::anyhow!("HUBNESS_PORT must be a port number"))?,
            None => 8787,
        };
        let home = std::env::var("HOME").map(PathBuf::from).unwrap_or_else(|_| PathBuf::from("/"));
        let mut config = Self::new(
            port,
            var("HUBNESS_HOST").unwrap_or_else(|| "127.0.0.1".into()),
            &resolve(&var("HUBNESS_DATA_DIR").unwrap_or_else(|| ".data".into())),
            &var("HUBNESS_HOME").map(|h| resolve(&h)).unwrap_or_else(|| home.join("hub")),
            &resolve(&var("HUBNESS_WEB_DIST").unwrap_or_else(|| "apps/web/dist".into())),
        );
        config.web_dist_explicit = var("HUBNESS_WEB_DIST").is_some();
        config.allowed_hosts = var("HUBNESS_ALLOWED_HOSTS")
            .map(|v| v.split(',').map(|h| h.trim().to_ascii_lowercase()).filter(|h| !h.is_empty()).collect())
            .unwrap_or_default();
        Ok(config)
    }

    pub fn new(port: u16, host: String, data_dir: &Path, hub_home: &Path, web_dist: &Path) -> Self {
        Self {
            port,
            host,
            allowed_hosts: Vec::new(),
            data_dir: data_dir.to_path_buf(),
            db_path: data_dir.join("hubness.sqlite"),
            logs_dir: data_dir.join("logs"),
            chats_dir: data_dir.join("chats"),
            hub_home: hub_home.to_path_buf(),
            inbox_dir: hub_home.join("inbox"),
            projects_dir: hub_home.join("projects"),
            home_project_dir: hub_home.join("home"),
            web_dist: web_dist.to_path_buf(),
            web_dist_explicit: false,
        }
    }

    /// Create the folders the hub writes to.
    pub fn ensure_dirs(&self) -> std::io::Result<()> {
        for d in [&self.data_dir, &self.logs_dir, &self.chats_dir, &self.inbox_dir, &self.projects_dir, &self.home_project_dir] {
            std::fs::create_dir_all(d)?;
        }
        Ok(())
    }

    /// Folder with the symlink workspaces of groups (local workspace provider).
    pub fn groups_dir(&self) -> PathBuf {
        self.data_dir.join("groups")
    }
}

/// Environment for child processes (agents, Run, Shell, CLI): without hub settings and
/// secrets (`HUBNESS_*`, including the secrets key) and without the internal pnpm/npm
/// variables the hub may have been started with.
pub fn child_env() -> Vec<(OsString, OsString)> {
    // `vars_os`: a variable that is not UTF-8 is passed on as it is (`vars` would panic on it,
    // on every child the hub starts)
    std::env::vars_os().filter(|(k, _)| !hub_variable(k)).collect()
}

/// A variable the children never get.
fn hub_variable(name: &OsStr) -> bool {
    let name = name.as_encoded_bytes();
    [&b"HUBNESS_"[..], b"npm_", b"PNPM_", b"pnpm_"].iter().any(|p| name.starts_with(p)) || name == b"INIT_CWD"
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStrExt;

    #[test]
    fn children_get_neither_hub_settings_nor_a_panic_on_odd_variables() {
        for hub in ["HUBNESS_SECRET_KEY", "HUBNESS_", "npm_config_x", "PNPM_HOME", "pnpm_x", "INIT_CWD"] {
            assert!(hub_variable(OsStr::new(hub)), "{hub}");
        }
        for other in ["PATH", "HOME", "HUBNES", "MY_HUBNESS_X", "INIT_CWD2", "NPM_TOKEN"] {
            assert!(!hub_variable(OsStr::new(other)), "{other}");
        }
        // names and values that are not UTF-8 are told apart all the same
        assert!(hub_variable(OsStr::from_bytes(b"HUBNESS_\xff")) && !hub_variable(OsStr::from_bytes(b"\xffHUBNESS_")));
        assert!(child_env().iter().all(|(k, _)| !hub_variable(k)));
    }
}
