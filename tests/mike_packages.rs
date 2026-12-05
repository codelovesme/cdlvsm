//! The actual Mike packages, staged from a mike-desktop checkout with its
//! `tools/package.py` (nothing published), installed into throwaway
//! prefixes from a local release directory.
//!
//! Gated, because they need the checkout, the network (the real Code 2.14.5
//! archive from GitHub, checked against GitHub's published digest and the
//! service's pinned one) and, for the second test, the user's systemd:
//!
//!   CDLVSM_MIKE_CHECKOUT=~/git/codelovesme/mike-desktop \
//!   CDLVSM_NETWORK_TESTS=1 [CDLVSM_SYSTEMD_TESTS=1] cargo test --test mike_packages
//!
//! The systemd test writes one uniquely named user unit, with a scratch
//! environment file (its own state and runtime directories, a loopback host
//! nothing listens on), and removes it again, even when it fails.
//!
//! Unix only (Mike, which is Linux-only); tests/platforms.rs covers the install path on
//! Windows too.
#![cfg(unix)]

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use common::*;

const CODE: &str = "v2.14.5";

fn checkout() -> Option<PathBuf> {
    if std::env::var("CDLVSM_NETWORK_TESTS").as_deref() != Ok("1") {
        eprintln!("skipping: set CDLVSM_NETWORK_TESTS=1 and CDLVSM_MIKE_CHECKOUT");
        return None;
    }
    match std::env::var_os("CDLVSM_MIKE_CHECKOUT") {
        Some(p) => Some(PathBuf::from(p)),
        None => {
            eprintln!("skipping: set CDLVSM_MIKE_CHECKOUT to a mike-desktop checkout");
            None
        }
    }
}

/// The real Code release archive and GitHub's published digest for it.
fn real_code() -> (PathBuf, String) {
    let asset = format!("code-{CODE}-x86_64-linux.tar.gz");
    let cache = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("code-release");
    fs::create_dir_all(&cache).unwrap();
    let tarball = cache.join(&asset);
    if !tarball.exists() {
        let url = format!("https://github.com/codelovesme/code/releases/download/{CODE}/{asset}");
        let st = Command::new("curl")
            .args(["-fsSL", &url, "-o"])
            .arg(&tarball)
            .status()
            .unwrap();
        assert!(st.success(), "download {url}");
    }
    let api = format!("https://api.github.com/repos/codelovesme/code/releases/tags/{CODE}");
    let out = Command::new("curl").args(["-fsSL", &api]).output().unwrap();
    let body = String::from_utf8_lossy(&out.stdout);
    let at = body
        .find(&format!("/{asset}\""))
        .expect("asset in the release listing");
    let before = &body[..at];
    let d = before
        .rfind("\"digest\": \"sha256:")
        .expect("published digest");
    let digest = before[d + 18..d + 18 + 64].to_string();
    (tarball, digest)
}

/// Stage Mike `version` (service and Desktop) into the local releases.
fn stage_mike(e: &Env, checkout: &Path, version: &str) {
    let release = e.mirror.join("codelovesme/mike-desktop").join(version);
    let work = e.mirror.join("work").join(version);
    fs::create_dir_all(&release).unwrap();
    for args in [vec!["--service-only", version], vec![version]] {
        let out = Command::new("/usr/bin/python3")
            .arg(checkout.join("tools/package.py"))
            .args(&args)
            .arg(&work)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "package.py {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let tarball = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
        let name = tarball.file_name().unwrap().to_owned();
        fs::rename(&tarball, release.join(&name)).unwrap();
        let hash = Command::new("sha256sum")
            .arg(release.join(&name))
            .output()
            .unwrap();
        let hash = String::from_utf8_lossy(&hash.stdout)
            .split_whitespace()
            .next()
            .unwrap()
            .to_string();
        fs::write(
            release.join(format!("{}.sha256", name.to_string_lossy())),
            hash,
        )
        .unwrap();
    }
    fs::write(e.mirror.join("codelovesme/mike-desktop/latest"), version).unwrap();
}

/// Releases: a fake active Code 2.16.0 (latest), the real Code 2.14.5,
/// Mike `versions`, an IDE release declaring optional Mike support and a
/// terminal client — the last two are fixtures for the contract 161/162
/// will ship, not releases.
fn releases(e: &Env, checkout: &Path, versions: &[&str]) {
    let (tarball, digest) = real_code();
    let dir = e.mirror.join("codelovesme/code").join(CODE);
    fs::create_dir_all(&dir).unwrap();
    fs::copy(&tarball, dir.join(tarball.file_name().unwrap())).unwrap();
    fs::write(
        dir.join(format!(
            "{}.sha256",
            tarball.file_name().unwrap().to_string_lossy()
        )),
        &digest,
    )
    .unwrap();
    fake_code(e, "v2.16.0");
    for v in versions {
        stage_mike(e, checkout, v);
    }
    fs::write(
        e.mirror.join("codelovesme/mike-desktop/latest"),
        versions[0],
    )
    .unwrap();
    e.publish_in(
        "codelovesme/ide",
        "ide",
        "v0.19.0",
        &[
            ("ide", "#!/bin/sh\necho 'ide v0.19.0'\n"),
            (
                "cdlvsm-package.info",
                "format=1\nrequires=code\nfeature.mike=mike-service >=0.5.0 <1.0.0\n",
            ),
        ],
    );
    e.source("mike-cli", "");
    e.publish(
        "mike-cli",
        "v0.1.0",
        "requires=mike-service >=0.5.0 <0.6.0\n",
    );
}

fn service_env(e: &mut Env, root: &Path, unit: &str) {
    for (k, v) in [
        (
            "MIKE_SERVICE_STATE_DIR",
            root.join("state").display().to_string(),
        ),
        (
            "MIKE_SERVICE_RUNTIME_DIR",
            root.join("run").display().to_string(),
        ),
        ("MIKE_SERVICE_HOST_URL", "http://127.0.0.1:9".to_string()),
        ("MIKE_SERVICE_UNIT", unit.to_string()),
    ] {
        e.extra.push((k.into(), v));
    }
}

#[test]
fn mike_packages_resolve_through_the_generic_mechanism() {
    let Some(checkout) = checkout() else { return };
    let mut e = Env::new("mike_resolve");
    releases(&e, &checkout, &["v0.5.0", "v0.5.1"]);
    fs::write(e.mirror.join("codelovesme/mike-desktop/latest"), "v0.5.0").unwrap();
    let root = e.prefix.parent().unwrap().to_path_buf();
    service_env(
        &mut e,
        &root,
        &format!("cdlvsm-163-none-{}.service", std::process::id()),
    );

    e.ok(&["install", "code"]);
    assert_eq!(e.current("code"), "v2.16.0");

    // The service alone, as on a headless server.
    let o = e.ok(&["install", "mike-service", "--no-service"]);
    assert!(
        o.stderr
            .contains("side by side code v2.14.5 (needed by mike-service)"),
        "{}",
        o.stderr
    );
    assert!(
        o.stderr.contains("system python3 (for mike-service)"),
        "{}",
        o.stderr
    );
    assert!(
        !o.stderr.contains("webkit") && !o.stderr.contains("portal"),
        "{}",
        o.stderr
    );
    assert!(
        !o.stderr.contains("integrity was not verified"),
        "{}",
        o.stderr
    );
    assert_eq!(e.current("code"), "v2.16.0", "the active Code did not move");
    let svc = e.pkg("mike-service").join("v0.5.0");
    assert_eq!(
        fs::read_link(svc.join(".cdlvsm-deps/code")).unwrap(),
        e.pkg("code").join(CODE)
    );
    let v = e.ok(&["mike-service", "--version"]).stdout;
    assert_eq!(
        v.trim(),
        "mike-service v0.5.0 (local protocol 1; Code >= 2.12.1 < 2.15.0)"
    );

    // It runs on the bound Code (the active fake 2.16 cannot run anything),
    // detached, and installation paired nothing.
    let start = e.run(&["service", "mike-service", "start"]);
    let status = e.run(&["service", "mike-service", "status"]);
    let stop = e.run(&["service", "mike-service", "stop"]);
    assert_eq!(start.code, 0, "{}", start.all());
    assert_eq!(status.code, 0, "{}", status.all());
    assert!(
        status.stdout.contains("service: running"),
        "{}",
        status.stdout
    );
    assert!(
        status.stdout.contains("account: (signed out)") && status.stdout.contains("paired: False"),
        "{}",
        status.stdout
    );
    assert_eq!(stop.code, 0, "{}", stop.all());
    assert_eq!(e.run(&["service", "mike-service", "status"]).code, 3);

    // Desktop reuses that service; its GUI requirements are its own.
    let o = e.ok(&["install", "mike"]);
    assert!(
        o.stderr
            .contains("reuse mike-service v0.5.0 (for mike: >=0.5.0 <0.6.0)"),
        "{}",
        o.stderr
    );
    assert!(
        o.stderr.contains("system webkitgtk (for mike)")
            && o.stderr.contains("system document-portal (for mike)"),
        "{}",
        o.stderr
    );
    assert_eq!(e.versions("mike-service"), ["v0.5.0"]);
    let desktop = e.pkg("mike").join("v0.5.0");
    assert_eq!(
        fs::read_link(desktop.join(".cdlvsm-deps/mike-service")).unwrap(),
        e.pkg("mike-service").join("current")
    );
    assert!(!desktop.join("service").exists() && !desktop.join("mike-service").exists());
    assert_eq!(e.ok(&["mike", "--version"]).stdout.trim(), "Mike v0.5.0");
    assert!(e
        .prefix
        .join("xdg-data/applications/codelovesme-mike.desktop")
        .exists());
    assert!(!e
        .prefix
        .join("xdg-data/applications/codelovesme-mike-service.desktop")
        .exists());

    // A terminal client and IDE's optional support: the service, no GUI, no CLI.
    let o = e.ok(&["install", "mike-cli"]);
    assert!(
        o.stderr.contains("reuse mike-service v0.5.0"),
        "{}",
        o.stderr
    );
    assert!(!o.stderr.contains("system "), "{}", o.stderr);
    e.ok(&["uninstall", "mike-cli"]);
    let o = e.ok(&["install", "ide", "--with", "mike"]);
    assert!(
        o.stderr
            .contains("reuse mike-service v0.5.0 (for ide: >=0.5.0 <1.0.0)"),
        "{}",
        o.stderr
    );
    assert!(
        !o.stderr.contains("mike-cli") && !o.stderr.contains("system "),
        "{}",
        o.stderr
    );
    assert!(!e.pkg("mike-cli").exists());
    e.ok(&["install", "ide"]); // other providers: IDE without the feature
    assert!(e.meta("ide").contains("features=\n"));
    e.ok(&["install", "ide", "--with", "mike"]);

    // Upgrading Desktop moves the shared service; IDE accepts it.
    fs::write(e.mirror.join("codelovesme/mike-desktop/latest"), "v0.5.1").unwrap();
    let o = e.ok(&["upgrade"]);
    assert!(
        o.stderr
            .contains("Upgraded mike-service v0.5.0 -> v0.5.1 (for mike)"),
        "{}",
        o.stderr
    );
    assert_eq!(e.current("mike"), "v0.5.1");
    assert_eq!(e.current("mike-service"), "v0.5.1");
    assert_eq!(e.current("code"), "v2.16.0");
    assert_eq!(
        fs::read_link(e.pkg("mike-service").join("v0.5.1/.cdlvsm-deps/code")).unwrap(),
        e.pkg("code").join(CODE),
        "the installed compatible Code is reused"
    );

    // Removing one client keeps the service the other needs.
    e.ok(&["uninstall", "mike"]);
    assert!(e.pkg("mike-service").join("v0.5.1/mike-service").exists());
    let o = e.fails(&["uninstall", "mike-service"]);
    assert!(
        o.stderr
            .contains("ide (feature mike) requires mike-service >=0.5.0 <1.0.0"),
        "{}",
        o.stderr
    );
    let o = e.fails(&["uninstall", "code"]);
    assert!(
        o.stderr
            .contains("mike-service requires code >=2.12.1 <2.15.0 (uses code v2.14.5)"),
        "{}",
        o.stderr
    );
    e.ok(&["uninstall", "ide"]);
    // mike-service was asked for by name: kept. Without it, its Code goes.
    assert!(e.ok(&["autoremove"]).stdout.contains("Nothing to remove."));
    e.ok(&["uninstall", "mike-service"]);
    let o = e.ok(&["autoremove"]);
    assert!(o.stdout.contains("Removed code v2.14.5"), "{}", o.stdout);
    assert_eq!(e.versions("code"), ["v2.16.0"]);
    assert!(
        root.join("state").exists(),
        "the service's state is not removed"
    );
}

/// Removes the unit however the test ends.
struct Unit(String);
impl Drop for Unit {
    fn drop(&mut self) {
        let _ = Command::new("systemctl")
            .args(["--user", "disable", "--now", &self.0])
            .output();
        let home = PathBuf::from(std::env::var_os("HOME").unwrap());
        let _ = fs::remove_file(home.join(".config/systemd/user").join(&self.0));
        let _ = Command::new("systemctl")
            .args(["--user", "daemon-reload"])
            .output();
    }
}

fn show(unit: &str, prop: &str) -> String {
    let out = Command::new("systemctl")
        .args(["--user", "show", unit, "-p", prop, "--value"])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn mike_service_lifecycle_under_user_systemd() {
    let Some(checkout) = checkout() else { return };
    if std::env::var("CDLVSM_SYSTEMD_TESTS").as_deref() != Ok("1") {
        eprintln!("skipping: set CDLVSM_SYSTEMD_TESTS=1 to use the user's systemd manager");
        return;
    }
    let unit = format!("cdlvsm-163-check-{}.service", std::process::id());
    let _guard = Unit(unit.clone());
    let mut e = Env::new("mike_systemd");
    e.real_home = true;
    releases(&e, &checkout, &["v0.5.0", "v0.5.1"]);
    fs::write(e.mirror.join("codelovesme/mike-desktop/latest"), "v0.5.0").unwrap();
    let root = e.prefix.parent().unwrap().to_path_buf();
    service_env(&mut e, &root, &unit);
    let env_file = root.join("environment");
    fs::write(
        &env_file,
        format!(
            "MIKE_SERVICE_STATE_DIR={}\nMIKE_SERVICE_RUNTIME_DIR={}\nMIKE_SERVICE_HOST_URL=http://127.0.0.1:9\n",
            root.join("state").display(),
            root.join("run").display()
        ),
    )
    .unwrap();
    e.extra.push((
        "MIKE_SERVICE_ENVIRONMENT_FILE".into(),
        env_file.display().to_string(),
    ));
    e.ok(&["install", "code"]);

    let o = e.ok(&["install", "mike-service"]);
    assert!(
        o.stdout.contains("mike-service: installed") && o.stdout.contains(&unit),
        "{}",
        o.all()
    );
    assert!(o.stderr.contains("registered, not started"), "{}", o.stderr);
    assert_eq!(
        show(&unit, "ActiveState"),
        "inactive",
        "installation does not start it"
    );
    assert!(show(&unit, "ExecStart").contains("packages/mike-service/v0.5.0/mike-service"));
    assert!(show(&unit, "EnvironmentFiles").contains(env_file.to_str().unwrap()));

    e.ok(&["service", "mike-service", "start"]);
    assert_eq!(show(&unit, "ActiveState"), "active");
    let pid = show(&unit, "MainPID");
    let exe = fs::read_link(format!("/proc/{pid}/exe")).unwrap();
    assert_eq!(
        exe,
        e.pkg("code").join(CODE).join("code"),
        "runs on the bound Code"
    );
    let status = e.run(&["service", "mike-service", "status"]);
    assert_eq!(status.code, 0, "{}", status.all());
    assert!(
        status.stdout.contains("account: (signed out)") && status.stdout.contains("paired: False"),
        "{}",
        status.stdout
    );

    // An upgrade re-registers the unit for the new version and restarts it.
    fs::write(e.mirror.join("codelovesme/mike-desktop/latest"), "v0.5.1").unwrap();
    e.ok(&["upgrade", "mike-service"]);
    assert!(show(&unit, "ExecStart").contains("packages/mike-service/v0.5.1/mike-service"));
    assert_eq!(show(&unit, "ActiveState"), "active");
    let upgraded = show(&unit, "MainPID");
    assert_ne!(upgraded, pid, "restarted");
    // A second client reuses the running service: same instance.
    e.ok(&["install", "mike-cli"]);
    assert_eq!(show(&unit, "MainPID"), upgraded);
    assert_eq!(e.current("mike-service"), "v0.5.1");

    e.ok(&["uninstall", "mike-cli"]);
    e.ok(&["uninstall", "mike-service"]);
    assert_eq!(show(&unit, "LoadState"), "not-found");
    let home = PathBuf::from(std::env::var_os("HOME").unwrap());
    assert!(!home.join(".config/systemd/user").join(&unit).exists());
    assert!(root.join("state").exists());
}
