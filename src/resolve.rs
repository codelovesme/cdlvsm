//! Dependency resolution: from one request to a complete plan, or a refusal.
//!
//! The planner walks the requested package's dependencies (and theirs),
//! choosing for each one version, and decides per package whether it is
//! reused, installed, moved to another active version or installed side by
//! side. Nothing on disk changes here: a plan is complete — every new
//! release staged and its information read — before the first package is
//! activated, so a missing release, a cycle, an unsatisfiable constraint or
//! a broken archive is reported while the working installation is untouched.
//!
//! Selection, for a dependency `D <constraint>` of package `P`, in order:
//!
//! 1. a version of D this plan already chose, if it satisfies;
//! 2. D's active installed version, if it satisfies — reuse, the common case
//!    and the reason a shared service is never installed twice;
//! 3. for an exact binding (side-by-side packages only), the newest
//!    installed version that satisfies;
//! 4. otherwise a release: D's version-pin variable, then P's declared
//!    `pin=`, then D's latest release — the first that satisfies. None → a
//!    missing-release error naming what was tried.
//!
//! A new release of D becomes D's active version — allowed only if every
//! installed package bound to D's active version accepts it; otherwise the
//! plan is refused naming those packages (no silent breakage, no downgrade
//! of a shared package from under its dependents). An exact binding to a
//! side-by-side package instead installs the release beside the active one,
//! which stays where it is.
//!
//! Order is deterministic: dependencies are visited by name, and the plan
//! lists each package after everything it needs. Depth and size are bounded.

use std::collections::BTreeSet;

use crate::catalog::Source;
use crate::error::{fail, Result};
use crate::manifest::{Bind, Dep, PackageInfo};
use crate::state::Edge;
use crate::version::cmp_tags;

pub const MAX_DEPTH: usize = 16;
pub const MAX_PACKAGES: usize = 64;

/// What the planner needs to know about the world. The real one reads the
/// prefix and stages releases (package.rs); tests use an in-memory one.
pub trait World {
    fn source(&self, name: &str) -> Option<Source>;
    fn active(&self, name: &str) -> Option<String>;
    fn versions(&self, name: &str) -> Vec<String>;
    /// Dependencies of `name`'s active version.
    fn edges_of(&self, name: &str) -> Vec<Edge>;
    /// Every live installed version's dependency on `name`: active versions
    /// and the inactive ones exact bindings keep (see `state::live_edges`).
    fn dependents(&self, name: &str) -> Vec<Edge>;
    fn features_of(&self, name: &str) -> Vec<String>;
    fn env_pin(&self, src: &Source) -> Option<String>;
    fn latest(&mut self, src: &Source) -> Result<String>;
    /// Download, verify and unpack a release, and read its information.
    fn stage(&mut self, src: &Source, tag: &str, sha256: Option<&str>) -> Result<PackageInfo>;
    fn installed_info(&self, name: &str, tag: &str) -> Result<PackageInfo>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// Not installed before: becomes the active version.
    Install,
    /// The active version again, freshly unpacked.
    Reinstall,
    /// Another version becomes active (an upgrade, or an explicit pin).
    Switch { from: String },
    /// Installed beside the active version, for exact-bound dependents.
    SideBySide,
}

#[derive(Clone, Debug)]
pub struct Step {
    pub name: String,
    pub tag: String,
    pub action: Action,
    /// Requested by the owner (the root), rather than brought in.
    pub root: bool,
    pub features: Vec<String>,
    pub info: PackageInfo,
    /// A release was staged for it; otherwise its version is already
    /// installed and only activated.
    pub staged: bool,
}

impl Step {
    pub fn moves_active(&self) -> bool {
        self.action != Action::SideBySide
    }
}

#[derive(Debug, Default)]
pub struct Plan {
    /// In activation order: everything a package needs comes before it.
    pub steps: Vec<Step>,
    /// Every dependency of every planned package, as resolved.
    pub edges: Vec<Edge>,
}

impl Plan {
    pub fn step(&self, name: &str) -> Option<&Step> {
        self.steps
            .iter()
            .find(|s| s.name == name && s.moves_active())
    }

    /// The plan, for the person running it.
    pub fn describe(&self) -> Vec<String> {
        let mut lines = Vec::new();
        for s in &self.steps {
            let why: Vec<&str> = self
                .edges
                .iter()
                .filter(|e| e.to == s.name && e.resolved == s.tag)
                .map(|e| e.from.as_str())
                .collect();
            let needed = if why.is_empty() {
                String::new()
            } else {
                format!(" (needed by {})", why.join(", "))
            };
            let what = match &s.action {
                Action::Install => "install".to_string(),
                Action::Reinstall => "reinstall".to_string(),
                Action::Switch { from } => format!("switch {from} ->"),
                Action::SideBySide => "side by side".to_string(),
            };
            lines.push(format!("{what} {} {}{needed}", s.name, s.tag));
        }
        let planned: BTreeSet<(&str, &str)> = self
            .steps
            .iter()
            .map(|s| (s.name.as_str(), s.tag.as_str()))
            .collect();
        for e in &self.edges {
            if !planned.contains(&(e.to.as_str(), e.resolved.as_str())) {
                lines.push(format!(
                    "reuse {} {} (for {}: {})",
                    e.to, e.resolved, e.from, e.constraint
                ));
            }
        }
        lines
    }

    /// Operating-system capabilities the planned packages need, with who
    /// needs each — never including packages that are only reused.
    pub fn system(&self) -> Vec<(String, Vec<String>)> {
        let mut out: Vec<(String, Vec<String>)> = Vec::new();
        for s in &self.steps {
            for cap in &s.info.system {
                match out.iter_mut().find(|(c, _)| c == cap) {
                    Some((_, who)) => who.push(s.name.clone()),
                    None => out.push((cap.clone(), vec![s.name.clone()])),
                }
            }
        }
        out
    }
}

pub struct Request {
    pub name: String,
    pub tag: String,
    pub features: Vec<String>,
}

struct Planner<'w, W: World> {
    world: &'w mut W,
    plan: Plan,
    /// Packages whose active version this plan replaces, with that version
    /// (`""` when none is installed): its dependencies give way to the
    /// planned ones. Inactive versions of the same package kept alive by an
    /// exact binding are not replaced, so their dependencies still count.
    replaced: BTreeSet<(String, String)>,
}

pub fn plan<W: World>(world: &mut W, req: &Request) -> Result<Plan> {
    let src = match world.source(&req.name) {
        Some(s) => s,
        None => return fail(format!("unknown package '{}'", req.name)),
    };
    let info = world.stage(&src, &req.tag, None)?;
    for f in &req.features {
        if !info.features.contains_key(f) {
            let offered: Vec<&str> = info.features.keys().map(String::as_str).collect();
            return fail(format!(
                "{} {} has no optional feature '{f}'{}",
                req.name,
                req.tag,
                if offered.is_empty() {
                    " (it offers none)".to_string()
                } else {
                    format!(" (it offers: {})", offered.join(", "))
                }
            ));
        }
    }
    let was_active = world.active(&req.name);
    let action = match &was_active {
        None => Action::Install,
        Some(a) if *a == req.tag => Action::Reinstall,
        Some(a) => Action::Switch { from: a.clone() },
    };
    let mut p = Planner {
        world,
        plan: Plan::default(),
        replaced: BTreeSet::from([(req.name.clone(), was_active.unwrap_or_default())]),
    };
    if action != Action::Reinstall {
        p.refuse_if_blocked(&req.name, &req.tag, &format!("{} {}", req.name, req.tag))?;
    }
    p.visit(
        &req.name,
        &req.tag,
        &info,
        &req.features,
        std::slice::from_ref(&req.name),
    )?;
    p.plan.steps.push(Step {
        name: req.name.clone(),
        tag: req.tag.clone(),
        action,
        root: true,
        features: req.features.clone(),
        info,
        staged: true,
    });
    Ok(p.plan)
}

impl<W: World> Planner<'_, W> {
    fn visit(
        &mut self,
        name: &str,
        tag: &str,
        info: &PackageInfo,
        features: &[String],
        path: &[String],
    ) -> Result<()> {
        if path.len() > MAX_DEPTH {
            return fail(format!(
                "dependency chain deeper than {MAX_DEPTH}: {}",
                path.join(" -> ")
            ));
        }
        let mut deps = info.deps(features);
        deps.sort_by(|a, b| a.name.cmp(&b.name));
        for dep in deps {
            if let Some(i) = path.iter().position(|p| *p == dep.name) {
                let mut cycle = path[i..].to_vec();
                cycle.push(dep.name.clone());
                return fail(format!(
                    "dependency cycle: {} (declared by {name} {tag}); nothing was changed",
                    cycle.join(" -> ")
                ));
            }
            self.select(&dep, &(name.to_string(), tag.to_string()), path)?;
        }
        Ok(())
    }

    fn edge(&mut self, dep: &Dep, from: &(String, String), resolved: &str) {
        self.plan.edges.push(Edge {
            from: from.0.clone(),
            from_tag: from.1.clone(),
            to: dep.name.clone(),
            constraint: dep.constraint.clone(),
            bind: dep.bind,
            resolved: resolved.to_string(),
            feature: dep.feature.clone(),
        });
    }

    /// Installed packages (and planned ones) bound to `pkg`'s active
    /// version that would not accept `tag`.
    fn blockers(&self, pkg: &str, tag: &str) -> Vec<Edge> {
        let installed = self.world.dependents(pkg).into_iter().filter(|e| {
            !self
                .replaced
                .contains(&(e.from.clone(), e.from_tag.clone()))
        });
        installed
            .chain(self.plan.edges.iter().filter(|e| e.to == pkg).cloned())
            .filter(|e| e.bind == Bind::Active && !e.constraint.matches(tag))
            .collect()
    }

    fn refuse_if_blocked(&self, pkg: &str, tag: &str, what: &str) -> Result<()> {
        let blocked = self.blockers(pkg, tag);
        if blocked.is_empty() {
            return Ok(());
        }
        let mut msg = format!("{what} would break packages that use {pkg}:");
        for e in &blocked {
            msg.push_str(&format!("\n  - {} (resolved {})", e.describe(), e.resolved));
        }
        let env = self
            .world
            .source(pkg)
            .map(|s| s.env_var)
            .unwrap_or_default();
        msg.push_str(&format!(
            "\nNothing was changed. Upgrade or uninstall {} first, or pin {env} to a version all of them accept.",
            blocked
                .iter()
                .map(|e| e.from.as_str())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>()
                .join(", ")
        ));
        fail(msg)
    }

    /// Installed packages reached from a reused one must not lead back into
    /// the chain being planned.
    fn check_installed(&self, name: &str, path: &[String], depth: usize) -> Result<()> {
        if depth > MAX_DEPTH {
            return fail(format!(
                "installed dependencies of {name} nest deeper than {MAX_DEPTH}"
            ));
        }
        if self.replaced.iter().any(|(n, _)| n == name) {
            return Ok(());
        }
        for e in self.world.edges_of(name) {
            if let Some(i) = path.iter().position(|p| *p == e.to) {
                let mut cycle = path[i..].to_vec();
                cycle.push(name.to_string());
                cycle.push(e.to.clone());
                return fail(format!(
                    "dependency cycle through installed packages: {}; nothing was changed",
                    cycle.join(" -> ")
                ));
            }
            let mut deeper = path.to_vec();
            deeper.push(name.to_string());
            self.check_installed(&e.to, &deeper, depth + 1)?;
        }
        Ok(())
    }

    fn select(&mut self, dep: &Dep, requester: &(String, String), path: &[String]) -> Result<()> {
        let from = requester.0.as_str();
        let Some(src) = self.world.source(&dep.name) else {
            return fail(format!(
                "{from} requires {}, which is not a package cdlvsm knows; nothing was changed",
                dep.name
            ));
        };
        if dep.bind == Bind::Exact && !src.side_by_side {
            return fail(format!(
                "{from} binds {} exactly, but versions of {} cannot be installed side by side",
                dep.name, dep.name
            ));
        }
        let name = dep.name.as_str();
        let describe = || match &dep.feature {
            Some(f) => format!("{from} (feature {f}) requires {name} {}", dep.constraint),
            None => format!("{from} requires {name} {}", dep.constraint),
        };

        // 1. Already chosen in this plan.
        let planned_active = self.plan.step(name).map(|s| s.tag.clone());
        if let Some(s) = self.plan.steps.iter().find(|s| {
            s.name == name
                && dep.constraint.matches(&s.tag)
                && (dep.bind == Bind::Exact || s.moves_active())
        }) {
            let tag = s.tag.clone();
            self.edge(dep, requester, &tag);
            return Ok(());
        }
        if let (Some(tag), Bind::Active) = (&planned_active, dep.bind) {
            return fail(format!(
                "{}, but this plan already makes {name} {tag} active; nothing was changed",
                describe()
            ));
        }

        // 2. The active installed version.
        let active = self.world.active(name);
        if let Some(a) = &active {
            if dep.constraint.matches(a) && planned_active.is_none() {
                self.check_installed(name, path, 0)?;
                let a = a.clone();
                self.edge(dep, requester, &a);
                return Ok(());
            }
        }

        // 3. An exact binding may use any installed version.
        let versions = self.world.versions(name);
        if dep.bind == Bind::Exact {
            if let Some(v) = versions.iter().rev().find(|v| dep.constraint.matches(v)) {
                let v = v.clone();
                self.edge(dep, requester, &v);
                return Ok(());
            }
        }

        // 4. A release: the pin variable, the declared pin, the latest.
        let mut tried = Vec::new();
        let mut chosen = None;
        let mut candidates: Vec<(String, String)> = Vec::new();
        if let Some(env) = self.world.env_pin(&src) {
            candidates.push((src.env_var.clone(), env));
        }
        if let Some(pin) = &dep.pin {
            candidates.push((format!("{from}'s pin"), pin.clone()));
        }
        for (label, tag) in candidates {
            if dep.constraint.matches(&tag) {
                chosen = Some(tag);
                break;
            }
            tried.push(format!("{label} {tag}"));
        }
        if chosen.is_none() {
            let latest = self.world.latest(&src)?;
            if dep.constraint.matches(&latest) {
                chosen = Some(latest);
            } else {
                tried.push(format!("latest {latest}"));
            }
        }
        let Some(tag) = chosen else {
            return fail(format!(
                "no release of {name} satisfies what is needed: {} (tried {}); nothing was changed",
                describe(),
                tried.join(", ")
            ));
        };

        // 5. Whether it becomes active.
        let action = match (&active, dep.bind) {
            (None, _) => Action::Install,
            (Some(_), Bind::Exact) => Action::SideBySide,
            (Some(a), Bind::Active) if cmp_tags(&tag, a).is_lt() => {
                return fail(format!(
                    "{}, but the active {name} is the newer {a}; cdlvsm does not downgrade a \
                     package automatically. Nothing was changed. Install a release of {from} \
                     that accepts {name} {a}, or downgrade {name} yourself \
                     ({}={tag} cdlvsm install {name}).",
                    describe(),
                    src.env_var
                ));
            }
            (Some(a), Bind::Active) => {
                self.refuse_if_blocked(
                    name,
                    &tag,
                    &format!("{} — making {name} {tag} active", describe()),
                )?;
                Action::Switch { from: a.clone() }
            }
        };
        if self.plan.steps.len() >= MAX_PACKAGES {
            return fail(format!("more than {MAX_PACKAGES} packages in one plan"));
        }
        let installed_dir = versions.contains(&tag);
        let info = if installed_dir {
            self.world.installed_info(name, &tag)?
        } else {
            let sha = dep
                .sha256
                .as_deref()
                .filter(|_| dep.pin.as_deref() == Some(&tag));
            self.world.stage(&src, &tag, sha)?
        };
        self.edge(dep, requester, &tag);
        let moves = action != Action::SideBySide;
        if moves {
            self.replaced
                .insert((name.to_string(), active.clone().unwrap_or_default()));
        }
        let features = if moves {
            self.world.features_of(name)
        } else {
            Vec::new()
        };
        let mut deeper = path.to_vec();
        deeper.push(name.to_string());
        self.visit(name, &tag, &info, &features, &deeper)?;
        self.plan.steps.push(Step {
            name: name.to_string(),
            tag,
            action,
            root: false,
            features,
            info,
            staged: !installed_dir,
        });
        Ok(())
    }
}

/// Order installed packages so each comes before what it depends on —
/// `upgrade` with no name upgrades dependents first, so a client's new
/// release can bring the shared package it needs along with it.
pub fn dependents_first<W: World>(world: &W, names: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut seen = BTreeSet::new();
    fn walk<W: World>(
        world: &W,
        n: &str,
        names: &[String],
        seen: &mut BTreeSet<String>,
        out: &mut Vec<String>,
        depth: usize,
    ) {
        if depth > MAX_DEPTH || !seen.insert(n.to_string()) {
            return;
        }
        let mut deps: Vec<String> = world.edges_of(n).into_iter().map(|e| e.to).collect();
        deps.sort();
        for d in deps {
            if names.contains(&d) {
                walk(world, &d, names, seen, out, depth + 1);
            }
        }
        out.push(n.to_string());
    }
    let mut sorted = names.to_vec();
    sorted.sort_by(|a, b| cmp_tags(a, b));
    for n in &sorted {
        walk(world, n, names, &mut seen, &mut out, 0);
    }
    out.reverse();
    out
}

#[cfg(test)]
mod tests {
    //! The planner against an in-memory world. The packages here are a
    //! made-up notes app, sync service and runtime — no Mike names — so the
    //! behaviour cannot come from special cases.
    use super::*;
    use crate::manifest;
    use std::collections::BTreeMap;

    #[derive(Default)]
    struct Fake {
        side_by_side: BTreeSet<String>,
        /// package -> tag -> information text
        releases: BTreeMap<String, BTreeMap<String, String>>,
        latest: BTreeMap<String, String>,
        installed: BTreeMap<String, (String, Vec<String>)>,
        edges: Vec<Edge>,
        env: BTreeMap<String, String>,
        staged: Vec<String>,
        corrupt: BTreeSet<String>,
    }

    impl Fake {
        fn release(&mut self, pkg: &str, tag: &str, info: &str) -> &mut Self {
            self.releases
                .entry(pkg.into())
                .or_default()
                .insert(tag.into(), format!("format=1\n{info}"));
            self.latest
                .entry(pkg.into())
                .and_modify(|l| {
                    if cmp_tags(tag, l).is_gt() {
                        *l = tag.into()
                    }
                })
                .or_insert(tag.into());
            self
        }
        fn install(&mut self, pkg: &str, active: &str, versions: &[&str]) -> &mut Self {
            let mut all: Vec<String> = versions.iter().map(|v| v.to_string()).collect();
            all.push(active.into());
            all.sort_by(|a, b| cmp_tags(a, b));
            all.dedup();
            self.installed.insert(pkg.into(), (active.into(), all));
            let info = manifest::parse(&self.releases[pkg][active]).unwrap();
            for d in info.requires {
                let resolved = self.installed.get(&d.name).map(|i| i.0.clone()).unwrap();
                self.edges.push(Edge {
                    from: pkg.into(),
                    from_tag: active.into(),
                    to: d.name,
                    constraint: d.constraint,
                    bind: d.bind,
                    resolved,
                    feature: None,
                });
            }
            self
        }
        /// A recorded dependency of any installed version.
        fn bind(
            &mut self,
            from: &str,
            from_tag: &str,
            to: &str,
            c: &str,
            resolved: &str,
        ) -> &mut Self {
            self.edges.push(Edge {
                from: from.into(),
                from_tag: from_tag.into(),
                to: to.into(),
                constraint: crate::version::Constraint::parse(c).unwrap(),
                bind: Bind::Active,
                resolved: resolved.into(),
                feature: None,
            });
            self
        }
    }

    impl World for Fake {
        fn source(&self, name: &str) -> Option<Source> {
            self.releases.contains_key(name).then(|| {
                let mut s = crate::catalog::source("console").unwrap();
                s.name = name.into();
                s.env_var = format!("PIN_{name}");
                s.side_by_side = self.side_by_side.contains(name);
                s
            })
        }
        fn active(&self, name: &str) -> Option<String> {
            self.installed.get(name).map(|i| i.0.clone())
        }
        fn versions(&self, name: &str) -> Vec<String> {
            self.installed
                .get(name)
                .map(|i| i.1.clone())
                .unwrap_or_default()
        }
        fn edges_of(&self, name: &str) -> Vec<Edge> {
            self.edges
                .iter()
                .filter(|e| e.from == name)
                .cloned()
                .collect()
        }
        fn dependents(&self, name: &str) -> Vec<Edge> {
            self.edges
                .iter()
                .filter(|e| e.to == name)
                .cloned()
                .collect()
        }
        fn features_of(&self, _: &str) -> Vec<String> {
            Vec::new()
        }
        fn env_pin(&self, src: &Source) -> Option<String> {
            self.env.get(&src.name).cloned()
        }
        fn latest(&mut self, src: &Source) -> Result<String> {
            Ok(self.latest[&src.name].clone())
        }
        fn stage(&mut self, src: &Source, tag: &str, _: Option<&str>) -> Result<PackageInfo> {
            if self.corrupt.contains(&format!("{}@{tag}", src.name)) {
                return fail(format!("{} {tag}: sha256 mismatch", src.name));
            }
            let Some(text) = self.releases[&src.name].get(tag) else {
                return fail(format!("release {tag} of {} has no assets", src.name));
            };
            self.staged.push(format!("{}@{tag}", src.name));
            Ok(manifest::parse(text).unwrap())
        }
        fn installed_info(&self, name: &str, tag: &str) -> Result<PackageInfo> {
            Ok(manifest::parse(&self.releases[name][tag]).unwrap())
        }
    }

    fn req(name: &str, tag: &str) -> Request {
        Request {
            name: name.into(),
            tag: tag.into(),
            features: Vec::new(),
        }
    }

    fn order(p: &Plan) -> Vec<String> {
        p.steps
            .iter()
            .map(|s| format!("{} {} {:?}", s.name, s.tag, s.action))
            .collect()
    }

    fn graph() -> Fake {
        let mut w = Fake::default();
        w.side_by_side.insert("rt".into());
        w.release("rt", "v1.4.0", "")
            .release("rt", "v2.0.0", "")
            .release(
                "sync",
                "v0.3.0",
                "requires=rt >=1.2.0 <2.0.0 pin=v1.4.0 bind=exact\n",
            )
            .release(
                "sync",
                "v0.4.0",
                "requires=rt >=1.2.0 <2.0.0 pin=v1.4.0 bind=exact\n",
            )
            .release(
                "notes",
                "v1.0.0",
                "requires=sync >=0.3.0 <0.4.0 pin=v0.3.0\nsystem=gui-toolkit\n",
            )
            .release(
                "notes",
                "v2.0.0",
                "requires=sync >=0.4.0 <0.5.0 pin=v0.4.0\n",
            )
            .release(
                "notes-cli",
                "v1.0.0",
                "requires=sync >=0.3.0 <0.5.0 pin=v0.3.0\n",
            )
            .release(
                "editor",
                "v1.0.0",
                "requires=rt\nfeature.sync=sync >=0.3.0 <0.5.0 pin=v0.3.0\n",
            );
        w
    }

    #[test]
    fn transitive_install_with_side_by_side_runtime() {
        let mut w = graph();
        w.install("rt", "v2.0.0", &[]);
        let p = plan(&mut w, &req("notes", "v1.0.0")).unwrap();
        assert_eq!(
            order(&p),
            [
                "rt v1.4.0 SideBySide",
                "sync v0.3.0 Install",
                "notes v1.0.0 Install"
            ]
        );
        // The GUI toolkit is the app's alone.
        assert_eq!(
            p.system(),
            [("gui-toolkit".to_string(), vec!["notes".to_string()])]
        );
    }

    #[test]
    fn a_second_client_reuses_the_shared_package() {
        let mut w = graph();
        w.install("rt", "v1.4.0", &[])
            .install("sync", "v0.3.0", &[])
            .install("notes", "v1.0.0", &[]);
        let p = plan(&mut w, &req("notes-cli", "v1.0.0")).unwrap();
        assert_eq!(order(&p), ["notes-cli v1.0.0 Install"]);
        assert!(p
            .describe()
            .iter()
            .any(|l| l == "reuse sync v0.3.0 (for notes-cli: >=0.3.0 <0.5.0)"));
        assert!(p.system().is_empty(), "a CLI acquires no GUI toolkit");
        assert_eq!(w.staged, ["notes-cli@v1.0.0"], "nothing else downloaded");
    }

    #[test]
    fn exact_binding_reuses_an_installed_side_by_side_version() {
        let mut w = graph();
        w.install("rt", "v2.0.0", &["v1.4.0"]);
        let p = plan(&mut w, &req("sync", "v0.3.0")).unwrap();
        assert_eq!(order(&p), ["sync v0.3.0 Install"]);
        assert_eq!(p.edges[0].resolved, "v1.4.0");
    }

    #[test]
    fn upgrading_a_shared_package_checks_every_dependent() {
        let mut w = graph();
        w.install("rt", "v1.4.0", &[])
            .install("sync", "v0.3.0", &[])
            .install("notes", "v1.0.0", &[])
            .install("notes-cli", "v1.0.0", &[]);
        // notes 1.0 accepts only sync 0.3.x: upgrading sync alone is refused,
        // naming it, while notes-cli (<0.5.0) would have accepted.
        let e = plan(&mut w, &req("sync", "v0.4.0")).unwrap_err().0;
        assert!(e.contains("notes requires sync >=0.3.0 <0.4.0"), "{e}");
        assert!(!e.contains("notes-cli requires"), "{e}");
        assert!(e.contains("Nothing was changed"), "{e}");
        // Upgrading the client brings the shared package along: notes 2.0
        // needs sync 0.4, which notes-cli also accepts.
        let p = plan(&mut w, &req("notes", "v2.0.0")).unwrap();
        assert_eq!(
            order(&p),
            [
                "sync v0.4.0 Switch { from: \"v0.3.0\" }",
                "notes v2.0.0 Switch { from: \"v1.0.0\" }"
            ]
        );
    }

    #[test]
    fn a_retained_inactive_version_still_constrains_what_it_uses() {
        // rt v1 stays installed beside the active v2 for an exact binding,
        // and uses helper <2.0.0. Upgrading rt's active version replaces only
        // v2's dependencies: v1's still refuse the helper upgrade v3 brings.
        let mut w = Fake::default();
        w.side_by_side.insert("rt".into());
        w.release("helper", "v1.0.0", "")
            .release("helper", "v2.0.0", "")
            .release("rt", "v1.0.0", "requires=helper <2.0.0\n")
            .release("rt", "v2.0.0", "requires=helper <2.0.0\n")
            .release("rt", "v3.0.0", "requires=helper >=2.0.0\n")
            .release("app", "v1.0.0", "requires=rt =1.0.0 bind=exact\n");
        w.install("helper", "v1.0.0", &[])
            .install("rt", "v2.0.0", &["v1.0.0"])
            .install("app", "v1.0.0", &[]);
        w.bind("rt", "v1.0.0", "helper", "<2.0.0", "v1.0.0");
        let e = plan(&mut w, &req("rt", "v3.0.0")).unwrap_err().0;
        assert!(e.contains("rt requires helper <2.0.0"), "{e}");
        assert!(e.contains("Nothing was changed"), "{e}");
        // Without the retained version's record, the same upgrade is allowed:
        // the active version's own edge gives way.
        w.edges
            .retain(|e| !(e.from == "rt" && e.from_tag == "v1.0.0"));
        let p = plan(&mut w, &req("rt", "v3.0.0")).unwrap();
        assert_eq!(
            order(&p),
            [
                "helper v2.0.0 Switch { from: \"v1.0.0\" }",
                "rt v3.0.0 Switch { from: \"v2.0.0\" }"
            ]
        );
    }

    #[test]
    fn a_conflicting_second_dependent_is_reported() {
        let mut w = graph();
        w.release(
            "old-cli",
            "v1.0.0",
            "requires=sync >=0.3.0 <0.4.0 pin=v0.3.0\n",
        );
        w.install("rt", "v1.4.0", &[])
            .install("sync", "v0.3.0", &[])
            .install("old-cli", "v1.0.0", &[]);
        let e = plan(&mut w, &req("notes", "v2.0.0")).unwrap_err().0;
        assert!(e.contains("old-cli requires sync >=0.3.0 <0.4.0"), "{e}");
    }

    #[test]
    fn cycles_are_found_before_anything_changes() {
        let mut w = Fake::default();
        w.release("a", "v1.0.0", "requires=b\n")
            .release("b", "v1.0.0", "requires=c\n")
            .release("c", "v1.0.0", "requires=a\n");
        let e = plan(&mut w, &req("a", "v1.0.0")).unwrap_err().0;
        assert!(e.contains("dependency cycle: a -> b -> c -> a"), "{e}");
        let mut w = Fake::default();
        w.release("self", "v1.0.0", "requires=self\n");
        assert!(plan(&mut w, &req("self", "v1.0.0"))
            .unwrap_err()
            .0
            .contains("self -> self"));
    }

    #[test]
    fn missing_packages_releases_and_bad_archives_fail_the_plan() {
        let mut w = graph();
        w.release("ghost-app", "v1.0.0", "requires=ghost\n");
        let e = plan(&mut w, &req("ghost-app", "v1.0.0")).unwrap_err().0;
        assert!(
            e.contains("requires ghost, which is not a package cdlvsm knows"),
            "{e}"
        );

        let mut w = graph();
        w.release("future", "v1.0.0", "requires=rt >=3.0.0\n");
        let e = plan(&mut w, &req("future", "v1.0.0")).unwrap_err().0;
        assert!(e.contains("no release of rt satisfies"), "{e}");
        assert!(e.contains("latest v2.0.0"), "{e}");

        // A pin naming a release that does not exist.
        let mut w = graph();
        w.release(
            "pinned",
            "v1.0.0",
            "requires=rt >=1.0.0 <1.5.0 pin=v1.4.9\n",
        );
        let e = plan(&mut w, &req("pinned", "v1.0.0")).unwrap_err().0;
        assert!(e.contains("release v1.4.9 of rt has no assets"), "{e}");

        let mut w = graph();
        w.corrupt.insert("sync@v0.3.0".into());
        let e = plan(&mut w, &req("notes", "v1.0.0")).unwrap_err().0;
        assert!(e.contains("sha256 mismatch"), "{e}");
    }

    #[test]
    fn a_pin_variable_wins_only_when_it_satisfies() {
        let mut w = graph();
        w.env.insert("rt".into(), "v2.0.0".into());
        let p = plan(&mut w, &req("sync", "v0.3.0")).unwrap();
        assert_eq!(p.steps[0].tag, "v1.4.0", "v2.0.0 is outside <2.0.0");
        let mut w = graph();
        w.env.insert("rt".into(), "v2.0.0".into());
        let p = plan(&mut w, &req("editor", "v1.0.0")).unwrap();
        assert_eq!(p.steps[0].tag, "v2.0.0");
    }

    #[test]
    fn a_shared_package_is_never_downgraded_for_a_newcomer() {
        let mut w = graph();
        w.install("rt", "v1.4.0", &[])
            .install("sync", "v0.4.0", &[]);
        let e = plan(&mut w, &req("notes", "v1.0.0")).unwrap_err().0;
        assert!(e.contains("the active sync is the newer v0.4.0"), "{e}");
        assert!(e.contains("does not downgrade"), "{e}");
        // An explicit request for the older release is the owner's choice,
        // still checked against what uses it.
        w.release("strict", "v1.0.0", "requires=sync >=0.4.0\n");
        w.install("strict", "v1.0.0", &[]);
        let e = plan(&mut w, &req("sync", "v0.3.0")).unwrap_err().0;
        assert!(e.contains("strict requires sync >=0.4.0"), "{e}");
    }

    #[test]
    fn optional_features_are_explicit() {
        let mut w = graph();
        w.install("rt", "v2.0.0", &[]);
        let plain = plan(&mut w, &req("editor", "v1.0.0")).unwrap();
        assert_eq!(order(&plain), ["editor v1.0.0 Install"]);
        let mut with = req("editor", "v1.0.0");
        with.features = vec!["sync".into()];
        let p = plan(&mut w, &with).unwrap();
        assert_eq!(
            order(&p),
            [
                "rt v1.4.0 SideBySide",
                "sync v0.3.0 Install",
                "editor v1.0.0 Install"
            ]
        );
        assert_eq!(
            p.edges
                .iter()
                .find(|e| e.to == "sync")
                .unwrap()
                .feature
                .as_deref(),
            Some("sync")
        );
        with.features = vec!["voice".into()];
        let e = plan(&mut w, &with).unwrap_err().0;
        assert!(
            e.contains("no optional feature 'voice' (it offers: sync)"),
            "{e}"
        );
    }

    #[test]
    fn order_does_not_depend_on_declaration_order() {
        let mut a = Fake::default();
        a.release("x", "v1.0.0", "")
            .release("y", "v1.0.0", "")
            .release("z", "v1.0.0", "requires=x\n");
        let mut b = Fake {
            releases: a.releases.clone(),
            latest: a.latest.clone(),
            ..Default::default()
        };
        a.release("app", "v1.0.0", "requires=z\nrequires=y\nrequires=x\n");
        b.release("app", "v1.0.0", "requires=x\nrequires=y\nrequires=z\n");
        let pa = order(&plan(&mut a, &req("app", "v1.0.0")).unwrap());
        let pb = order(&plan(&mut b, &req("app", "v1.0.0")).unwrap());
        assert_eq!(pa, pb);
        assert_eq!(
            pa,
            [
                "x v1.0.0 Install",
                "y v1.0.0 Install",
                "z v1.0.0 Install",
                "app v1.0.0 Install"
            ]
        );
    }

    #[test]
    fn depth_is_bounded() {
        let mut w = Fake::default();
        for i in 0..=MAX_DEPTH + 1 {
            w.release(
                &format!("p{i}"),
                "v1.0.0",
                &format!("requires=p{}\n", i + 1),
            );
        }
        w.release(&format!("p{}", MAX_DEPTH + 2), "v1.0.0", "");
        let e = plan(&mut w, &req("p0", "v1.0.0")).unwrap_err().0;
        assert!(e.contains("deeper than"), "{e}");
    }

    #[test]
    fn upgrade_all_visits_dependents_first() {
        let mut w = graph();
        w.install("rt", "v1.4.0", &[])
            .install("sync", "v0.3.0", &[])
            .install("notes", "v1.0.0", &[]);
        let names: Vec<String> = ["rt", "sync", "notes"].map(String::from).to_vec();
        assert_eq!(dependents_first(&w, &names), ["notes", "sync", "rt"]);
    }
}
