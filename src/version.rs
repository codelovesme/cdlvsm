//! Release versions and the constraints dependencies put on them.
//!
//! A version is a release tag: `v2.14.5`, `2.14.5`, `v0.4.0-beta.2`. Three
//! numeric parts, compared numerically; a pre-release (`-…`) sorts before
//! its release, and pre-release identifiers compare as semver does (numeric
//! parts numerically, others lexically).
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
        let major = parts.next()?.parse().ok()?;
        let minor = parts.next()?.parse().ok()?;
        let patch = parts.next()?.parse().ok()?;
        if parts.next().is_some() {
            return None;
        }
        let pre = match pre {
            Some("") => return None,
            Some(p) => p.split('.').map(str::to_string).collect(),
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
                        let order = match (a.parse::<u64>(), b.parse::<u64>()) {
                            (Ok(x), Ok(y)) => x.cmp(&y),
                            (Ok(_), Err(_)) => Ordering::Less,
                            (Err(_), Ok(_)) => Ordering::Greater,
                            (Err(_), Err(_)) => a.cmp(b),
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
}
