//! Package information: what one release of a package needs.
//!
//! A release carries it as `cdlvsm-package.info` at the root of its archive.
//! Releases that predate the file get the definition cdlvsm keeps for the
//! package in `packages/<name>.info` (see catalog.rs) — the same format, so
//! the dependencies that used to be hard-coded install paths (euglena and
//! ide needing Code, Mike needing Code 2.12.1+) are declarations too.
//!
//! ```text
//! format=1
//! requires=code >=2.12.1 <2.15.0 pin=v2.14.5 bind=exact
//! feature.mike=mike-service >=0.5.0 <0.6.0 pin=v0.5.0
//! system=webkitgtk
//! service=mike-service
//! on-dependency-change=code code set {shim:code}
//! ```
//!
//! Kinds stay apart: `requires`/`feature.*` name cdlvsm packages (resolved
//! here); `system` names an operating-system capability (checked, and for
//! the few cdlvsm knows, installed through the distribution — never
//! resolved as a package); Code modules and Euglena genes are pinned inside
//! the release itself (`.code/lock.json`, the app's manifest) and are not
//! cdlvsm's business at all. Public metadata only: no credentials or
//! per-user configuration belong here.

use std::collections::BTreeMap;

use crate::version::Constraint;

pub const FORMAT: u32 = 1;
pub const FILE: &str = "cdlvsm-package.info";

/// How a dependent reaches its dependency.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bind {
    /// Through the dependency's active version (`<dep>/current`, its
    /// `cdlvsm-<dep>` shim). Moving the active version must keep satisfying
    /// the constraint.
    Active,
    /// To one exact installed version (`.cdlvsm-deps/<dep>` -> the version
    /// directory). Only for packages whose versions coexist side by side;
    /// the active version can move on without affecting this dependent.
    Exact,
}

impl Bind {
    pub fn as_str(self) -> &'static str {
        match self {
            Bind::Active => "active",
            Bind::Exact => "exact",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dep {
    pub name: String,
    pub constraint: Constraint,
    /// The release to install when no installed version satisfies the
    /// constraint — what the dependent was built and tested against.
    pub pin: Option<String>,
    /// Expected sha256 of the pinned release's archive.
    pub sha256: Option<String>,
    pub bind: Bind,
    /// `Some(feature)` for an optional dependency enabled with `--with`.
    pub feature: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PackageInfo {
    pub requires: Vec<Dep>,
    pub features: BTreeMap<String, Vec<Dep>>,
    pub system: Vec<String>,
    /// The launcher inside the release implementing the service contract
    /// (`install-unit`, `uninstall-unit`, `start`, `stop`, `restart`,
    /// `status`), for a package that is a per-user service.
    pub service: Option<String>,
    /// `(dependency, args)`: run `<this package> args` after this package is
    /// activated or that dependency's active version moves.
    pub on_dependency_change: Vec<(String, Vec<String>)>,
}

impl PackageInfo {
    /// The dependencies in force with `features` enabled, required first.
    pub fn deps(&self, features: &[String]) -> Vec<Dep> {
        let mut out = self.requires.clone();
        for f in features {
            if let Some(deps) = self.features.get(f) {
                out.extend(deps.iter().cloned());
            }
        }
        out
    }
}

fn parse_dep(value: &str, feature: Option<&str>) -> Result<Dep, String> {
    let mut tokens = value.split_whitespace();
    let name = tokens
        .next()
        .ok_or_else(|| "a dependency needs a package name".to_string())?;
    if !valid_name(name) {
        return Err(format!("'{name}' is not a package name"));
    }
    let mut dep = Dep {
        name: name.to_string(),
        constraint: Constraint::any(),
        pin: None,
        sha256: None,
        bind: Bind::Active,
        feature: feature.map(str::to_string),
    };
    for token in tokens {
        if let Some(pin) = token.strip_prefix("pin=") {
            dep.pin = Some(pin.to_string());
        } else if let Some(hash) = token.strip_prefix("sha256=") {
            if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(format!("'{hash}' is not a sha256"));
            }
            dep.sha256 = Some(hash.to_ascii_lowercase());
        } else if let Some(bind) = token.strip_prefix("bind=") {
            dep.bind = match bind {
                "active" => Bind::Active,
                "exact" => Bind::Exact,
                other => return Err(format!("unknown bind '{other}' (active or exact)")),
            };
        } else {
            dep.constraint.push(token)?;
        }
    }
    if let Some(pin) = &dep.pin {
        if !dep.constraint.matches(pin) {
            return Err(format!(
                "{name}: pin {pin} does not satisfy its own constraint {}",
                dep.constraint
            ));
        }
    }
    Ok(dep)
}

pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !name.starts_with('-')
}

/// Parse package information. Unknown keys are refused rather than ignored:
/// a dependency cdlvsm does not understand must not be silently dropped.
pub fn parse(text: &str) -> Result<PackageInfo, String> {
    let mut info = PackageInfo::default();
    let mut format = None;
    for (n, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let at = |e: String| format!("line {}: {e}", n + 1);
        let (key, value) = line
            .split_once('=')
            .ok_or_else(|| at(format!("expected key=value, got '{line}'")))?;
        let value = value.trim();
        match key.trim() {
            "format" => {
                let f: u32 = value
                    .parse()
                    .map_err(|_| at(format!("bad format '{value}'")))?;
                if f > FORMAT {
                    return Err(at(format!(
                        "package information format {f} needs a newer cdlvsm (this one reads {FORMAT}); run `cdlvsm update`"
                    )));
                }
                format = Some(f);
            }
            "requires" => info.requires.push(parse_dep(value, None).map_err(at)?),
            "system" => {
                for cap in value.split_whitespace() {
                    info.system.push(cap.to_string());
                }
            }
            "service" => {
                if value.is_empty() || value.contains('/') {
                    return Err(at(format!("bad service launcher '{value}'")));
                }
                info.service = Some(value.to_string());
            }
            "on-dependency-change" => {
                let mut words = value.split_whitespace().map(str::to_string);
                let dep = words
                    .next()
                    .ok_or_else(|| at("on-dependency-change needs a dependency".into()))?;
                info.on_dependency_change.push((dep, words.collect()));
            }
            key => match key.strip_prefix("feature.") {
                Some(feature) if valid_name(feature) => {
                    let dep = parse_dep(value, Some(feature)).map_err(at)?;
                    info.features
                        .entry(feature.to_string())
                        .or_default()
                        .push(dep);
                }
                _ => return Err(at(format!("unknown key '{key}'"))),
            },
        }
    }
    if format.is_none() {
        return Err("missing format=1".into());
    }
    let mut seen = std::collections::BTreeSet::new();
    for dep in info.requires.iter().chain(info.features.values().flatten()) {
        if !seen.insert((dep.feature.clone(), dep.name.clone())) {
            return Err(format!("{} is declared twice", dep.name));
        }
    }
    for (dep, _) in &info.on_dependency_change {
        if !info.requires.iter().any(|d| &d.name == dep) {
            return Err(format!(
                "on-dependency-change names {dep}, which is not a required dependency"
            ));
        }
    }
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_every_kind_of_declaration() {
        let info = parse(
            "# comment\nformat=1\nrequires=code >=2.12.1 <2.15.0 pin=v2.14.5 bind=exact\n\
             feature.mike=mike-service >=0.5.0 <0.6.0\nsystem=webkitgtk document-portal\n\
             service=mike-service\non-dependency-change=code code set {shim:code}\n",
        )
        .unwrap();
        assert_eq!(info.requires.len(), 1);
        let code = &info.requires[0];
        assert_eq!(code.name, "code");
        assert_eq!(code.pin.as_deref(), Some("v2.14.5"));
        assert_eq!(code.bind, Bind::Exact);
        assert!(code.constraint.matches("v2.14.5") && !code.constraint.matches("v2.16.0"));
        assert_eq!(info.features["mike"][0].feature.as_deref(), Some("mike"));
        assert_eq!(info.system, ["webkitgtk", "document-portal"]);
        assert_eq!(info.service.as_deref(), Some("mike-service"));
        assert_eq!(info.deps(&[]).len(), 1);
        assert_eq!(info.deps(&["mike".into()]).len(), 2);
        assert_eq!(
            info.on_dependency_change,
            [(
                "code".to_string(),
                vec!["code".into(), "set".into(), "{shim:code}".into()]
            )]
        );
    }

    #[test]
    fn refuses_what_it_cannot_honour() {
        for (text, needle) in [
            ("requires=code\n", "missing format"),
            ("format=2\n", "newer cdlvsm"),
            ("format=1\nrecommends=code\n", "unknown key"),
            (
                "format=1\nrequires=code ^2.12\n",
                "not a version comparison",
            ),
            (
                "format=1\nrequires=code <2.15.0 pin=v2.16.0\n",
                "does not satisfy",
            ),
            ("format=1\nrequires=code bind=loose\n", "unknown bind"),
            ("format=1\nrequires=Code\n", "not a package name"),
            (
                "format=1\nrequires=code\nrequires=code >=1.0.0\n",
                "declared twice",
            ),
            ("format=1\nrequires=code sha256=abc\n", "not a sha256"),
            ("format=1\non-dependency-change=code x\n", "not a required"),
        ] {
            let e = parse(text).unwrap_err();
            assert!(e.contains(needle), "{text:?}: {e}");
        }
    }
}
