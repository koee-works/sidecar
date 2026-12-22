//! Sidecar versions: `v1.2.3`, `v1.2.3-rc1`, and what `git describe` calls a build between
//! releases (`v1.2.3-4-gabc1234`).

use std::cmp::Ordering;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    numbers: (u32, u32, u32),
    /// `rc1` in `v1.2.3-rc1`.
    pre: Option<String>,
    /// Commits after the tag, for a build between releases.
    ahead: u32,
}

impl Version {
    pub fn parse(s: &str) -> Option<Version> {
        let s = s.trim().strip_prefix('v')?;
        let s = s.strip_suffix("-dirty").unwrap_or(s);
        let (numbers, mut rest) = match s.split_once('-') {
            Some((n, r)) => (n, Some(r)),
            None => (s, None),
        };
        let mut parts = numbers.split('.');
        let mut next = || -> Option<u32> {
            let p = parts.next()?;
            if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            p.parse().ok()
        };
        let numbers = (next()?, next()?, next()?);
        if parts.next().is_some() {
            return None;
        }
        let mut ahead = 0;
        if let Some(r) = rest {
            if let Some((before, commits)) = describe_suffix(r) {
                ahead = commits;
                rest = before;
            }
        }
        let pre = match rest {
            None => None,
            Some(p)
                if !p.is_empty() && p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.') =>
            {
                Some(p.to_owned())
            }
            Some(_) => return None,
        };
        Some(Version {
            numbers,
            pre,
            ahead,
        })
    }

    /// A published version meant for everyone: no `-rc1`, no commits on top.
    pub fn is_release(&self) -> bool {
        self.pre.is_none() && self.ahead == 0
    }
}

/// Splits `rc1-4-gabc1234` into (`rc1`, 4) and `4-gabc1234` into (none, 4).
fn describe_suffix(s: &str) -> Option<(Option<&str>, u32)> {
    let (head, hash) = s.rsplit_once("-g")?;
    if hash.len() < 4 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    match head.rsplit_once('-') {
        Some((before, n)) => Some((Some(before), n.parse().ok()?)),
        None => Some((None, head.parse().ok()?)),
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        self.numbers
            .cmp(&other.numbers)
            .then_with(|| match (&self.pre, &other.pre) {
                (None, None) => Ordering::Equal,
                (None, Some(_)) => Ordering::Greater,
                (Some(_), None) => Ordering::Less,
                (Some(a), Some(b)) => a.cmp(b),
            })
            .then_with(|| self.ahead.cmp(&other.ahead))
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Is `candidate` newer than what's installed? An installed version that can't be read (an
/// image built by hand) counts as older than every release.
pub fn is_newer(candidate: &str, installed: &str) -> bool {
    match (Version::parse(candidate), Version::parse(installed)) {
        (Some(c), Some(i)) => c > i,
        (Some(_), None) => true,
        (None, _) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orders_versions() {
        let sorted = [
            "v0.4.0",
            // What the released v0.4.1 image calls itself.
            "v0.4.0-4-g132f368",
            "v0.4.1",
            "v0.5.0-rc1",
            "v0.5.0-rc1-2-gabcdef0",
            "v0.5.0",
            "v0.10.0",
            "v1.0.0",
        ];
        for pair in sorted.windows(2) {
            assert!(is_newer(pair[1], pair[0]), "{pair:?}");
            assert!(!is_newer(pair[0], pair[1]), "{pair:?}");
        }
        assert!(!is_newer("v0.4.1", "v0.4.1"));
        assert!(is_newer("v0.1.0", "dev"));
        assert!(is_newer("v0.1.0", "a604bc1"));
    }

    #[test]
    fn refuses_nonsense() {
        for s in [
            "",
            "v1",
            "v1.2",
            "1.2.3",
            "v1.2.3.4",
            "v1.2.x",
            "v1.2.3-",
            "v1.2.3-a/b",
            "v+1.2.3",
        ] {
            assert_eq!(Version::parse(s), None, "{s}");
        }
    }

    #[test]
    fn tells_releases_from_the_rest() {
        assert!(Version::parse("v1.2.3").unwrap().is_release());
        assert!(!Version::parse("v1.2.3-rc1").unwrap().is_release());
        assert!(!Version::parse("v1.2.3-4-gabc1234").unwrap().is_release());
    }
}
