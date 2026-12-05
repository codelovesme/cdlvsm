//! What is installed, how, and why.
//!
//! Per package (`packages/<pkg>/.cdlvsm`, key=value): how it was requested
//! (repo, asset base, pin variable, tier label, `--link`, desktop entry) —
//! the settings `upgrade` reuses — plus, since dependencies, whether the
//! owner asked for it (`reason=explicit`) or cdlvsm brought it in for
//! another package (`reason=auto`), its enabled optional features, whether
//! its user service is registered, and which side-by-side versions cdlvsm
//! installed only for exact-bound dependents (`auto_versions`). A file from
//! an older cdlvsm has none of these and reads as explicit: nothing the
//! owner may have chosen is ever treated as an orphan.
//!
//! Per installed version (`packages/<pkg>/<tag>/.cdlvsm-resolution`): each
//! dependency of that version and the version it was resolved to. Who needs a
//! package is derived from these records of every *active* version — there is
//! no separate index to drift out of step. A version installed before this
//! record existed is read through its package information instead.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::catalog;
use crate::error::{fail, CdlvsmError, Result};
use crate::manifest::{self, Bind, PackageInfo};
use crate::paths;
use crate::version::{cmp_tags, Constraint};

#[derive(Clone, Debug)]
pub struct InstallMeta {
    pub pkg: String,
    pub repo: String,
    pub asset_base: String,
    pub env_var: String,
    pub label: Option<String>,
    pub link: bool,
    pub desktop: bool,
    pub explicit: bool,
    pub features: Vec<String>,
    pub service: bool,
    pub auto_versions: Vec<String>,
}

impl InstallMeta {
    /// Settings for a package cdlvsm knows but has no record of.
    pub fn defaults(src: &catalog::Source) -> InstallMeta {
        InstallMeta {
            pkg: src.name.clone(),
            repo: src.repo.clone(),
            asset_base: src.asset_base.clone(),
            env_var: src.env_var.clone(),
            label: if src.tiered { Some("sdk".into()) } else { None },
            link: false,
            desktop: true,
            explicit: true,
            features: Vec::new(),
            service: true,
            auto_versions: Vec::new(),
        }
    }
}

fn list(v: &str) -> Vec<String> {
    v.split(',')
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// Read `.cdlvsm` for `pkg`. `Ok(None)` when absent or unusable (an install
/// by an older cdlvsm); `Err` only on a genuinely unreadable file.
pub fn read_meta(pkg: &str) -> Result<Option<InstallMeta>> {
    let path = paths::metadata_path(pkg);
    let body = match fs::read_to_string(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return fail(format!(
                "could not read install metadata {}: {e}",
                path.display()
            ))
        }
    };
    let mut meta: Option<InstallMeta> = None;
    for line in body.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue; // tolerate malformed lines
        };
        if key == "pkg" {
            meta = Some(InstallMeta {
                pkg: value.to_string(),
                repo: String::new(),
                asset_base: String::new(),
                env_var: String::new(),
                label: None,
                link: false,
                desktop: true,
                explicit: true,
                features: Vec::new(),
                service: true,
                auto_versions: Vec::new(),
            });
            continue;
        }
        let Some(m) = meta.as_mut() else { continue };
        match key {
            "repo" => m.repo = value.to_string(),
            "asset_base" => m.asset_base = value.to_string(),
            "env_var" => m.env_var = value.to_string(),
            "label" if !value.is_empty() => m.label = Some(value.to_string()),
            "link" => m.link = value == "1",
            "desktop" => m.desktop = value != "0",
            "reason" => m.explicit = value != "auto",
            "features" => m.features = list(value),
            "service" => m.service = value != "0",
            "auto_versions" => m.auto_versions = list(value),
            _ => {} // unknown keys are ignored (forward compatibility)
        }
    }
    match meta {
        Some(m) if !m.pkg.is_empty() && !m.repo.is_empty() && !m.asset_base.is_empty() => {
            Ok(Some(m))
        }
        _ => Ok(None), // present but unusable — treat as absent
    }
}

pub fn write_meta(meta: &InstallMeta) -> Result<()> {
    let mut body = format!(
        "pkg={}\nrepo={}\nasset_base={}\nenv_var={}\nlabel={}\n",
        meta.pkg,
        meta.repo,
        meta.asset_base,
        meta.env_var,
        meta.label.as_deref().unwrap_or("")
    );
    body.push_str(&format!("link={}\n", meta.link as u8));
    body.push_str(&format!("desktop={}\n", meta.desktop as u8));
    body.push_str(&format!(
        "reason={}\n",
        if meta.explicit { "explicit" } else { "auto" }
    ));
    body.push_str(&format!("features={}\n", meta.features.join(",")));
    body.push_str(&format!("service={}\n", meta.service as u8));
    body.push_str(&format!("auto_versions={}\n", meta.auto_versions.join(",")));
    write_atomic(&paths::metadata_path(&meta.pkg), &body)
}

/// Write through a temporary file and rename, so a reader (or a crash)
/// sees the old file or the new one, never half of one.
pub fn write_atomic(path: &Path, body: &str) -> Result<()> {
    let tmp = path.with_file_name(format!(
        ".{}.tmp-{}",
        path.file_name().unwrap_or_default().to_string_lossy(),
        std::process::id()
    ));
    fs::write(&tmp, body).map_err(|e| CdlvsmError(format!("write {}: {e}", tmp.display())))?;
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        CdlvsmError(format!("write {}: {e}", path.display()))
    })
}

/// One dependency of one installed (or planned) package version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edge {
    pub from: String,
    /// The version of `from` that has this dependency.
    pub from_tag: String,
    pub to: String,
    pub constraint: Constraint,
    pub bind: Bind,
    /// The version it resolved to; for an exact binding, the one it uses.
    pub resolved: String,
    pub feature: Option<String>,
}

impl Edge {
    pub fn describe(&self) -> String {
        match &self.feature {
            Some(f) => format!(
                "{} (feature {f}) requires {} {}",
                self.from, self.to, self.constraint
            ),
            None => format!("{} requires {} {}", self.from, self.to, self.constraint),
        }
    }
}

pub const RESOLUTION: &str = ".cdlvsm-resolution";
pub const DEPS_DIR: &str = ".cdlvsm-deps";

pub fn resolution_text(edges: &[Edge]) -> String {
    let mut body = String::from(
        "# Written by cdlvsm: this version's dependencies as resolved at install.\n\
         # dep=<package>|<bind>|<resolved version>|<feature>|<constraint>\n",
    );
    for e in edges {
        body.push_str(&format!(
            "dep={}|{}|{}|{}|{}\n",
            e.to,
            e.bind.as_str(),
            e.resolved,
            e.feature.as_deref().unwrap_or(""),
            e.constraint.text()
        ));
    }
    body
}

fn parse_resolution(from: &str, from_tag: &str, text: &str) -> Vec<Edge> {
    let mut edges = Vec::new();
    for line in text.lines() {
        let Some(rest) = line.strip_prefix("dep=") else {
            continue;
        };
        let f: Vec<&str> = rest.splitn(5, '|').collect();
        if f.len() != 5 {
            continue;
        }
        let Ok(constraint) = Constraint::parse(f[4]) else {
            continue;
        };
        edges.push(Edge {
            from: from.to_string(),
            from_tag: from_tag.to_string(),
            to: f[0].to_string(),
            bind: if f[1] == "exact" {
                Bind::Exact
            } else {
                Bind::Active
            },
            resolved: f[2].to_string(),
            feature: (!f[3].is_empty()).then(|| f[3].to_string()),
            constraint,
        });
    }
    edges
}

/// The package information of an installed version: its own file, else the
/// built-in definition for releases that predate it, else nothing needed.
pub fn info_of(pkg: &str, dir: &Path) -> Result<PackageInfo> {
    match fs::read_to_string(dir.join(manifest::FILE)) {
        Ok(text) => manifest::parse(&text).map_err(|e| {
            CdlvsmError(format!(
                "{pkg}: {}: {e}",
                dir.join(manifest::FILE).display()
            ))
        }),
        Err(_) => Ok(catalog::source(pkg)
            .and_then(|s| s.fallback())
            .unwrap_or_default()),
    }
}

/// Installed versions of `pkg`: version directories holding its binary.
pub fn versions(pkg: &str) -> Vec<String> {
    let mut out: Vec<String> = fs::read_dir(paths::package_dir(pkg))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| !n.starts_with('.') && n != "current")
        .filter(|n| {
            paths::package_dir(pkg)
                .join(n)
                .join(paths::exe(pkg))
                .exists()
        })
        .collect();
    out.sort_by(|a, b| cmp_tags(a, b));
    out
}

pub fn active(pkg: &str) -> Option<String> {
    let tag = crate::link::read(&paths::current_link(pkg)).ok()?;
    let tag = tag.to_string_lossy().into_owned();
    paths::package_dir(pkg)
        .join(&tag)
        .join(paths::exe(pkg))
        .exists()
        .then_some(tag)
}

/// Packages with a package directory, sorted.
pub fn installed_names() -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(paths::packages_root())
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| !n.starts_with('.'))
        .collect();
    names.sort();
    names
}

/// The dependencies of `pkg`'s active version.
pub fn edges_of(pkg: &str) -> Vec<Edge> {
    match active(pkg) {
        Some(tag) => edges_of_version(pkg, &tag),
        None => Vec::new(),
    }
}

/// The dependencies of one installed version of `pkg`: its resolution
/// record, else (installed before records existed) what its information
/// says, bound to whatever is active now.
pub fn edges_of_version(pkg: &str, tag: &str) -> Vec<Edge> {
    let dir = paths::package_dir(pkg).join(tag);
    if !dir.is_dir() {
        return Vec::new();
    }
    if let Ok(text) = fs::read_to_string(dir.join(RESOLUTION)) {
        return parse_resolution(pkg, tag, &text);
    }
    // Recorded features belong to the active version.
    let features = if active(pkg).as_deref() == Some(tag) {
        read_meta(pkg)
            .ok()
            .flatten()
            .map(|m| m.features)
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let info = info_of(pkg, &dir).unwrap_or_default();
    info.deps(&features)
        .into_iter()
        .map(|d| Edge {
            from: pkg.to_string(),
            from_tag: tag.to_string(),
            resolved: active(&d.name).unwrap_or_default(),
            to: d.name,
            constraint: d.constraint,
            bind: d.bind,
            feature: d.feature,
        })
        .collect()
}

/// Every dependency of every *live* installed version: the active version of
/// each installed package, and — transitively — each inactive version an
/// exact binding of a live version reaches (a runtime kept beside a newer
/// active one, with its own dependencies). Versions nothing live reaches
/// (old ones kept from earlier upgrades, freed side-by-side versions) need
/// nothing. Nodes are (package, version), so each edge keeps its owner.
///
/// Packages in `without` count as already removed (what `uninstall` asks
/// about). Each node is expanded once, and only nodes with a version
/// directory have edges, so the walk is bounded by the installed versions;
/// no edge from a live node is ever left out.
pub fn live_edges(without: &[String]) -> Vec<Edge> {
    let mut seen: BTreeSet<(String, String)> = installed_names()
        .into_iter()
        .filter(|n| !without.contains(n))
        .filter_map(|n| active(&n).map(|t| (n, t)))
        .collect();
    let mut queue: Vec<(String, String)> = seen.iter().cloned().collect();
    let mut edges = Vec::new();
    while let Some((pkg, tag)) = queue.pop() {
        for e in edges_of_version(&pkg, &tag) {
            let node = (e.to.clone(), e.resolved.clone());
            if e.bind == Bind::Exact && !without.contains(&e.to) && seen.insert(node.clone()) {
                queue.push(node);
            }
            edges.push(e);
        }
    }
    edges.sort_by(|a, b| (&a.from, &a.from_tag, &a.to).cmp(&(&b.from, &b.from_tag, &b.to)));
    edges
}

/// Every live installed version's dependency on `pkg` (see `live_edges`),
/// from other packages.
pub fn dependents(pkg: &str) -> Vec<Edge> {
    dependents_without(pkg, &[])
}

/// `dependents`, with the packages in `without` counted as removed.
pub fn dependents_without(pkg: &str, without: &[String]) -> Vec<Edge> {
    live_edges(without)
        .into_iter()
        .filter(|e| e.to == pkg && e.from != pkg)
        .collect()
}

/// Where a dependent's binding to `to` points.
pub fn binding_target(to: &str, bind: Bind, tag: &str) -> PathBuf {
    match bind {
        Bind::Active => paths::current_link(to),
        Bind::Exact => paths::package_dir(to).join(tag),
    }
}
