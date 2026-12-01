//! Command-line arguments of `hubness tui`.

/// Connection settings of the terminal UI.
#[derive(Debug, Clone, clap::Args)]
pub struct Args {
    /// Hub address: a URL, a domain or an IP (with :port); saved for the next start.
    /// Without it the last hub opens, or the first run asks for one
    #[arg(long, env = "HUBNESS_URL", value_name = "ADDRESS")]
    pub url: Option<String>,
    /// Username to prefill on the sign-in screen of a hub with accounts
    #[arg(long)]
    pub user: Option<String>,
}

impl Args {
    /// Start a runtime and run the TUI until the user quits (or it quits to match the hub's
    /// version: `follow` — the binary may be switched to it, see `crate::Outcome`). `notice`
    /// is shown once the hub is open (why the last switch failed).
    pub fn run(self, follow: bool, notice: Option<String>) -> anyhow::Result<crate::Outcome> {
        tokio::runtime::Builder::new_multi_thread().enable_all().build()?.block_on(crate::run(
            self.url.as_deref(),
            self.user.as_deref(),
            follow,
            notice,
        ))
    }
}
