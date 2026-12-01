//! Semantic versions of hubness releases (`hubness update`, `GET /api/system/version`).

use std::cmp::Ordering;

/// A semantic version: `1.2.3` or `1.2.3-rc.1` (build metadata ignored).
#[derive(Debug, PartialEq, Eq)]
pub struct Version {
    pub core: [u64; 3],
    pub pre: Vec<String>,
}

/// The first release whose `SHA256SUMS` is signed (`SHA256SUMS.minisig`, RELEASING.md): from it
/// on a release without a valid signature is never installed; older ones have none
/// (`hubness update` can't install them, `install.sh --version` checks only their checksum).
/// The same number is `FIRST_SIGNED` in `install.sh`.
pub const FIRST_SIGNED: &str = "0.5.0";

/// Is `version` a release that carries a signature (`FIRST_SIGNED` or newer)?
pub fn is_signed_release(version: &str) -> bool {
    Version::parse(version).is_some() && compare(version, FIRST_SIGNED) != Ordering::Less
}

impl Version {
    /// Strict: digits in the core, `[0-9A-Za-z-]` identifiers in the pre-release and the build
    /// part — a version comes from other machines (a hub, a release folder) and goes into
    /// URLs, file names and the terminal.
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim();
        let s = s.strip_prefix('v').unwrap_or(s);
        let ident = |p: &str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
        let (s, build) = match s.split_once('+') {
            Some((s, b)) => (s, Some(b)),
            None => (s, None),
        };
        if build.is_some_and(|b| !b.split('.').all(ident)) {
            return None;
        }
        let (core, pre) = match s.split_once('-') {
            Some((c, p)) => (c, p.split('.').map(String::from).collect()),
            None => (s, vec![]),
        };
        if !pre.iter().all(|p| ident(p)) {
            return None;
        }
        let number = |p: &str| if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) { p.parse::<u64>().ok() } else { None };
        let mut parts = core.split('.').map(number);
        let v = [parts.next()??, parts.next()??, parts.next()??];
        if parts.next().is_some() {
            return None;
        }
        Some(Self { core: v, pre })
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        self.core.cmp(&other.core).then_with(|| match (self.pre.is_empty(), other.pre.is_empty()) {
            (true, true) => Ordering::Equal,
            (true, false) => Ordering::Greater,
            (false, true) => Ordering::Less,
            (false, false) => {
                for (a, b) in self.pre.iter().zip(&other.pre) {
                    let o = match (a.parse::<u64>(), b.parse::<u64>()) {
                        (Ok(x), Ok(y)) => x.cmp(&y),
                        (Ok(_), Err(_)) => Ordering::Less,
                        (Err(_), Ok(_)) => Ordering::Greater,
                        _ => a.cmp(b),
                    };
                    if o != Ordering::Equal {
                        return o;
                    }
                }
                self.pre.len().cmp(&other.pre.len())
            }
        })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// `a` against `b`; an unparsable version counts as the oldest.
pub fn compare(a: &str, b: &str) -> Ordering {
    match (Version::parse(a), Version::parse(b)) {
        (Some(x), Some(y)) => x.cmp(&y),
        (Some(_), None) => Ordering::Greater,
        (None, Some(_)) => Ordering::Less,
        (None, None) => Ordering::Equal,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_like_semver() {
        assert_eq!(compare("0.2.0", "0.1.9"), Ordering::Greater);
        assert_eq!(compare("0.10.0", "0.9.0"), Ordering::Greater);
        assert_eq!(compare("v1.0.0", "1.0.0"), Ordering::Equal);
        assert_eq!(compare("1.0.0-rc.1", "1.0.0"), Ordering::Less);
        assert_eq!(compare("1.0.0-rc.2", "1.0.0-rc.10"), Ordering::Less);
        assert_eq!(compare("1.0.0-alpha", "1.0.0-alpha.1"), Ordering::Less);
        assert_eq!(compare("1.0.0-beta", "1.0.0-alpha.1"), Ordering::Greater);
        assert!(Version::parse("1.2").is_none());
        assert!(Version::parse("1.2.3.4").is_none());
        assert!(Version::parse("latest").is_none());
    }

    #[test]
    fn a_version_is_only_digits_and_plain_identifiers() {
        for ok in ["0.5.0", "v0.5.0", " 1.2.3\n", "1.0.0-rc.1", "1.0.0-alpha-2.x", "1.0.0+build.7", "1.0.0-rc.1+sha-abc"] {
            assert!(Version::parse(ok).is_some(), "{ok}");
        }
        // what a hub or a release folder could put into a URL, a file name or the terminal
        for bad in [
            "0.5.0-x/../../y",
            "0.5.0-a?x=1",
            "0.5.0-a#b",
            "0.5.0-\u{1b}[31m",
            "0.5.0-a b",
            "0.5.0-",
            "0.5.0-a..b",
            "0.5.0+",
            "0.5.0+a/b",
            "+0.5.0",
            "0.+5.0",
            "0.5.0\u{1b}",
            "vv0.5.0",
            "0.5.-1",
        ] {
            assert!(Version::parse(bad).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn releases_are_signed_from_the_first_signed_one_on() {
        assert!(Version::parse(FIRST_SIGNED).is_some());
        assert!(is_signed_release(FIRST_SIGNED) && is_signed_release("99.0.0"));
        assert!(!is_signed_release("0.4.9") && !is_signed_release("nonsense"));
        assert!(!is_signed_release(&format!("{FIRST_SIGNED}-rc.1")), "a pre-release of it came before");
    }
}
