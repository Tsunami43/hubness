//! `hubness update`: replace this binary with a GitHub release of the same target.
//!
//! Releases live at `$HUBNESS_RELEASE_URL` (default `https://github.com/Tsunami43/hubness/releases`):
//! - `latest/download/VERSION` — the latest version (a plain file: no API, no rate limit);
//! - `download/v<version>/hubness-<version>-<target>-full.tar.gz` (`-full`: the name from when
//!   there was also a client build; its `-client` name holds the same binary, so a client
//!   build's `hubness update` moves to it);
//! - `download/v<version>/SHA256SUMS` and `SHA256SUMS.minisig`, its minisign signature.
//!
//! The release workflow signs `SHA256SUMS` with the hubness release key (RELEASING.md); an
//! archive is installed only when that signature checks out with a key built in here
//! (`RELEASE_KEYS`) and the archive matches its line. A checksum next to the archive alone
//! proves nothing: whoever could replace the archive could replace it too.
//!
//! The base may be a `file://` folder with the same layout (tests). The archive holds a
//! `hubness-<version>-<target>-full/` folder with the `hubness` binary.
//!
//! The last known latest version is cached in `$XDG_CACHE_HOME/hubness/update-check`, so
//! `hubness --version` and `hubness server status` can mention an update without a network
//! request on every command.

use std::cmp::Ordering;
use std::io::{IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, anyhow, bail};
use hubness_core::version::{Version, compare};
use sha2::{Digest, Sha256};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The release signing key(s): `minisign.pub` at the repository root (RELEASING.md), built in.
/// Every line but comments is a key, so a new key can be added before the old one is retired.
const RELEASE_KEYS: &str = include_str!("../../../minisign.pub");
pub const TARGET: &str = env!("HUBNESS_TARGET");
const RELEASES: &str = "https://github.com/Tsunami43/hubness/releases";
pub const INSTALL: &str = "curl -fsSL https://raw.githubusercontent.com/Tsunami43/hubness/main/install.sh | sh";
/// Exit code of `hubness update --check` when a newer release exists.
const EXIT_UPDATE_AVAILABLE: i32 = 10;
const CHECK_EVERY: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(clap::Args)]
#[command(after_help = "Examples:\n  hubness update --check       exit code 0: up to date, 10: an update is available\n  \
                        hubness update               install the latest release\n  \
                        hubness update --version 0.2.0 --yes   a specific release (also an older one)")]
pub struct Args {
    /// Only report whether a newer release exists
    #[arg(long)]
    check: bool,
    /// Install this release instead of the latest one (a downgrade asks first)
    #[arg(long = "version", value_name = "X")]
    version: Option<String>,
    /// Don't ask: allow a downgrade, or replacing a binary installed by cargo
    #[arg(short, long)]
    yes: bool,
}

/// `hubness 0.2.0 x86_64-unknown-linux-gnu`
pub fn long_version() -> String {
    format!("hubness {VERSION} {TARGET}")
}

pub fn run(args: Args) -> anyhow::Result<()> {
    let base = releases_url();
    let wanted = match args.version.as_deref() {
        Some(v) => {
            let v = v.trim().trim_start_matches('v').to_string();
            Version::parse(&v).with_context(|| format!("not a version: {v} (e.g. 0.2.0)"))?;
            v
        }
        None => {
            let latest = latest_version(&base, Duration::from_secs(30))?;
            save_cache(&latest);
            latest
        }
    };
    let order = compare(&wanted, VERSION);
    let link = format!("https://github.com/Tsunami43/hubness/releases/tag/v{wanted}");

    if args.check {
        if order == Ordering::Greater {
            println!("hubness {wanted} is available (this is {VERSION}): hubness update");
            println!("  changes: {link}");
            std::process::exit(EXIT_UPDATE_AVAILABLE);
        }
        println!("hubness {VERSION} is up to date");
        return Ok(());
    }
    match order {
        Ordering::Equal => {
            println!("hubness {VERSION} is already installed");
            return Ok(());
        }
        Ordering::Less if args.version.is_none() => {
            println!("hubness {VERSION} is newer than the latest release {wanted}: nothing to do");
            return Ok(());
        }
        Ordering::Less => {
            if !confirm(args.yes, &format!("Downgrade hubness {VERSION} to {wanted}?"))? {
                bail!("not downgraded (pass --yes to allow it)");
            }
        }
        Ordering::Greater => {}
    }

    let exe = std::env::current_exe().context("can't find the running hubness binary")?;
    let exe = exe.canonicalize().unwrap_or(exe);
    if let Some(bin) = cargo_bin(&exe) {
        println!("{} was installed by cargo ({}).", exe.display(), bin.display());
        println!("  `cargo install --locked --git https://github.com/Tsunami43/hubness hubness` keeps cargo's records right.");
        if !confirm(args.yes, "Replace it with the release binary anyway?")? {
            bail!("not updated (pass --yes to replace it anyway)");
        }
    }

    install_release(&base, &wanted, &exe)?;
    save_cache(&wanted);
    println!("updated hubness {VERSION} → {wanted}: {}", exe.display());
    println!("  changes: {link}");
    restart_service(&exe);
    Ok(())
}

/// Download the signed release `wanted` of this target and put it in place of `exe`.
fn install_release(base: &str, wanted: &str, exe: &Path) -> anyhow::Result<()> {
    let name = archive_name(wanted, TARGET);
    let url = format!("{base}/download/v{wanted}/{name}");
    println!("downloading {name}");
    let sums = signed_sums(&format!("{base}/download/v{wanted}"), wanted, &release_keys())?;
    let archive = fetch(&url, None, MAX_ARCHIVE).with_context(|| format!("can't download {url} (is {wanted} released for {TARGET}?)"))?;
    verify(&archive, &sums, &name)?;
    let binary = extract(&archive)?;
    install(exe, &binary, wanted)
}

/// Whether the TUI may switch this binary to a remote hub's version: not when this machine
/// runs its own hub as a service (it would change that hub along with it), and not a cargo
/// build (a checkout's `target/…` or `cargo install`).
pub fn can_follow_hub() -> bool {
    !crate::service::is_installed()
        && std::env::current_exe()
            .ok()
            .map(|e| e.canonicalize().unwrap_or(e))
            .is_some_and(|e| !is_cargo_build(&e) && cargo_bin(&e).is_none())
}

/// The TUI asked (and the user agreed) to match the hub it is connected to: install the
/// hub's version, newer or older than this one. Returns the binary to start again.
pub fn follow_hub(version: &str) -> anyhow::Result<PathBuf> {
    let wanted = version.trim().trim_start_matches('v');
    Version::parse(wanted).with_context(|| format!("the hub reports no release version: {wanted:?}"))?;
    let exe = std::env::current_exe().context("can't find the running hubness binary")?;
    let exe = exe.canonicalize().unwrap_or(exe);
    if compare(wanted, VERSION) != Ordering::Equal {
        install_release(&releases_url(), wanted, &exe)?;
        println!("switched hubness {VERSION} → {wanted} to match the hub: {}", exe.display());
    }
    Ok(exe)
}

/// `…/target/debug/hubness`, `…/target/release/hubness`, `…/target/<triple>/release/hubness`.
pub fn is_cargo_build(exe: &Path) -> bool {
    exe.ancestors().skip(1).take(3).any(|d| d.file_name().is_some_and(|n| n == "target"))
}

fn releases_url() -> String {
    std::env::var("HUBNESS_RELEASE_URL").ok().filter(|v| !v.is_empty()).unwrap_or_else(|| RELEASES.into()).trim_end_matches('/').to_string()
}

/// `hubness-0.2.0-x86_64-unknown-linux-gnu-full.tar.gz`
pub fn archive_name(version: &str, target: &str) -> String {
    format!("hubness-{version}-{target}-full.tar.gz")
}

fn latest_version(base: &str, timeout: Duration) -> anyhow::Result<String> {
    let url = format!("{base}/latest/download/VERSION");
    let body = fetch(&url, Some(timeout), MAX_TEXT).with_context(|| format!("can't find the latest release ({url})"))?;
    let v = String::from_utf8_lossy(&body).trim().trim_start_matches('v').to_string();
    Version::parse(&v).with_context(|| format!("{url} doesn't hold a version: {v:?}"))?;
    Ok(v)
}

// ---------- downloads ----------

/// The most a release archive may weigh (the binary with the web app inside is a few dozen MB).
const MAX_ARCHIVE: u64 = 512 * 1024 * 1024;
/// The most `VERSION`, `SHA256SUMS` and its signature may weigh.
const MAX_TEXT: u64 = 1024 * 1024;

/// The body of a URL (`file://` reads a local file), `max` bytes at most: what is on the other
/// side is not trusted until its signature is checked, and it is held in memory. `timeout`
/// bounds the whole request, and 30 s without a byte ends any of them.
fn fetch(url: &str, timeout: Option<Duration>, max: u64) -> anyhow::Result<Vec<u8>> {
    let too_big = || anyhow!("{url} is larger than {} MB: not a hubness release", max.div_ceil(1024 * 1024));
    if let Some(path) = url.strip_prefix("file://") {
        let mut body = Vec::new();
        std::fs::File::open(path).and_then(|f| f.take(max + 1).read_to_end(&mut body)).with_context(|| format!("can't read {path}"))?;
        if body.len() as u64 > max {
            return Err(too_big());
        }
        return Ok(body);
    }
    let url = url.to_string();
    tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(async move {
        // a download that stalls halfway fails instead of hanging (the web's Update stays busy until it ends)
        let mut client = reqwest::Client::builder()
            .user_agent(format!("hubness/{VERSION}"))
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(30));
        if let Some(t) = timeout {
            client = client.timeout(t);
        }
        let mut resp = client.build()?.get(&url).send().await?;
        let status = resp.status();
        if !status.is_success() {
            bail!("{url}: HTTP {status}");
        }
        if resp.content_length().is_some_and(|n| n > max) {
            return Err(too_big());
        }
        let mut body = Vec::new();
        while let Some(chunk) = resp.chunk().await? {
            if (body.len() + chunk.len()) as u64 > max {
                return Err(too_big());
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    })
}

fn built_in_keys() -> Vec<String> {
    RELEASE_KEYS.lines().map(str::trim).filter(|l| !l.is_empty() && !l.contains("comment:")).map(String::from).collect()
}

/// The built-in keys, or `HUBNESS_RELEASE_PUBKEY` instead (tests, a mirror signed with its own key).
fn release_keys() -> Vec<String> {
    match std::env::var("HUBNESS_RELEASE_PUBKEY") {
        Ok(k) if !k.trim().is_empty() => vec![k.trim().to_string()],
        _ => built_in_keys(),
    }
}

/// The `SHA256SUMS` of the release folder `dir`, once its signature checks out.
fn signed_sums(dir: &str, version: &str, keys: &[String]) -> anyhow::Result<String> {
    let timeout = Some(Duration::from_secs(30));
    let sums = fetch(&format!("{dir}/SHA256SUMS"), timeout, MAX_TEXT).context("can't download SHA256SUMS")?;
    let sig = fetch(&format!("{dir}/SHA256SUMS.minisig"), timeout, MAX_TEXT).with_context(|| {
        format!("hubness {version} has no signature (SHA256SUMS.minisig): releases made before signing can't be installed by `hubness update` (use install.sh --version)")
    })?;
    check_signature(&sums, &String::from_utf8_lossy(&sig), keys)?;
    String::from_utf8(sums).context("SHA256SUMS is not text")
}

/// `data` is signed (minisign, prehashed) with one of `keys`.
fn check_signature(data: &[u8], signature: &str, keys: &[String]) -> anyhow::Result<()> {
    let signature =
        minisign_verify::Signature::decode(signature).map_err(|e| anyhow!("broken signature file: {e}; nothing was changed"))?;
    let ok = keys.iter().filter_map(|k| minisign_verify::PublicKey::from_base64(k).ok()).any(|k| k.verify(data, &signature, false).is_ok());
    if !ok {
        bail!("the signature of SHA256SUMS doesn't match the hubness release key; nothing was changed");
    }
    Ok(())
}

/// The archive matches its line of `SHA256SUMS` (`<hex>  <name>`).
fn verify(archive: &[u8], sums: &str, name: &str) -> anyhow::Result<()> {
    let want = sums
        .lines()
        .filter_map(|l| l.split_once(char::is_whitespace))
        .find(|(_, file)| file.trim_start().trim_start_matches('*') == name)
        .map(|(hex, _)| hex.to_ascii_lowercase())
        .with_context(|| format!("{name} is not listed in SHA256SUMS; nothing was changed"))?;
    let got: String = Sha256::digest(archive).iter().map(|b| format!("{b:02x}")).collect();
    if want != got {
        bail!("checksum mismatch: expected {want}, got {got}; nothing was changed");
    }
    Ok(())
}

/// The `hubness` binary out of a release `.tar.gz`.
fn extract(archive: &[u8]) -> anyhow::Result<Vec<u8>> {
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(archive));
    for entry in tar.entries().context("not a .tar.gz archive")? {
        let mut entry = entry.context("broken archive")?;
        let is_binary = entry.header().entry_type().is_file() && entry.path().is_ok_and(|p| p.file_name().is_some_and(|n| n == "hubness"));
        if is_binary {
            let mut bytes = Vec::new();
            entry.read_to_end(&mut bytes).context("broken archive")?;
            return Ok(bytes);
        }
    }
    bail!("the archive has no hubness binary")
}

// ---------- replacing the binary ----------

/// Write the new binary next to the old one, check that it runs, then rename it over the
/// old one (atomic; a running hub keeps its old file until it restarts).
fn install(exe: &Path, binary: &[u8], version: &str) -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let dir = exe.parent().context("the binary has no folder")?;
    let new = dir.join(".hubness.new");
    let _ = std::fs::remove_file(&new);
    let written = std::fs::File::create(&new).and_then(|mut f| {
        f.write_all(binary)?;
        f.sync_all()?;
        f.set_permissions(std::fs::Permissions::from_mode(0o755))
    });
    if let Err(e) = written {
        let _ = std::fs::remove_file(&new);
        return Err(replace_error(exe, e));
    }
    // a binary for another system or a broken download fails here, before anything changes
    let out = Command::new(&new).arg("--version").output();
    let reported = out.as_ref().map(|o| String::from_utf8_lossy(&o.stdout).to_string()).unwrap_or_default();
    // `hubness <version> <target>` — the whole version, not a prefix of it (0.4.1 is not 0.4.10)
    if !reported.lines().next().is_some_and(|l| l.strip_prefix("hubness ").and_then(|l| l.split_whitespace().next()) == Some(version)) {
        let _ = std::fs::remove_file(&new);
        match out {
            Err(e) => bail!("the downloaded binary doesn't run here ({e}); nothing was changed"),
            Ok(_) => bail!(
                "the downloaded binary isn't hubness {version} (it reports {:?}); nothing was changed",
                reported.lines().next().unwrap_or_default()
            ),
        }
    }
    std::fs::rename(&new, exe).map_err(|e| {
        let _ = std::fs::remove_file(&new);
        replace_error(exe, e)
    })
}

fn replace_error(exe: &Path, e: std::io::Error) -> anyhow::Error {
    let hint = match e.kind() {
        std::io::ErrorKind::PermissionDenied => "run it with sudo, or re-install into a folder you own:",
        std::io::ErrorKind::CrossesDevices => "the binary is on another file system; re-install it:",
        _ => "re-install it:",
    };
    anyhow::anyhow!("can't replace {}: {e}\n{hint}\n  {INSTALL}", exe.display())
}

/// `~/.cargo/bin` (or `$CARGO_HOME/bin`) when the binary lives there.
fn cargo_bin(exe: &Path) -> Option<PathBuf> {
    let home = std::env::var_os("CARGO_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").filter(|v| !v.is_empty()).map(|h| PathBuf::from(h).join(".cargo")))?;
    let bin = home.join("bin");
    let bin = bin.canonicalize().unwrap_or(bin);
    (exe.parent() == Some(bin.as_path())).then_some(bin)
}

fn confirm(yes: bool, question: &str) -> anyhow::Result<bool> {
    if yes {
        return Ok(true);
    }
    if !std::io::stdin().is_terminal() {
        return Ok(false);
    }
    print!("{question} [y/N] ");
    std::io::stdout().flush()?;
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    Ok(matches!(line.trim(), "y" | "Y" | "yes"))
}

/// The service runs the replaced binary: restart it with the new one (which also rewrites
/// the unit if it changed).
fn restart_service(exe: &Path) {
    if !crate::service::is_active() {
        return;
    }
    println!("restarting the hub service");
    match Command::new(exe).args(["server", "restart"]).status() {
        Ok(s) if s.success() => {}
        _ => eprintln!("the service didn't restart: run `hubness server restart`"),
    }
}

// ---------- cached check ----------

fn cache_file() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").filter(|v| !v.is_empty()).map(|h| PathBuf::from(h).join(".cache")))?;
    Some(base.join("hubness").join("update-check"))
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn save_cache(latest: &str) {
    if let Some(path) = cache_file() {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(path, format!("{} {latest}\n", now()));
    }
}

/// A newer release than this binary according to the cached check. With `refresh`, a check
/// older than a day is repeated first (a few seconds at most, errors ignored);
/// `HUBNESS_NO_UPDATE_CHECK=1` turns that off.
pub fn cached_newer(refresh: bool) -> Option<String> {
    let path = cache_file()?;
    let cached = std::fs::read_to_string(&path).ok().and_then(|s| {
        let (at, v) = s.trim().split_once(' ')?;
        Some((at.parse::<u64>().ok()?, v.to_string()))
    });
    let stale = cached.as_ref().is_none_or(|(at, _)| now().saturating_sub(*at) > CHECK_EVERY.as_secs());
    let disabled = std::env::var_os("HUBNESS_NO_UPDATE_CHECK").is_some_and(|v| !v.is_empty() && v != "0");
    let latest = if refresh && stale && !disabled {
        match latest_version(&releases_url(), Duration::from_secs(3)) {
            Ok(v) => {
                save_cache(&v);
                Some(v)
            }
            Err(_) => {
                // don't retry on every command while offline
                if let Some((_, v)) = &cached {
                    save_cache(v);
                }
                cached.map(|(_, v)| v)
            }
        }
    } else {
        cached.map(|(_, v)| v)
    };
    latest.filter(|v| compare(v, VERSION) == Ordering::Greater)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archive_names() {
        assert_eq!(archive_name("0.2.0", "aarch64-apple-darwin"), "hubness-0.2.0-aarch64-apple-darwin-full.tar.gz");
    }

    fn tar_gz(files: &[(&str, &[u8])]) -> Vec<u8> {
        let gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        let mut b = tar::Builder::new(gz);
        for (path, data) in files {
            let mut h = tar::Header::new_gnu();
            h.set_size(data.len() as u64);
            h.set_mode(0o755);
            h.set_cksum();
            b.append_data(&mut h, path, *data).unwrap();
        }
        b.into_inner().unwrap().finish().unwrap()
    }

    #[test]
    fn extracts_and_verifies_the_binary() {
        let archive = tar_gz(&[("hubness-9.9.9-x-full/README.md", b"readme"), ("hubness-9.9.9-x-full/hubness", b"#!/bin/sh\n")]);
        assert_eq!(extract(&archive).unwrap(), b"#!/bin/sh\n");
        assert!(extract(&tar_gz(&[("x/README.md", b"r")])).is_err());
        let sum: String = Sha256::digest(&archive).iter().map(|b| format!("{b:02x}")).collect();
        let sums = format!("{}  other.tar.gz\n{sum}  hubness.tar.gz\n", "1".repeat(64));
        assert!(verify(&archive, &sums, "hubness.tar.gz").is_ok());
        assert!(verify(&archive, &sums, "other.tar.gz").is_err(), "another file's line");
        assert!(verify(&archive, &sums, "missing.tar.gz").is_err());
        assert!(verify(&archive, &format!("{}  hubness.tar.gz\n", "0".repeat(64)), "hubness.tar.gz").is_err());
    }

    // made by test/fixtures/minisign.ts (a throwaway key, signed like `minisign -S`)
    const TEST_KEY: &str = "RWQpbcAkCRlpTgfrp5wjqI469o6A2SMDFE+q2nWJpJL24iqh37/QrLnL";
    const TEST_SIG: &str = "untrusted comment: signature from a test key\nRUQpbcAkCRlpTl7ZX9dacdfsAbm+iTf7oBrivqio1hfRlIEbQy+PWuMc/Xh/xJrvpSN9ULbDpkVjgS0haIN9DqZnM+BYDhEkEwI=\ntrusted comment: hubness test\nYSVIVC8ItDkrQxDL+iJX/gOTBdFByhbmQsifzqlk0euLjlnpSGKMFkq5nPGbffxMgTakQOKbeNMzwJI3oRKsDA==\n";

    #[test]
    fn checksums_are_trusted_only_with_a_release_signature() {
        let data = b"abc  hubness.tar.gz\n";
        let key = vec![TEST_KEY.to_string()];
        check_signature(data, TEST_SIG, &key).unwrap();
        assert!(check_signature(b"abd  hubness.tar.gz\n", TEST_SIG, &key).is_err(), "changed checksums");
        assert!(check_signature(data, &TEST_SIG.replace("hubness test", "hubness evil"), &key).is_err(), "changed trusted comment");
        assert!(check_signature(data, "not a signature", &key).is_err());
        assert!(check_signature(data, TEST_SIG, &[]).is_err(), "no key");
        let other = "RWQf6LRCGA9i53mlYecO4IzT51TGPpvWucNSCh1CBM0QTaLn73Y7GFO3";
        assert!(check_signature(data, TEST_SIG, &[other.to_string()]).is_err(), "another key");
        assert!(check_signature(data, TEST_SIG, &[other.to_string(), TEST_KEY.to_string()]).is_ok(), "any of the keys");
    }

    #[test]
    fn a_release_folder_needs_its_signature() {
        let dir = std::env::temp_dir().join(format!("hubness-signed-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let url = format!("file://{}", dir.display());
        let key = vec![TEST_KEY.to_string()];
        std::fs::write(dir.join("SHA256SUMS"), "abc  hubness.tar.gz\n").unwrap();
        let unsigned = signed_sums(&url, "9.9.9", &key).unwrap_err().to_string();
        assert!(unsigned.contains("has no signature"), "{unsigned}");
        std::fs::write(dir.join("SHA256SUMS.minisig"), TEST_SIG).unwrap();
        assert_eq!(signed_sums(&url, "9.9.9", &key).unwrap(), "abc  hubness.tar.gz\n");
        std::fs::write(dir.join("SHA256SUMS"), "abd  hubness.tar.gz\n").unwrap();
        assert!(signed_sums(&url, "9.9.9", &key).is_err(), "replaced checksums");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_download_is_bounded() {
        let dir = std::env::temp_dir().join(format!("hubness-fetch-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("VERSION"), "9.9.9\n").unwrap();
        let url = format!("file://{}/VERSION", dir.display());
        assert_eq!(fetch(&url, None, 6).unwrap(), b"9.9.9\n");
        let err = fetch(&url, None, 5).unwrap_err().to_string();
        assert!(err.contains("is larger than"), "{err}");
        // an endless file is not read to the end
        assert!(fetch("file:///dev/zero", None, 1024).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_hub_names_a_plain_version_to_follow() {
        // what a hub reports goes into a URL, a file name and the terminal
        for bad in ["0.5.0-x/../../y", "0.5.0-a?b", "0.5.0-\u{1b}[2J", "latest", ""] {
            let err = follow_hub(bad).unwrap_err().to_string();
            assert!(err.contains("the hub reports no release version"), "{bad:?}: {err}");
            assert!(!err.contains('\u{1b}'), "nothing of it is printed raw: {err:?}");
        }
    }

    #[test]
    fn the_built_in_release_keys_parse() {
        let keys = built_in_keys();
        assert!(!keys.is_empty(), "minisign.pub holds the release key");
        for k in keys {
            assert!(minisign_verify::PublicKey::from_base64(&k).is_ok(), "{k}");
        }
    }

    #[test]
    fn replaces_a_binary_only_when_the_new_one_runs() {
        let dir = std::env::temp_dir().join(format!("hubness-update-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("hubness");
        std::fs::write(&exe, "old").unwrap();
        assert!(install(&exe, b"#!/bin/sh\necho 'hubness 0.0.1 (full) x'\n", "9.9.9").is_err());
        assert!(install(&exe, b"#!/bin/sh\necho 'hubness 9.9.90 x'\n", "9.9.9").is_err(), "a longer version is another version");
        assert!(install(&exe, b"#!/bin/sh\necho 'hubness 9.9.9-rc.1 x'\n", "9.9.9").is_err());
        assert_eq!(std::fs::read_to_string(&exe).unwrap(), "old");
        assert!(!dir.join(".hubness.new").exists());
        let new = b"#!/bin/sh\necho 'hubness 9.9.9 (full) x'\n";
        install(&exe, new, "9.9.9").unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), new);
        let _ = std::fs::remove_dir_all(dir);
    }
}
