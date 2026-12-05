//! Installing, upgrading and removing packages, with their dependencies.
//!
//! Every changing command runs under one lock on the prefix
//! (`packages/.lock`), so concurrent invocations take turns and each plans
//! against what the previous one left. A command then:
//!
//! 1. plans (resolve.rs): every release it needs is downloaded into
//!    `packages/.staging/`, checked against its published or pinned sha256
//!    and unpacked, and every constraint checked — before anything installed
//!    changes;
//! 2. checks shims it would write are its own and the operating-system
//!    capabilities the new packages declare (installing the few it knows,
//!    as before — the one side effect cdlvsm cannot take back);
//! 3. activates the packages in dependency order, the requested one last:
//!    each version directory appears by rename, `current` and shims move by
//!    rename, metadata is written whole. A failure stops there: packages
//!    already activated are complete installs that nothing yet relies on,
//!    and the requested package keeps its previous version.
//!
//! An interrupted run leaves at most a staging directory and a
//! `.cdlvsm-old-<tag>` beside a version being replaced; the next run, once
//! it holds the lock, removes the first and restores or drops the second.
//!
//! Dispatch (main.rs) never consults any of this: it execs
//! `packages/<pkg>/current/<pkg>`.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::catalog::{self, Source};
use crate::download::{
    extract, fetch_asset, find_stage, latest_release, list_assets, local_releases, make_executable,
    need, need_sha256, platform_name, platforms_in, sha256_file,
};
use crate::error::{fail, CdlvsmError, Result};
use crate::link;
use crate::manifest::{self, Bind, PackageInfo};
use crate::paths;
use crate::resolve::{self, Action, Plan, Request, Step, World};
use crate::service;
use crate::state::{self, Edge, InstallMeta};

pub struct InstallOpts {
    pub tier: Tier,
    pub link: bool,
    /// An app gets an entry in the desktop's launcher (see desktop.rs).
    pub desktop: bool,
    /// Optional features to enable (`--with`).
    pub features: Vec<String>,
    /// Register a service package's user unit (`--no-service` turns it off).
    pub service: bool,
    /// Plan and stage, print the plan, change nothing (`--dry-run`).
    pub dry_run: bool,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Tier {
    Sdk,
    Runtime,
}

impl Tier {
    fn as_str(self) -> &'static str {
        match self {
            Tier::Sdk => "sdk",
            Tier::Runtime => "runtime",
        }
    }
}

// --- the lock and recovery ---------------------------------------------------

pub struct Lock(#[allow(dead_code)] fs::File);

pub fn lock() -> Result<Lock> {
    let root = paths::packages_root();
    fs::create_dir_all(&root).map_err(|e| CdlvsmError(format!("mkdir {}: {e}", root.display())))?;
    let path = root.join(".lock");
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .map_err(|e| CdlvsmError(format!("open {}: {e}", path.display())))?;
    match file.try_lock() {
        Ok(()) => {}
        Err(fs::TryLockError::WouldBlock) => {
            eprintln!("Waiting for another cdlvsm install/upgrade/uninstall to finish...");
            file.lock()
                .map_err(|e| CdlvsmError(format!("lock {}: {e}", path.display())))?;
        }
        Err(fs::TryLockError::Error(e)) => {
            return fail(format!("lock {}: {e}", path.display()));
        }
    }
    recover();
    Ok(Lock(file))
}

/// Clean up after a run that did not finish (it cannot still be running: we
/// hold the lock).
fn recover() {
    for entry in fs::read_dir(paths::bin_dir())
        .into_iter()
        .flatten()
        .flatten()
    {
        // Only a half-swapped shim of ours: a pointer into the packages.
        let name = entry.file_name().to_string_lossy().into_owned();
        let ours = link::points_into(&entry.path(), &paths::packages_root());
        if name.starts_with('.') && name.contains(".tmp-") && ours {
            let _ = fs::remove_file(entry.path());
        }
    }
    let root = paths::packages_root();
    let staging = root.join(".staging");
    if fs::read_dir(&staging)
        .map(|mut d| d.next().is_some())
        .unwrap_or(false)
    {
        eprintln!("note: removing downloads left by an interrupted cdlvsm run");
    }
    rm_rf(&staging);
    for pkg in state::installed_names() {
        let dir = paths::package_dir(&pkg);
        for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if let Some(tag) = name.strip_prefix(".cdlvsm-old-") {
                let version = dir.join(tag);
                if version.exists() {
                    rm_rf(&entry.path());
                } else if fs::rename(entry.path(), &version).is_ok() {
                    eprintln!("note: restored {pkg} {tag}, which an interrupted run was replacing");
                }
            } else if name.starts_with(".current.tmp-") || name.starts_with("..cdlvsm.tmp-") {
                rm_rf(&entry.path());
            }
        }
    }
}

// --- the real world: the prefix, and releases staged from GitHub ------------

/// How the requested package's release is chosen and recorded.
struct RootSettings {
    name: String,
    asset_base: String,
    label: Option<String>,
    link: bool,
    desktop: bool,
    features: Vec<String>,
    service: bool,
}

struct Staged {
    tree: PathBuf,
    /// The archive's base name had the requested tier in it.
    tiered: bool,
}

struct Real {
    root: RootSettings,
    staging: PathBuf,
    staged: BTreeMap<(String, String), Staged>,
}

impl Real {
    fn new(root: RootSettings) -> Result<Real> {
        let staging = paths::packages_root()
            .join(".staging")
            .join(std::process::id().to_string());
        rm_rf(&staging);
        fs::create_dir_all(&staging)
            .map_err(|e| CdlvsmError(format!("mkdir {}: {e}", staging.display())))?;
        Ok(Real {
            root,
            staging,
            staged: BTreeMap::new(),
        })
    }

    fn asset_settings(&self, src: &Source) -> (String, Option<String>) {
        if src.name == self.root.name {
            return (self.root.asset_base.clone(), self.root.label.clone());
        }
        match state::read_meta(&src.name).ok().flatten() {
            Some(m) => (m.asset_base, m.label),
            None => {
                let d = InstallMeta::defaults(src);
                (d.asset_base, d.label)
            }
        }
    }
}

impl Drop for Real {
    fn drop(&mut self) {
        rm_rf(&self.staging);
    }
}

impl World for Real {
    fn source(&self, name: &str) -> Option<Source> {
        catalog::source(name)
    }
    fn active(&self, name: &str) -> Option<String> {
        state::active(name)
    }
    fn versions(&self, name: &str) -> Vec<String> {
        state::versions(name)
    }
    fn edges_of(&self, name: &str) -> Vec<Edge> {
        state::edges_of(name)
    }
    fn dependents(&self, name: &str) -> Vec<Edge> {
        state::dependents(name)
    }
    fn features_of(&self, name: &str) -> Vec<String> {
        state::read_meta(name)
            .ok()
            .flatten()
            .map(|m| m.features)
            .unwrap_or_default()
    }
    fn env_pin(&self, src: &Source) -> Option<String> {
        std::env::var(&src.env_var).ok().filter(|v| !v.is_empty())
    }
    fn latest(&mut self, src: &Source) -> Result<String> {
        eprintln!("Fetching latest release info for {}...", src.name);
        latest_release(&src.repo)
    }
    fn installed_info(&self, name: &str, tag: &str) -> Result<PackageInfo> {
        state::info_of(name, &paths::package_dir(name).join(tag))
    }

    fn stage(&mut self, src: &Source, tag: &str, pinned: Option<&str>) -> Result<PackageInfo> {
        let (asset_base, label) = self.asset_settings(src);
        let platform = platform_name()?;
        let (asset, tiered, published) =
            resolve_asset(&src.repo, &src.name, &asset_base, tag, &platform)?;
        if !tiered {
            if let Some(l) = &label {
                eprintln!(
                    "note: {} {tag} has no separate '{l}' build; using the single {} release asset.",
                    src.name, src.name
                );
            }
        }
        let work = self.staging.join(format!("{}-{tag}", src.name));
        rm_rf(&work);
        fs::create_dir_all(&work)
            .map_err(|e| CdlvsmError(format!("mkdir {}: {e}", work.display())))?;
        let tarball = work.join(&asset);
        let from = fetch_asset(&src.repo, tag, &asset, &tarball).map_err(|e| {
            CdlvsmError(format!("{} {tag}: {}; nothing was changed", src.name, e.0))
        })?;
        let actual = sha256_file(&tarball)?;
        for (what, expected) in [("published", published.as_deref()), ("pinned", pinned)] {
            if let Some(expected) = expected {
                if actual != expected {
                    return fail(format!(
                        "{asset} does not match its {what} sha256 (expected {expected}, got {actual}); \
                         nothing was changed. Source: {from}"
                    ));
                }
            }
        }
        if published.is_none() && pinned.is_none() {
            eprintln!("note: {asset} has no published sha256; its integrity was not verified");
        }
        let unpacked = work.join("unpacked");
        fs::create_dir_all(&unpacked)
            .map_err(|e| CdlvsmError(format!("mkdir {}: {e}", unpacked.display())))?;
        extract(&tarball, &unpacked)?;
        let tree = find_stage(&unpacked, asset.trim_end_matches(".tar.gz"), &src.name)
            .or_else(|_| find_stage(&unpacked, asset.trim_end_matches(".tar.gz"), &asset_base))?;
        let bin = tree.join(paths::exe(&src.name));
        if !bin.exists() {
            return fail(format!(
                "unexpected archive layout — no '{}' binary in {}",
                src.name,
                tree.display()
            ));
        }
        // Don't trust the tarball to preserve the exec bit — exec() fails without it.
        make_executable(&bin)?;
        let info = match fs::read_to_string(tree.join(manifest::FILE)) {
            Ok(text) => manifest::parse(&text)
                .map_err(|e| CdlvsmError(format!("{} {tag}: {}: {e}", src.name, manifest::FILE)))?,
            Err(_) => match src.fallback() {
                Some(info) => info,
                None => {
                    return fail(format!(
                        "{} {tag} carries no {} (required for this package); nothing was changed",
                        src.name,
                        manifest::FILE
                    ))
                }
            },
        };
        if let Some(l) = &info.service {
            if !tree.join(l).is_file() {
                return fail(format!(
                    "{} {tag} declares service launcher '{l}' but does not ship it",
                    src.name
                ));
            }
        }
        self.staged
            .insert((src.name.clone(), tag.to_string()), Staged { tree, tiered });
        Ok(info)
    }
}

fn conventional_asset(pkg: &str, asset_base: &str, tag: &str, platform: &str) -> (String, bool) {
    let single_code = pkg == "code"
        && crate::version::Version::parse(tag)
            .is_some_and(|v| v >= crate::version::Version::parse("0.5.0").unwrap());
    let base = if single_code { pkg } else { asset_base };
    (format!("{base}-{tag}-{platform}.tar.gz"), !single_code)
}

/// Pick the release asset to download, with its published sha256.
///
/// Upstream asset naming isn't frozen: `code` shipped per-tier tarballs
/// (`code-sdk-…`, `code-runtime-…`) through v0.4.1 and a single untiered
/// `code-…` tarball from v0.5.0 on. So rather than trusting one constructed
/// name, ask the release what it actually carries and take the first candidate
/// it offers — tier-specific name first, then the plain `<pkg>` name.
fn resolve_asset(
    repo: &str,
    pkg: &str,
    asset_base: &str,
    tag: &str,
    platform: &str,
) -> Result<(String, bool, Option<String>)> {
    let preferred = format!("{asset_base}-{tag}-{platform}.tar.gz");
    let plain = format!("{pkg}-{tag}-{platform}.tar.gz");

    // No listing (offline, rate-limited, private repo): assume the
    // conventional name and let the download report the real failure.
    let Some(assets) = list_assets(repo, tag) else {
        let (asset, tiered) = conventional_asset(pkg, asset_base, tag, platform);
        return Ok((asset, tiered, None));
    };
    if let Some(a) = assets.iter().find(|a| a.name == preferred) {
        return Ok((preferred, true, a.sha256.clone()));
    }
    if let Some(a) = assets.iter().find(|a| a.name == plain) {
        return Ok((plain, false, a.sha256.clone()));
    }
    // Built, but not for this machine: say that, not which file is missing.
    let mut built = platforms_in(&assets, asset_base, tag);
    built.extend(platforms_in(&assets, pkg, tag));
    built.sort();
    built.dedup();
    if !built.is_empty() {
        return fail(format!(
            "{pkg} {tag} is not built for {platform} (built for: {}); nothing was changed",
            built.join(", ")
        ));
    }
    let also = if plain == preferred {
        String::new()
    } else {
        format!(" or '{plain}'")
    };
    let names: Vec<&str> = assets.iter().map(|a| a.name.as_str()).collect();
    if names.is_empty() {
        return fail(format!(
            "release {tag} of {repo} has no assets (is {tag} released?); nothing was changed"
        ));
    }
    fail(format!(
        "release {tag} of {repo} has no asset named '{preferred}'{also}; nothing was changed.\n\
         Available assets: {}",
        names.join(", ")
    ))
}

fn check_platform(repo: &str) -> Result<()> {
    need("tar")?;
    need_sha256()?;
    platform_name().map_err(|e| {
        CdlvsmError(format!(
            "{}.\nBuild from source instead — see https://github.com/{repo}#building-from-source",
            e.0
        ))
    })?;
    if local_releases().is_some() {
        return Ok(());
    }
    need("curl")
}

/// A release tag: a non-empty version pin from `env_var`, else the latest.
fn resolve_tag(env_var: &str, repo: &str) -> Result<String> {
    match std::env::var(env_var) {
        Ok(v) if !v.is_empty() => Ok(v),
        _ => {
            eprintln!("Fetching latest release info...");
            latest_release(repo)
        }
    }
}

// --- install / upgrade --------------------------------------------------------

pub fn install(name: &str, opts: &InstallOpts) -> Result<()> {
    let Some(src) = catalog::source(name) else {
        return fail(format!("unknown package '{name}'"));
    };
    check_platform(&src.repo)?;
    let _lock = lock()?;
    let tag = resolve_tag(&src.env_var, &src.repo)?;
    let root = RootSettings {
        name: name.to_string(),
        asset_base: if src.tiered {
            format!("{name}-{}", opts.tier.as_str())
        } else {
            src.asset_base.clone()
        },
        label: src.tiered.then(|| opts.tier.as_str().to_string()),
        link: opts.link,
        desktop: opts.desktop,
        features: opts.features.clone(),
        service: opts.service,
    };
    run_plan(&src, root, &tag, "Installed", opts.dry_run)
}

pub fn upgrade(name: &str) -> Result<()> {
    let _lock = lock()?;
    upgrade_locked(name)
}

/// Upgrade one package to its latest (or version-pin env var) release,
/// reusing the recorded install settings from `.cdlvsm`. If the resolved tag
/// equals the currently active version, the package is skipped with an
/// "already up to date" note — no download.
fn upgrade_locked(name: &str) -> Result<()> {
    if !paths::package_dir(name).exists() {
        if catalog::source(name).is_some() {
            return fail(format!(
                "'{name}' is not installed — run `cdlvsm install {name}` first."
            ));
        }
        return fail(format!("unknown package '{name}'"));
    }
    let meta = match state::read_meta(name)? {
        Some(m) => m,
        None => match catalog::source(name) {
            Some(src) => {
                eprintln!(
                    "warning: no install metadata for '{name}' (installed by an older cdlvsm); \
                     assuming default settings"
                );
                InstallMeta::defaults(&src)
            }
            None => {
                return fail(format!(
                    "no install metadata for '{name}' — cannot determine how to upgrade"
                ))
            }
        },
    };
    // A recorded source wins over the catalog for where releases come from,
    // so an install keeps upgrading from where it was installed.
    let src = match catalog::source(name) {
        Some(mut s) => {
            s.repo = meta.repo.clone();
            s.env_var = meta.env_var.clone();
            s
        }
        None => return fail(format!("unknown package '{name}'")),
    };
    check_platform(&src.repo)?;
    let tag = resolve_tag(&meta.env_var, &meta.repo)?;
    if let Some(cur) = state::active(name) {
        if cur == tag {
            println!("{name} is already up to date ({tag})");
            // An app installed before cdlvsm made launcher entries gets one.
            if meta.desktop {
                if let Ok(Some(place)) =
                    crate::desktop::register(name, &paths::package_dir(name).join(&cur))
                {
                    println!("In the applications menu: {}", place.display());
                }
            }
            return Ok(());
        }
    }
    let root = RootSettings {
        name: name.to_string(),
        asset_base: meta.asset_base.clone(),
        label: meta.label.clone(),
        link: meta.link,
        desktop: meta.desktop,
        features: meta.features.clone(),
        service: meta.service,
    };
    run_plan(&src, root, &tag, "Upgraded", false)
}

/// Upgrade every installed package, dependents before what they depend on.
/// Per-package errors are reported and skipped; the command fails (exit 1)
/// if any package failed.
pub fn upgrade_all() -> Result<()> {
    let _lock = lock()?;
    let names = state::installed_names();
    if names.is_empty() {
        println!("No cdlvsm-managed packages installed.");
        return Ok(());
    }
    let world = Inspect;
    let mut failed = 0;
    for name in resolve::dependents_first(&world, &names) {
        if let Err(e) = upgrade_locked(&name) {
            eprintln!("error: {name}: {}", e.0);
            failed += 1;
        }
    }
    if failed > 0 {
        return fail(format!("{failed} package(s) failed to upgrade"));
    }
    Ok(())
}

/// The installed state alone, for ordering.
struct Inspect;
impl World for Inspect {
    fn source(&self, name: &str) -> Option<Source> {
        catalog::source(name)
    }
    fn active(&self, name: &str) -> Option<String> {
        state::active(name)
    }
    fn versions(&self, name: &str) -> Vec<String> {
        state::versions(name)
    }
    fn edges_of(&self, name: &str) -> Vec<Edge> {
        state::edges_of(name)
    }
    fn dependents(&self, name: &str) -> Vec<Edge> {
        state::dependents(name)
    }
    fn features_of(&self, _: &str) -> Vec<String> {
        Vec::new()
    }
    fn env_pin(&self, _: &Source) -> Option<String> {
        None
    }
    fn latest(&mut self, src: &Source) -> Result<String> {
        fail(format!("{}: not available while inspecting", src.name))
    }
    fn stage(&mut self, src: &Source, _: &str, _: Option<&str>) -> Result<PackageInfo> {
        fail(format!("{}: not available while inspecting", src.name))
    }
    fn installed_info(&self, name: &str, tag: &str) -> Result<PackageInfo> {
        state::info_of(name, &paths::package_dir(name).join(tag))
    }
}

fn run_plan(src: &Source, root: RootSettings, tag: &str, verb: &str, dry_run: bool) -> Result<()> {
    let features = root.features.clone();
    let mut world = Real::new(root)?;
    let plan = resolve::plan(
        &mut world,
        &Request {
            name: src.name.clone(),
            tag: tag.to_string(),
            features,
        },
    )?;
    let lines = plan.describe();
    if dry_run || plan.steps.len() > 1 || lines.len() > plan.steps.len() {
        eprintln!("Plan:");
        for l in &lines {
            eprintln!("  {l}");
        }
        for (cap, who) in plan.system() {
            eprintln!("  system {cap} (for {})", who.join(", "));
        }
    }
    if dry_run {
        eprintln!("Dry run: nothing was changed.");
        return Ok(());
    }
    apply(&plan, &world, verb)
}

/// The shim cdlvsm writes for `pkg` at `shim` is its own, or absent.
fn shim_is_ours(shim: &Path, pkg: &str) -> bool {
    if fs::symlink_metadata(shim).is_err() {
        return true;
    }
    link::points_into(shim, &paths::package_dir(pkg))
}

fn shims_for(step: &Step, with_bare: bool) -> Vec<PathBuf> {
    let bin = paths::bin_dir();
    let mut out = vec![bin.join(link::shim_name(&format!("cdlvsm-{}", step.name)))];
    if with_bare {
        out.push(bin.join(link::shim_name(&step.name)));
    }
    out
}

fn step_link(step: &Step, root: &RootSettings) -> bool {
    if step.root {
        root.link
    } else {
        state::read_meta(&step.name)
            .ok()
            .flatten()
            .is_some_and(|m| m.link)
    }
}

fn apply(plan: &Plan, world: &Real, verb: &str) -> Result<()> {
    // Nothing activates unless every shim is ours to write.
    for step in plan.steps.iter().filter(|s| s.moves_active()) {
        for shim in shims_for(step, step_link(step, &world.root)) {
            if !shim_is_ours(&shim, &step.name) {
                return fail(format!(
                    "{} exists and was not created by cdlvsm; not replacing it. \
                     Nothing was changed.{}",
                    shim.display(),
                    if shim.file_name() == Some(link::shim_name(&step.name).as_ref()) {
                        " Install without --link to keep it."
                    } else {
                        ""
                    }
                ));
            }
        }
    }
    let system = plan.system();
    if !system.is_empty() {
        ensure_system(&system)?;
    }

    let mut done: Vec<String> = Vec::new();
    let mut moved: Vec<String> = Vec::new();
    let mut problems: Vec<String> = Vec::new();
    for step in &plan.steps {
        match activate(step, plan, world, verb) {
            Ok(problem) => problems.extend(problem),
            Err(e) => {
                let root = plan.steps.last().map(|s| s.name.as_str()).unwrap_or("");
                let kept = match state::active(root) {
                    Some(t) if step.name != root => format!("; {root} stays at {t}."),
                    None => format!("; {root} was not installed."),
                    Some(_) => String::new(),
                };
                return fail(format!(
                    "{}\nActivating {} {} failed. {}{kept}",
                    e.0,
                    step.name,
                    step.tag,
                    if done.is_empty() {
                        "Nothing was activated".to_string()
                    } else {
                        format!("Already activated (complete, kept): {}", done.join(", "))
                    },
                ));
            }
        }
        done.push(format!("{} {}", step.name, step.tag));
        if step.moves_active() {
            moved.push(step.name.clone());
        }
    }
    run_dependency_hooks(&moved)?;
    // Installed and active, but a service step after that did not work:
    // say so, and fail, without pretending the installation did not happen.
    if !problems.is_empty() {
        return fail(problems.join("\n"));
    }
    Ok(())
}

/// Activate one planned step. `Ok(Some(problem))`: the package is active,
/// but registering or restarting its service failed.
fn activate(step: &Step, plan: &Plan, world: &Real, verb: &str) -> Result<Option<String>> {
    let name = step.name.as_str();
    let pkg_dir = paths::package_dir(name);
    fs::create_dir_all(&pkg_dir)
        .map_err(|e| CdlvsmError(format!("mkdir {}: {e}", pkg_dir.display())))?;
    let dest = pkg_dir.join(&step.tag);
    let edges: Vec<Edge> = plan
        .edges
        .iter()
        .filter(|e| e.from == name && e.from_tag == step.tag)
        .cloned()
        .collect();

    // A running service is restarted onto the new version afterwards.
    let was_running = step.info.service.is_some()
        && matches!(step.action, Action::Reinstall | Action::Switch { .. })
        && state::active(name).is_some_and(|t| {
            let dir = pkg_dir.join(t);
            state::info_of(name, &dir)
                .ok()
                .and_then(|i| service::launcher(&dir, &i))
                .is_some_and(|l| service::running(&l))
        });

    let staged = world.staged.get(&(name.to_string(), step.tag.clone()));
    let tree = match (step.staged, staged) {
        (true, Some(s)) => s.tree.clone(),
        (true, None) => return fail(format!("{name} {} was not staged", step.tag)),
        (false, _) => dest.clone(),
    };
    write_bindings(&tree, &edges)?;
    if step.staged {
        // The version directory appears whole, by rename.
        let old = pkg_dir.join(format!(".cdlvsm-old-{}", step.tag));
        rm_rf(&old);
        let replacing = dest.exists();
        if replacing {
            fs::rename(&dest, &old)
                .map_err(|e| CdlvsmError(format!("move {} aside: {e}", dest.display())))?;
        }
        if let Err(e) = fs::rename(&tree, &dest) {
            if replacing {
                let _ = fs::rename(&old, &dest);
            }
            return fail(format!(
                "move {name} {} into {}: {e}",
                step.tag,
                pkg_dir.display()
            ));
        }
        rm_rf(&old);
    }

    let mut meta = match state::read_meta(name)? {
        Some(m) => m,
        None => {
            let src = catalog::source(name)
                .ok_or_else(|| CdlvsmError(format!("unknown package '{name}'")))?;
            let mut d = InstallMeta::defaults(&src);
            // Brought in for another package: no menu entry, and an orphan
            // once nothing needs it — unless it was already here.
            d.explicit = step.root || state::active(name).is_some();
            d.desktop = step.root && world.root.desktop;
            d
        }
    };
    if step.root {
        let r = &world.root;
        let src = catalog::source(name)
            .ok_or_else(|| CdlvsmError(format!("unknown package '{name}'")))?;
        meta.repo = if verb == "Upgraded" {
            meta.repo
        } else {
            src.repo.clone()
        };
        meta.env_var = if verb == "Upgraded" {
            meta.env_var
        } else {
            src.env_var.clone()
        };
        meta.asset_base = r.asset_base.clone();
        meta.label = r.label.clone();
        meta.link = r.link;
        meta.desktop = r.desktop;
        meta.features = step.features.clone();
        meta.service = r.service;
        if verb != "Upgraded" {
            meta.explicit = true;
        }
    }

    if !step.moves_active() {
        if !meta.auto_versions.contains(&step.tag) {
            meta.auto_versions.push(step.tag.clone());
        }
        state::write_meta(&meta)?;
        eprintln!(
            "Installed {name} {} beside the active {} (for {})",
            step.tag,
            state::active(name).unwrap_or_default(),
            dependents_of_version(plan, name, &step.tag).join(", ")
        );
        return Ok(None);
    }

    make_executable(&dest.join(paths::exe(name)))?;
    // Repoint `current` -> <tag>, by rename.
    let tmp = pkg_dir.join(format!(".current.tmp-{}", std::process::id()));
    rm_rf(&tmp);
    symlink(Path::new(&step.tag), &tmp)?;
    fs::rename(&tmp, paths::current_link(name))
        .map_err(|e| CdlvsmError(format!("activate {name} {}: {e}", step.tag)))?;
    // Version cdlvsm brought in beside another and that is now the active one.
    meta.auto_versions.retain(|v| v != &step.tag);

    // Shims. cdlvsm-<pkg> always; bare `<pkg>` only with --link. For `code`
    // this opt-in avoids colliding with VS Code's own `code` CLI on Linux.
    let bin = paths::bin_dir();
    fs::create_dir_all(&bin).map_err(|e| CdlvsmError(format!("mkdir {}: {e}", bin.display())))?;
    for shim in shims_for(step, meta.link) {
        swap_shim(name, &step.tag, &shim)?;
    }
    // Record how this package was *requested*, not how the asset lookup fell
    // back this time, so `upgrade` keeps asking for the same tier.
    state::write_meta(&meta)?;

    let launcher_entry = if meta.desktop {
        match crate::desktop::register(name, &dest) {
            Ok(place) => place,
            Err(e) => {
                eprintln!(
                    "note: {name} could not be added to the applications menu: {}",
                    e.0
                );
                None
            }
        }
    } else {
        None
    };
    // A terminal that runs programs: terminal apps now open in it.
    if crate::desktop::runs_programs(name, &dest) {
        crate::desktop::refresh_terminal_apps(name);
    }

    let tiered = world
        .staged
        .get(&(name.to_string(), step.tag.clone()))
        .map(|s| s.tiered)
        .unwrap_or(true);
    let label = if tiered { meta.label.clone() } else { None };
    let label = label.map(|l| format!(" ({l})")).unwrap_or_default();
    eprintln!();
    match &step.action {
        Action::Switch { from } if step.root && verb == "Upgraded" => {
            eprintln!("Upgraded {name}{label} {from} -> {}", step.tag)
        }
        Action::Switch { from } if !step.root => eprintln!(
            "Upgraded {name}{label} {from} -> {} (for {})",
            step.tag,
            dependents_of_version(plan, name, &step.tag).join(", ")
        ),
        _ => eprintln!("Installed {name}{label} {} -> {}", step.tag, dest.display()),
    }
    eprintln!(
        "Shim: {}",
        bin.join(link::shim_name(&format!("cdlvsm-{name}")))
            .display()
    );
    if meta.link {
        eprintln!("Linked: {}", bin.join(link::shim_name(name)).display());
    }
    if let Some(place) = launcher_entry {
        eprintln!("In the applications menu: {}", place.display());
    }
    if step.root {
        path_hint(&bin);
    }

    if let Some(launcher) = service::launcher(&dest, &step.info) {
        if meta.service {
            if let Err(e) = service::register(name, &launcher, was_running) {
                return Ok(Some(e.0));
            }
        } else {
            eprintln!("note: {name}'s user service was not registered (--no-service).");
        }
    }
    Ok(None)
}

fn dependents_of_version(plan: &Plan, name: &str, tag: &str) -> Vec<String> {
    let mut who: Vec<String> = plan
        .edges
        .iter()
        .filter(|e| e.to == name && e.resolved == tag)
        .map(|e| e.from.clone())
        .collect();
    who.dedup();
    who
}

/// `.cdlvsm-deps/<dep>` in a version directory: the dependency it was
/// resolved to (the active one, or an exact version), plus the record.
fn write_bindings(dir: &Path, edges: &[Edge]) -> Result<()> {
    let deps = dir.join(state::DEPS_DIR);
    rm_rf(&deps);
    if !edges.is_empty() {
        fs::create_dir_all(&deps)
            .map_err(|e| CdlvsmError(format!("mkdir {}: {e}", deps.display())))?;
        for e in edges {
            symlink(
                &state::binding_target(&e.to, e.bind, &e.resolved),
                &deps.join(&e.to),
            )?;
        }
    }
    state::write_atomic(&dir.join(state::RESOLUTION), &state::resolution_text(edges))
}

/// `on-dependency-change` declarations of installed packages whose
/// dependency's active version just moved, or that were just activated.
fn run_dependency_hooks(moved: &[String]) -> Result<()> {
    for pkg in state::installed_names() {
        let Some(tag) = state::active(&pkg) else {
            continue;
        };
        let Ok(info) = state::info_of(&pkg, &paths::package_dir(&pkg).join(&tag)) else {
            continue;
        };
        for (dep, args) in &info.on_dependency_change {
            if !(moved.contains(&pkg) || moved.contains(dep)) || state::active(dep).is_none() {
                continue;
            }
            let bin = paths::dispatch_target(&pkg);
            let args: Vec<String> = args
                .iter()
                .map(
                    |a| match a.strip_prefix("{shim:").and_then(|r| r.strip_suffix('}')) {
                        Some(d) => paths::bin_dir()
                            .join(format!("cdlvsm-{d}"))
                            .display()
                            .to_string(),
                        None => a.clone(),
                    },
                )
                .collect();
            let status = Command::new(&bin).args(&args).status().map_err(|e| {
                CdlvsmError(format!(
                    "failed to run '{} {}': {e}",
                    bin.display(),
                    args.join(" ")
                ))
            })?;
            if !status.success() {
                return fail(format!("'{} {}' failed", bin.display(), args.join(" ")));
            }
            // The one hook cdlvsm ships (euglena pointing at the code shim).
            if args.first().map(String::as_str) == Some("code")
                && args.get(1).map(String::as_str) == Some("set")
            {
                eprintln!("Configured {pkg} to use {}", args[2..].join(" "));
            } else {
                eprintln!("Ran {pkg} {} after {dep} changed", args.join(" "));
            }
        }
    }
    Ok(())
}

// --- operating-system capabilities ------------------------------------------

/// What the new packages declare under `system=`. Only these are known; an
/// unknown capability is refused rather than assumed present.
fn ensure_system(caps: &[(String, Vec<String>)]) -> Result<()> {
    let has = |c: &str| caps.iter().find(|(cap, _)| cap == c);
    for (cap, who) in caps {
        if !matches!(cap.as_str(), "webkitgtk" | "document-portal" | "python3") {
            return fail(format!(
                "{} needs the system capability '{cap}', which this cdlvsm does not know how to \
                 check; nothing was changed (try `cdlvsm update`)",
                who.join(", ")
            ));
        }
    }
    if let Some((_, who)) = has("python3") {
        if !Path::new("/usr/bin/python3").exists() {
            return fail(format!(
                "{} needs Python 3 (/usr/bin/python3); install it with your distribution's \
                 package manager. Nothing was changed.",
                who.join(", ")
            ));
        }
    }
    let portal = has("document-portal");
    if let Some((_, who)) = has("webkitgtk").or(portal) {
        ensure_webkit(&who[0], portal.is_some())?;
    }
    Ok(())
}

/// WebKitGTK for a window app (and, for Mike, the document portal), from
/// apt on Debian and Ubuntu — the two families these windows support.
fn ensure_webkit(pkg: &str, portal: bool) -> Result<()> {
    let app = if pkg == "mike" { "Mike" } else { pkg };
    if webkit_available() && (!portal || portal_available()) {
        return Ok(());
    }
    let mut packages = vec!["python3-gi", "gir1.2-webkit2-4.1"];
    if portal {
        packages.extend(["xdg-desktop-portal", "xdg-desktop-portal-gtk"]);
    }
    if std::env::var("CDLVSM_NO_SYSTEM_INSTALL").as_deref() == Ok("1") {
        return fail(format!(
            "{app} needs {}, which are not installed (CDLVSM_NO_SYSTEM_INSTALL=1: not installing them). Nothing was changed.",
            packages.join(", ")
        ));
    }
    let release = fs::read_to_string("/etc/os-release").unwrap_or_default();
    let supported = release.lines().any(|line| {
        line == "ID=debian"
            || line == "ID=ubuntu"
            || line.starts_with("ID_LIKE=") && line.contains("debian")
    });
    if !supported {
        return fail(format!("{app}'s WebKitGTK window currently supports Debian and Ubuntu desktops. Install python3-gi and gir1.2-webkit2-4.1 for another distribution."));
    }
    need("apt-get")?;
    let root = Command::new("id")
        .arg("-u")
        .output()
        .map(|output| output.status.success() && output.stdout == b"0\n")
        .unwrap_or(false);
    eprintln!(
        "{app} needs WebKitGTK; installing {}...",
        packages.join(" and ")
    );
    let refreshed = if root {
        Command::new("apt-get").args(["update", "-q"]).status()
    } else {
        Command::new("sudo")
            .args(["apt-get", "update", "-q"])
            .status()
    };
    if !matches!(refreshed, Ok(done) if done.success()) {
        return fail(format!("{app} could not refresh Debian/Ubuntu packages for WebKitGTK. Check apt access, then retry `cdlvsm install {pkg}`."));
    }
    let status = if root {
        Command::new("apt-get")
            .args(["install", "-y", "--no-install-recommends"])
            .args(&packages)
            .status()
    } else {
        Command::new("sudo")
            .arg("apt-get")
            .args(["install", "-y", "--no-install-recommends"])
            .args(&packages)
            .status()
    };
    match status {
        Ok(done) if done.success() && webkit_available() && (!portal || portal_available()) => Ok(()),
        _ => fail(format!("{app} could not install WebKitGTK. On Debian or Ubuntu, install {}, then retry `cdlvsm install {pkg}`.", packages.join(", "))),
    }
}

fn webkit_available() -> bool {
    Command::new("/usr/bin/python3")
        .args(["-c", "import gi; gi.require_version('Gtk', '3.0'); gi.require_version('WebKit2', '4.1'); from gi.repository import Gtk, WebKit2"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

fn portal_available() -> bool {
    ["xdg-desktop-portal", "xdg-desktop-portal-gtk"]
        .into_iter()
        .all(|package| {
            Command::new("dpkg-query")
                .args(["-W", "-f=${Status}", package])
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .output()
                .is_ok_and(|result| {
                    result.status.success() && result.stdout == b"install ok installed"
                })
        })
}

// --- uninstall / autoremove ---------------------------------------------------

/// Remove packages. Refused, with nothing removed, while a package outside
/// the set still needs one of them; several names remove a set together,
/// dependents first.
pub fn uninstall(names: &[String]) -> Result<()> {
    let _lock = lock()?;
    for name in names {
        if !paths::package_dir(name).exists() {
            return fail(format!("'{name}' is not installed via cdlvsm."));
        }
    }
    let mut blocked = Vec::new();
    for name in names {
        // Versions only the removed packages kept alive need nothing.
        for e in state::dependents_without(name, names) {
            if !names.contains(&e.from) {
                blocked.push(e);
            }
        }
    }
    if !blocked.is_empty() {
        let mut msg = String::from("cannot uninstall: still needed by installed packages:");
        for e in &blocked {
            msg.push_str(&format!(
                "\n  - {} (uses {} {})",
                e.describe(),
                e.to,
                e.resolved
            ));
        }
        let mut all: Vec<String> = blocked.iter().map(|e| e.from.clone()).collect();
        all.sort();
        all.dedup();
        all.extend(names.iter().cloned());
        msg.push_str(&format!(
            "\nNothing was removed. Uninstall those first, or together: cdlvsm uninstall {}",
            all.join(" ")
        ));
        return fail(msg);
    }
    let mut done: Vec<String> = Vec::new();
    for name in resolve::dependents_first(&Inspect, names) {
        if let Err(e) = remove_package(&name) {
            return Err(partial(e, &done));
        }
        done.push(name);
    }
    report_orphans();
    Ok(())
}

/// A removal that failed after others completed: those stay removed (each
/// on its own is complete; nothing else is rolled back).
fn partial(e: crate::error::CdlvsmError, done: &[String]) -> crate::error::CdlvsmError {
    if done.is_empty() {
        return e;
    }
    crate::error::CdlvsmError(format!(
        "{}
Already uninstalled before this failure: {}.",
        e.0,
        done.join(", ")
    ))
}

/// Remove one package. A failure stopping its service or removing its unit
/// leaves it fully installed (files, `current`, shims) for a retry.
fn remove_package(name: &str) -> Result<()> {
    let pkg_dir = paths::package_dir(name);
    if let Some(tag) = state::active(name) {
        let dir = pkg_dir.join(&tag);
        if let Some(launcher) = state::info_of(name, &dir)
            .ok()
            .and_then(|i| service::launcher(&dir, &i))
        {
            service::unregister(name, &launcher)?;
            eprintln!(
                "note: {name}'s own configuration and state (e.g. ~/.config/{name}, ~/.local/state/{name}) are kept."
            );
        }
    }

    // Only remove a shim that is a symlink whose target resolves back inside
    // this package's own directory — never a same-named binary cdlvsm didn't
    // create (e.g. VS Code's real `code`). This is the single most important
    // safety property of the tool.
    let bin = paths::bin_dir();
    for shim in [format!("cdlvsm-{name}"), name.to_string()] {
        let candidate = bin.join(link::shim_name(&shim));
        if fs::symlink_metadata(&candidate).is_ok() && shim_is_ours(&candidate, name) {
            let _ = fs::remove_file(&candidate);
        }
    }

    crate::desktop::unregister(name);
    let was_runner = crate::desktop::runs_programs(name, &paths::active_dir(name));
    rm_rf(&pkg_dir);
    // It opened terminal apps: they go back to the desktop's own terminal.
    if was_runner {
        crate::desktop::refresh_terminal_apps(name);
    }
    println!("Uninstalled {name}.");
    Ok(())
}

/// Packages cdlvsm installed for others that nothing needs any more, and
/// side-by-side versions no exact binding uses.
fn orphans() -> (Vec<String>, Vec<(String, String)>) {
    let mut pkgs = Vec::new();
    let mut versions = Vec::new();
    for name in state::installed_names() {
        let Some(meta) = state::read_meta(&name).ok().flatten() else {
            continue;
        };
        let deps = state::dependents(&name);
        if !meta.explicit && deps.is_empty() {
            pkgs.push(name.clone());
            continue;
        }
        let active = state::active(&name);
        for v in &meta.auto_versions {
            let used = deps
                .iter()
                .any(|e| e.bind == Bind::Exact && &e.resolved == v);
            if !used && active.as_deref() != Some(v) && paths::package_dir(&name).join(v).exists() {
                versions.push((name.clone(), v.clone()));
            }
        }
    }
    (pkgs, versions)
}

fn report_orphans() {
    let (pkgs, versions) = orphans();
    if pkgs.is_empty() && versions.is_empty() {
        return;
    }
    let mut what: Vec<String> = pkgs;
    what.extend(versions.iter().map(|(p, v)| format!("{p} {v}")));
    eprintln!(
        "note: installed automatically and no longer needed: {}. Remove with `cdlvsm autoremove`.",
        what.join(", ")
    );
}

pub fn autoremove() -> Result<()> {
    let _lock = lock()?;
    let mut removed = 0;
    let mut done: Vec<String> = Vec::new();
    // Removing an orphan can orphan what it needed: repeat until none.
    for _ in 0..resolve::MAX_PACKAGES {
        let (pkgs, versions) = orphans();
        if pkgs.is_empty() && versions.is_empty() {
            break;
        }
        for name in resolve::dependents_first(&Inspect, &pkgs) {
            if let Err(e) = remove_package(&name) {
                return Err(partial(e, &done));
            }
            done.push(name);
            removed += 1;
        }
        for (name, v) in versions {
            rm_rf(&paths::package_dir(&name).join(&v));
            if let Some(mut meta) = state::read_meta(&name)? {
                meta.auto_versions.retain(|x| x != &v);
                state::write_meta(&meta)?;
            }
            println!("Removed {name} {v} (installed beside the active version; no longer used).");
            removed += 1;
        }
    }
    if removed == 0 {
        println!("Nothing to remove.");
    }
    Ok(())
}

// --- list / service -------------------------------------------------------------

pub fn list() -> Result<()> {
    let mut rows: Vec<String> = Vec::new();
    let bin = paths::bin_dir();
    for pkg in state::installed_names() {
        // Tolerate corrupted state: skip a package dir with no/broken current.
        let Ok(target) = link::read(&paths::current_link(&pkg)) else {
            continue;
        };
        let version = target.to_string_lossy().into_owned();
        let mut row = format!(
            "{pkg}  {version}  (shim: {})",
            bin.join(link::shim_name(&format!("cdlvsm-{pkg}")))
                .display()
        );
        let meta = state::read_meta(&pkg).ok().flatten();
        if meta.as_ref().is_some_and(|m| !m.explicit) {
            row.push_str("  [auto]");
        }
        if let Some(m) = &meta {
            if !m.features.is_empty() {
                row.push_str(&format!("  [with {}]", m.features.join(", ")));
            }
        }
        let deps = state::dependents(&pkg);
        let active: Vec<String> = deps
            .iter()
            .filter(|e| e.bind == Bind::Active || e.resolved == version)
            .map(|e| e.from.clone())
            .collect();
        if !active.is_empty() {
            row.push_str(&format!("  needed by {}", active.join(", ")));
        }
        let mut exact: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for e in deps
            .iter()
            .filter(|e| e.bind == Bind::Exact && e.resolved != version)
        {
            exact
                .entry(e.resolved.clone())
                .or_default()
                .push(e.from.clone());
        }
        for (v, who) in exact {
            row.push_str(&format!("; also {v} for {}", who.join(", ")));
        }
        rows.push(row);
    }
    if rows.is_empty() {
        println!("No cdlvsm-managed packages installed.");
        return Ok(());
    }
    for row in rows {
        println!("{row}");
    }
    Ok(())
}

/// `cdlvsm service <pkg> <verb>`: the package's own service launcher.
pub fn service_command(name: &str, verb: &str) -> Result<i32> {
    let Some(tag) = state::active(name) else {
        return fail(format!("'{name}' is not installed via cdlvsm."));
    };
    let dir = paths::package_dir(name).join(tag);
    let info = state::info_of(name, &dir)?;
    let Some(launcher) = service::launcher(&dir, &info) else {
        return fail(format!("{name} is not a service package"));
    };
    if !service::VERBS.contains(&verb) {
        return fail(format!(
            "unknown service command '{verb}' (one of: {})",
            service::VERBS.join(", ")
        ));
    }
    service::run(&launcher, verb)
}

// --- small filesystem helpers ------------------------------------------------

fn symlink(target: &Path, link: &Path) -> Result<()> {
    if let Some(parent) = link.parent() {
        let _ = fs::create_dir_all(parent);
    }
    link::create(target, link).map_err(|e| CdlvsmError(format!("symlink {}: {e}", link.display())))
}

/// Write `pkg`'s shim at `shim` for its newly active version `tag`: a
/// symlink into `current/` on Unix; on Windows a `.cmd` naming that
/// version's `.exe`, written again at every activation.
fn swap_shim(pkg: &str, tag: &str, shim: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        let _ = tag;
        swap_symlink(&paths::current_link(pkg).join(pkg), shim)
    }
    #[cfg(not(unix))]
    {
        let dir = paths::package_dir(pkg);
        let program = dir.join(tag).join(paths::exe(pkg));
        let tmp = tmp_beside(shim);
        rm_rf(&tmp);
        fs::write(&tmp, link::shim_text(&dir, &program))
            .map_err(|e| CdlvsmError(format!("write {}: {e}", tmp.display())))?;
        fs::rename(&tmp, shim).map_err(|e| {
            let _ = fs::remove_file(&tmp);
            CdlvsmError(format!("shim {}: {e}", shim.display()))
        })
    }
}

/// `.<name>.tmp-<pid>` beside `path`: where its replacement is made.
fn tmp_beside(path: &Path) -> PathBuf {
    path.with_file_name(format!(
        ".{}.tmp-{}",
        path.file_name().unwrap_or_default().to_string_lossy(),
        std::process::id()
    ))
}

/// Point `link` at `target` by renaming a new symlink over it.
#[cfg(unix)]
fn swap_symlink(target: &Path, link: &Path) -> Result<()> {
    let tmp = tmp_beside(link);
    rm_rf(&tmp);
    symlink(target, &tmp)?;
    fs::rename(&tmp, link).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        CdlvsmError(format!("symlink {}: {e}", link.display()))
    })
}

fn rm_rf(p: &Path) {
    let _ = fs::remove_dir_all(p);
    let _ = fs::remove_file(p);
}

fn path_hint(bin: &Path) {
    if let Some(path) = std::env::var_os("PATH") {
        for entry in std::env::split_paths(&path) {
            if entry == bin {
                return;
            }
        }
    }
    eprintln!();
    if cfg!(windows) {
        eprintln!(
            "Note: {} is not on your PATH. Add it in PowerShell with:",
            bin.display()
        );
        eprintln!(
            "  [Environment]::SetEnvironmentVariable('Path', \"{};\" + [Environment]::GetEnvironmentVariable('Path', 'User'), 'User')",
            bin.display()
        );
        return;
    }
    eprintln!(
        "Note: {} is not on your PATH. Add this to your shell profile:",
        bin.display()
    );
    eprintln!("  export PATH=\"{}:$PATH\"", bin.display());
}

#[cfg(test)]
mod asset_fallback_tests {
    use super::conventional_asset;

    #[test]
    fn unavailable_listing_uses_the_documented_release_layout() {
        for tier in ["code-sdk", "code-runtime"] {
            assert_eq!(
                conventional_asset("code", tier, "v0.4.1", "x86_64-linux"),
                (format!("{tier}-v0.4.1-x86_64-linux.tar.gz"), true)
            );
            for tag in ["v0.5.0", "v2.16.0", "v2.17.0"] {
                assert_eq!(
                    conventional_asset("code", tier, tag, "x86_64-linux"),
                    (format!("code-{tag}-x86_64-linux.tar.gz"), false)
                );
            }
        }
        assert_eq!(
            conventional_asset("mike", "mike-desktop", "v0.5.0", "aarch64-macos"),
            ("mike-desktop-v0.5.0-aarch64-macos.tar.gz".into(), true)
        );
    }
}
