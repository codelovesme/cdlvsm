//! Release versions and the constraints dependencies put on them.
//!
//! A version is a release tag: `v2.14.5`, `2.14.5`, `v0.4.0-beta.2`. The
//! supported syntax is semver's core and pre-release, with an optional `v`:
//! `[v]MAJOR.MINOR.PATCH[-PRE]`, where each core part is ASCII digits
//! without a leading zero (`0` itself is fine) and `PRE` is one or more
//! dot-separated identifiers, each non-empty `[0-9A-Za-z-]`, a numeric one
//! again without a leading zero. Build metadata (`+…`), signs, spaces and
//! anything else are not versions. Parts compare numerically; a pre-release
//! sorts before its release, and pre-release identifiers compare as semver
//! does (numeric parts numerically and below others, others lexically).
//! Because every accepted spelling is canonical, two tags compare equal only
//! when they spell the same version (`v` aside), so `Ord` agrees with `Eq`.
//!
//! A constraint is a conjunction of comparisons, space- or comma-separated:
//! `>=2.12.1 <2.15.0`, `=0.5.0`, or nothing (any version).

use std::cmp::Ordering;
use std::fmt;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Vec<String>,
}

impl Version {
    pub fn parse(tag: &str) -> Option<Version> {
        let body = tag.strip_prefix('v').unwrap_or(tag);
        let (core, pre) = match body.split_once('-') {
            Some((core, pre)) => (core, Some(pre)),
            None => (body, None),
        };
        let mut parts = core.split('.');
        let major = numeric(parts.next()?)?;
        let minor = numeric(parts.next()?)?;
        let patch = numeric(parts.next()?)?;
        if parts.next().is_some() {
            return None;
        }
        let pre = match pre {
            Some(p) => p
                .split('.')
                .map(|id| {
                    let ok = !id.is_empty()
                        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                        && (!id.bytes().all(|b| b.is_ascii_digit()) || numeric(id).is_some());
                    ok.then(|| id.to_string())
                })
                .collect::<Option<Vec<_>>>()?,
            None => Vec::new(),
        };
        Some(Version {
            major,
            minor,
            patch,
            pre,
        })
    }
}

/// A numeric part: ASCII digits, no leading zero, fits in a u64.
fn numeric(s: &str) -> Option<u64> {
    let canonical =
        !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) && (s == "0" || !s.starts_with('0'));
    canonical.then(|| s.parse().ok()).flatten()
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (self.pre.is_empty(), other.pre.is_empty()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => {
                    for (a, b) in self.pre.iter().zip(&other.pre) {
                        let order = match (numeric(a), numeric(b)) {
                            (Some(x), Some(y)) => x.cmp(&y),
                            (Some(_), None) => Ordering::Less,
                            (None, Some(_)) => Ordering::Greater,
                            (None, None) => a.cmp(b),
                        };
                        if order != Ordering::Equal {
                            return order;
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    Ge,
    Gt,
    Le,
    Lt,
    Eq,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Bound {
    op: Op,
    version: Version,
    text: String,
}

/// A conjunction of version comparisons. Empty means any version.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Constraint {
    bounds: Vec<Bound>,
}

impl Constraint {
    pub fn any() -> Constraint {
        Constraint::default()
    }

    /// Parse one comparison token (`>=2.12.1`) into this constraint.
    pub fn push(&mut self, token: &str) -> Result<(), String> {
        let (op, rest) = if let Some(r) = token.strip_prefix(">=") {
            (Op::Ge, r)
        } else if let Some(r) = token.strip_prefix("<=") {
            (Op::Le, r)
        } else if let Some(r) = token.strip_prefix('>') {
            (Op::Gt, r)
        } else if let Some(r) = token.strip_prefix('<') {
            (Op::Lt, r)
        } else if let Some(r) = token.strip_prefix('=') {
            (Op::Eq, r)
        } else {
            return Err(format!("'{token}' is not a version comparison"));
        };
        let version = Version::parse(rest)
            .ok_or_else(|| format!("'{rest}' in '{token}' is not a version"))?;
        self.bounds.push(Bound {
            op,
            version,
            text: token.to_string(),
        });
        Ok(())
    }

    pub fn parse(text: &str) -> Result<Constraint, String> {
        let mut c = Constraint::any();
        for token in text.split([' ', ',']).filter(|t| !t.is_empty()) {
            c.push(token)?;
        }
        Ok(c)
    }

    /// The comparisons as written, `""` for any version (what `parse` reads).
    pub fn text(&self) -> String {
        let parts: Vec<&str> = self.bounds.iter().map(|b| b.text.as_str()).collect();
        parts.join(" ")
    }

    /// Whether release `tag` satisfies every comparison. A tag that is not a
    /// version satisfies only the empty constraint.
    pub fn matches(&self, tag: &str) -> bool {
        if self.bounds.is_empty() {
            return true;
        }
        let Some(v) = Version::parse(tag) else {
            return false;
        };
        self.bounds.iter().all(|b| match b.op {
            Op::Ge => v >= b.version,
            Op::Gt => v > b.version,
            Op::Le => v <= b.version,
            Op::Lt => v < b.version,
            Op::Eq => v == b.version,
        })
    }
}

impl fmt::Display for Constraint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.bounds.is_empty() {
            return f.write_str("any version");
        }
        let parts: Vec<&str> = self.bounds.iter().map(|b| b.text.as_str()).collect();
        f.write_str(&parts.join(" "))
    }
}

/// Order release tags: versions ascending, then non-version tags by text.
pub fn cmp_tags(a: &str, b: &str) -> Ordering {
    match (Version::parse(a), Version::parse(b)) {
        (Some(x), Some(y)) => x.cmp(&y),
        (Some(_), None) => Ordering::Greater,
        (None, Some(_)) => Ordering::Less,
        (None, None) => a.cmp(b),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_order_numerically_with_prereleases_first() {
        let mut tags = vec![
            "v2.14.5",
            "v2.9.0",
            "v2.16.0",
            "v0.4.0-beta.2",
            "v0.4.0",
            "v0.4.0-beta.10",
            "v0.4.0-rc.1",
        ];
        tags.sort_by(|a, b| cmp_tags(a, b));
        assert_eq!(
            tags,
            [
                "v0.4.0-beta.2",
                "v0.4.0-beta.10",
                "v0.4.0-rc.1",
                "v0.4.0",
                "v2.9.0",
                "v2.14.5",
                "v2.16.0"
            ]
        );
    }

    #[test]
    fn constraints_are_conjunctions() {
        let c = Constraint::parse(">=2.12.1 <2.15.0").unwrap();
        for ok in ["v2.12.1", "2.13.0", "v2.14.5"] {
            assert!(c.matches(ok), "{ok}");
        }
        for no in ["v2.12.0", "v2.15.0", "v2.16.0", "v3.0.0", "latest"] {
            assert!(!c.matches(no), "{no}");
        }
        assert!(Constraint::parse("=0.5.0").unwrap().matches("v0.5.0"));
        assert!(!Constraint::parse("=0.5.0").unwrap().matches("v0.5.1"));
        assert!(Constraint::parse(">0.5.0,<=0.6.0")
            .unwrap()
            .matches("v0.6.0"));
        assert!(Constraint::any().matches("anything"));
        // A pre-release is below its release, so `<0.6.0` admits 0.6.0-rc.1;
        // `>=0.5.0` does not admit 0.5.0-beta.1.
        assert!(Constraint::parse("<0.6.0").unwrap().matches("v0.6.0-rc.1"));
        assert!(!Constraint::parse(">=0.5.0")
            .unwrap()
            .matches("v0.5.0-beta.1"));
    }

    #[test]
    fn malformed_constraints_are_refused() {
        assert!(Constraint::parse("^2.12").is_err());
        assert!(Constraint::parse(">=two").is_err());
        assert!(Constraint::parse("~2.1.0").is_err());
        assert!(Version::parse("v2.14").is_none());
        assert!(Version::parse("v2.14.5.1").is_none());
    }

    #[test]
    fn only_canonical_spellings_are_versions() {
        for bad in [
            "v01.2.3",
            "1.02.3",
            "1.2.03",
            "1.2.3-",
            "1.2.3-beta..1",
            "1.2.3-.beta",
            "1.2.3-beta.",
            "1.2.3-beta.01",
            "1.2.3-00",
            "1.2.3-be ta",
            "1.2.3-beta_1",
            "1.2.3+build",
            "+1.2.3",
            "1..3",
            "1.2.",
            "v1.2.99999999999999999999",
        ] {
            assert!(Version::parse(bad).is_none(), "{bad}");
            assert!(Constraint::parse(&format!(">={bad}")).is_err(), "{bad}");
        }
        for good in [
            "0.0.0",
            "v10.20.30",
            "1.2.3-0",
            "1.2.3-0a",
            "1.2.3-x-y.10",
            "1.2.3-01a",
        ] {
            assert!(Version::parse(good).is_some(), "{good}");
        }
        // Ord agrees with Eq: equal order means the same version.
        let tags = [
            "1.2.3-1",
            "1.2.3-1a",
            "1.2.3-a",
            "1.2.3-a.1",
            "1.2.3",
            "v1.2.3",
        ];
        for a in tags {
            for b in tags {
                let (x, y) = (Version::parse(a).unwrap(), Version::parse(b).unwrap());
                assert_eq!(x.cmp(&y) == Ordering::Equal, x == y, "{a} {b}");
            }
        }
        assert!(Version::parse("1.2.3-2").unwrap() < Version::parse("1.2.3-10").unwrap());
        assert!(Version::parse("1.2.3-10").unwrap() < Version::parse("1.2.3-1a").unwrap());
    }
}
