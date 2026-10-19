//! Where each package comes from, and what its releases need when they do
//! not say so themselves.
//!
//! A `Source` is fixed per package name: its GitHub repository, the archive
//! name prefix, the version-pin variable and whether several versions of it
//! may be installed side by side. What a particular *release* requires is
//! per version, in the release's own `cdlvsm-package.info`; the `fallback`
//! here is the definition used for releases that predate that file.
//!
//! With `CDLVSM_LOCAL_RELEASES=<dir>` (see download.rs) a directory stands in
//! for GitHub, and `<dir>/packages/<name>.source` may define packages this
//! cdlvsm does not know — how isolated exercises and staged-but-unpublished
//! packages are installed without a release.

use std::fs;

use crate::download::local_releases;
use crate::manifest::{self, PackageInfo};

#[derive(Clone, Debug)]
pub struct Source {
    pub name: String,
    pub repo: String,
    pub asset_base: String,
    pub env_var: String,
    /// Several versions may be installed at once; dependents bound `exact`
    /// keep theirs while the active version moves. Runtimes like Code; never
    /// a service, which runs one instance per user.
    pub side_by_side: bool,
    /// `cdlvsm install <name>` takes `--runtime`/`--sdk` (Code's tiers).
    pub tiered: bool,
    fallback: Option<&'static str>,
}

impl Source {
    /// Package information for a release that carries none.
    pub fn fallback(&self) -> Option<PackageInfo> {
        self.fallback.map(|text| {
            manifest::parse(text).unwrap_or_else(|e| panic!("built-in {}: {e}", self.name))
        })
    }
}

fn builtin(name: &str) -> Option<Source> {
    let s = |repo: &str, asset: &str, env: &str, fallback| Source {
        name: name.to_string(),
        repo: repo.to_string(),
        asset_base: asset.to_string(),
        env_var: env.to_string(),
        side_by_side: false,
        tiered: false,
        fallback,
    };
    Some(match name {
        "code" => Source {
            side_by_side: true,
            tiered: true,
            ..s(
                "codelovesme/code",
                "code-sdk",
                "CDLVSM_CODE_VERSION",
                Some(include_str!("../packages/code.info")),
            )
        },
        "euglena" => s(
            "codelovesme/euglena-cli",
            "euglena",
            "CDLVSM_EUGLENA_VERSION",
            Some(include_str!("../packages/euglena.info")),
        ),
        "ide" => s(
            "codelovesme/ide",
            "ide",
            "CDLVSM_IDE_VERSION",
            Some(include_str!("../packages/ide.info")),
        ),
        "console" => s(
            "codelovesme/console",
            "console",
            "CDLVSM_CONSOLE_VERSION",
            Some(include_str!("../packages/console.info")),
        ),
        // `mike-desktop` is the earlier name of the same release.
        "mike" | "mike-desktop" => s(
            "codelovesme/mike-desktop",
            "mike-desktop",
            "CDLVSM_MIKE_DESKTOP_VERSION",
            Some(include_str!("../packages/mike.info")),
        ),
        // Released from the same repository and tag as Mike Desktop. Every
        // release of it carries its own package information.
        "mike-cli" => s(
            "codelovesme/mike-desktop",
            "mike-cli",
            "CDLVSM_MIKE_CLI_VERSION",
            None,
        ),
        "mike-service" => s(
            "codelovesme/mike-desktop",
            "mike-service",
            "CDLVSM_MIKE_SERVICE_VERSION",
            None,
        ),
        "todo" => s(
            "codelovesme/desktop-apps",
            "todo",
            "CDLVSM_TODO_VERSION",
            Some(include_str!("../packages/desktop-app.info")),
        ),
        "home" => s(
            "codelovesme/desktop-apps",
            "home",
            "CDLVSM_HOME_VERSION",
            Some(include_str!("../packages/desktop-app.info")),
        ),
        _ => return None,
    })
}

/// `<local releases>/packages/<name>.source`: `repo=`, `asset=`, `env=`,
/// `side-by-side=1`.
fn local(name: &str) -> Option<Source> {
    let dir = local_releases()?;
    let text = fs::read_to_string(dir.join("packages").join(format!("{name}.source"))).ok()?;
    let mut src = Source {
        name: name.to_string(),
        repo: format!("local/{name}"),
        asset_base: name.to_string(),
        env_var: format!("CDLVSM_{}_VERSION", name.to_uppercase().replace('-', "_")),
        side_by_side: false,
        tiered: false,
        fallback: None,
    };
    for line in text.lines() {
        match line.split_once('=') {
            Some(("repo", v)) => src.repo = v.trim().to_string(),
            Some(("asset", v)) => src.asset_base = v.trim().to_string(),
            Some(("env", v)) => src.env_var = v.trim().to_string(),
            Some(("side-by-side", v)) => src.side_by_side = v.trim() == "1",
            _ => {}
        }
    }
    Some(src)
}

/// The source for `name`: a built-in package, else one defined by the local
/// release directory. Built-ins win so a stray file cannot redirect `code`.
pub fn source(name: &str) -> Option<Source> {
    if !manifest::valid_name(name) || RESERVED.contains(&name) {
        return None;
    }
    builtin(name).or_else(|| local(name))
}

/// Built-in command names: never package names (see main.rs).
pub const RESERVED: &[&str] = &[
    "install",
    "uninstall",
    "upgrade",
    "update",
    "list",
    "help",
    "service",
    "autoremove",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_fallbacks_parse_and_keep_the_old_code_paths() {
        for name in [
            "code",
            "euglena",
            "ide",
            "console",
            "mike",
            "mike-desktop",
            "todo",
            "home",
        ] {
            let src = builtin(name).unwrap();
            src.fallback().unwrap();
        }
        let euglena = builtin("euglena").unwrap().fallback().unwrap();
        assert_eq!(euglena.requires[0].name, "code");
        assert!(euglena.requires[0].constraint.text().is_empty());
        let mike = builtin("mike").unwrap().fallback().unwrap();
        assert!(mike.requires[0].constraint.matches("v2.12.1"));
        assert!(!mike.requires[0].constraint.matches("v2.12.0"));
        assert!(builtin("code").unwrap().side_by_side);
        let cli = builtin("mike-cli").unwrap();
        assert_eq!(cli.repo, "codelovesme/mike-desktop");
        assert_eq!(cli.asset_base, "mike-cli");
        assert!(cli.fallback().is_none());
        assert!(!builtin("mike-service").unwrap().side_by_side);
        assert!(builtin("mike-service").unwrap().fallback().is_none());
        assert!(source("install").is_none() && source("../x").is_none());
    }
}
