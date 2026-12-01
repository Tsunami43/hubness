//! `hubness`: the one command of hubness.
//!
//! One build for every machine: it runs and manages a hub, and it is the client of hubs
//! elsewhere (TUI, `webapp`). A machine that only uses remote hubs just never starts one.

mod hubenv;
mod service;
mod update;
mod webapp;

use anyhow::Context;
use clap::{Parser, Subcommand};

const EXAMPLES: &str = "\
Examples:
  hubness server start         run the hub in the background (systemd user service)
  hubness user add alice       create the hub's account (needed to use the hub from elsewhere)
  hubness server status        is it up? URL, data folder, accounts
  hubness tui                  open the terminal UI
  hubness webapp               open the web app in the browser
  hubness update               install the latest release

Docs: https://github.com/Tsunami43/hubness";

/// The `hubness` command line.
#[derive(Parser)]
#[command(
    name = "hubness",
    version = concat!(env!("CARGO_PKG_VERSION"), " ", env!("HUBNESS_TARGET")),
    about = "hubness — a self-hosted hub for coding agents (web app, terminal UI, API)",
    after_help = EXAMPLES,
    disable_help_subcommand = true
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the hub in the foreground (HUBNESS_* variables and ./.env)
    #[command(after_help = "Settings: HUBNESS_HOST (127.0.0.1), HUBNESS_PORT (8787), HUBNESS_DATA_DIR (./.data).\n\
                            For a background service use `hubness server start` instead.")]
    Serve,
    /// Run the hub as a background service: start | stop | restart | status | logs | config
    #[command(
        subcommand,
        after_help = "Examples:\n  hubness server start\n  hubness server start --data-dir ~/old-hub/.data\n  hubness server logs -f\n  hubness server config port 9000 && hubness server restart"
    )]
    Server(service::ServerCommand),
    /// The hub's one account: add | passwd | show
    #[command(subcommand)]
    User(UserCommand),
    /// Open the terminal UI
    Tui(hubness_tui::cli::Args),
    /// Open the hub's web app in the browser
    Webapp(webapp::Args),
    /// Update hubness to the latest release (or --version X)
    Update(update::Args),
    /// The hub MCP server for agent sessions (stdio; started by the hub)
    #[command(hide = true)]
    Mcp,
    /// git credential helper for the hub's own git runs (started by git)
    #[command(name = "git-credential-helper", hide = true)]
    GitCredentialHelper {
        /// get | store | erase
        action: String,
    },
}

#[derive(Subcommand)]
#[command(after_help = "Passwords are asked for (hidden), or read from stdin when it is not a terminal.\n\
                        Works on the service's data folder (or HUBNESS_DATA_DIR), also while the hub runs.")]
enum UserCommand {
    /// Create the hub's account (turns sign-in on; hubness has one account)
    Add { name: String },
    /// Set a new password for the account (signs it out everywhere)
    Passwd {
        /// Ignored (older instructions name the account)
        name: Option<String>,
    },
    /// Show the account
    #[command(alias = "list")]
    Show,
}

fn main() -> anyhow::Result<()> {
    // `--version` also mentions a newer release when the cached daily check knows one
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() == 1 && (args[0] == "--version" || args[0] == "-V") {
        println!("{}", update::long_version());
        if let Some(latest) = update::cached_newer(false) {
            println!("hubness {latest} is available: hubness update");
        }
        return Ok(());
    }
    match Cli::parse().command {
        Command::Serve => serve(),
        Command::Server(cmd) => service::run(cmd),
        Command::Mcp => mcp(),
        Command::User(cmd) => user(cmd),
        Command::GitCredentialHelper { action } => git_credential_helper(&action),
        Command::Tui(args) => tui(args),
        Command::Webapp(args) => webapp::run(args),
        Command::Update(args) => update::run(args),
    }
}

/// The TUI; when it quits to match the hub's version, install that release and open the
/// TUI again from the new binary on the same hub. A switch that fails (no such release for
/// this machine, no network, a binary that can't be replaced) is remembered for that hub
/// version and the TUI opens on the hub again with the reason — never an exit that asks the
/// same question at the next start.
fn tui(mut args: hubness_tui::cli::Args) -> anyhow::Result<()> {
    let mut notice = None;
    loop {
        match args.clone().run(update::can_follow_hub(), notice.take())? {
            hubness_tui::Outcome::Quit => return Ok(()),
            hubness_tui::Outcome::FollowHub { version, url } => match update::follow_hub(&version) {
                Ok(exe) => {
                    use std::os::unix::process::CommandExt;
                    return Err(std::process::Command::new(&exe).args(restart_args(&url, args.user.as_deref())).exec())
                        .with_context(|| format!("can't start {} again", exe.display()));
                }
                Err(e) => {
                    hubness_tui::hubs::keep_version(&url, &version);
                    notice = Some(follow_failed(&version, &e));
                    args.url = Some(url);
                }
            },
        }
    }
}

/// The arguments the switched binary opens the TUI with: the same hub, the same `--user`.
fn restart_args(url: &str, user: Option<&str>) -> Vec<String> {
    let mut a = vec!["tui".to_string(), "--url".to_string(), url.to_string()];
    if let Some(u) = user.filter(|u| !u.is_empty()) {
        a.extend(["--user".to_string(), u.to_string()]);
    }
    a
}

/// What the TUI says after a switch to the hub's version failed.
fn follow_failed(version: &str, e: &anyhow::Error) -> String {
    format!(
        "hubness {version} could not be installed here:\n{e:#}\n\nThis TUI stays on {}. It asks again when the hub runs another version; to match this one by hand:\n  {}",
        env!("CARGO_PKG_VERSION"),
        hubness_tui::match_command(version),
    )
}

fn serve() -> anyhow::Result<()> {
    let config = hubness_server::Config::from_env()?;
    // the web's "Update" button runs `hubness update` from this binary; a cargo build
    // (target/debug, target/release) is a checkout and isn't replaced
    if let Ok(exe) = std::env::current_exe().and_then(|e| e.canonicalize())
        && !update::is_cargo_build(&exe)
    {
        hubness_server::version::set_updater(exe);
    }
    tokio::runtime::Builder::new_multi_thread().enable_all().build()?.block_on(hubness_server::serve(config))
}

fn user(cmd: UserCommand) -> anyhow::Result<()> {
    let args: Vec<String> = match cmd {
        UserCommand::Add { name } => vec!["add".into(), name],
        UserCommand::Passwd { .. } => vec!["passwd".into()],
        UserCommand::Show => vec!["show".into()],
    };
    // accounts live where the service keeps its data, unless HUBNESS_DATA_DIR says otherwise
    if std::env::var_os("HUBNESS_DATA_DIR").is_none_or(|v| v.is_empty())
        && let Some(dir) = hubenv::service_data_dir()
    {
        eprintln!("hubness: data folder {} (from hub.env)", dir.display());
        // SAFETY: single-threaded at this point, before any runtime or thread starts
        unsafe { std::env::set_var("HUBNESS_DATA_DIR", dir) };
    }
    hubness_server::users::cli(&args)
}

fn mcp() -> anyhow::Result<()> {
    tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(hubness_server::mcp::run_stdio())
}

/// No runtime, no .env: it starts on every git request and only reads its environment.
fn git_credential_helper(action: &str) -> anyhow::Result<()> {
    Ok(hubness_server::git_auth::credential_helper(action, &mut std::io::stdin().lock(), &mut std::io::stdout().lock())?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switched_binary_opens_the_same_hub_as_the_same_user() {
        assert_eq!(restart_args("https://hub.example", None), ["tui", "--url", "https://hub.example"]);
        assert_eq!(restart_args("https://hub.example", Some("")), ["tui", "--url", "https://hub.example"]);
        assert_eq!(restart_args("https://hub.example", Some("alice")), ["tui", "--url", "https://hub.example", "--user", "alice"]);
    }

    #[test]
    fn a_failed_switch_says_why_and_how_to_do_it_by_hand() {
        let e = anyhow::anyhow!("404").context("can't download the archive");
        let text = follow_failed("0.5.1", &e);
        assert!(text.contains("can't download the archive: 404"), "{text}");
        assert!(text.contains("hubness update --version 0.5.1"), "{text}");
        // a release from before signing is installed by the installer, not by `hubness update`
        let old = follow_failed("0.4.9", &e);
        assert!(old.contains("install.sh") && old.contains("--version 0.4.9") && !old.contains("hubness update"), "{old}");
    }
}
