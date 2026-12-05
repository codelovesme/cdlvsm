//! Dependency resolution through the real `cdlvsm` binary, in throwaway
//! prefixes, from a local release directory (`CDLVSM_LOCAL_RELEASES`) laid
//! out like GitHub's — no network, nothing of the machine's own installs.
//!
//! The sample graph is deliberately not Mike: `rt` (a runtime whose
//! versions coexist), `syncd` (a per-user service), `notes` (an app),
//! `notes-cli` and `editor` (optional sync support). Packages known to
//! cdlvsm (code, euglena, mike) appear with fake binaries at the end, as
//! regressions of the install paths that used to be hard-coded.

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::{Child, Stdio};

use common::*;

// --- a non-Mike graph -----------------------------------------------------------

#[test]
fn installs_a_graph_reuses_what_is_compatible_and_records_why() {
    let e = Env::new("graph");
    e.sample();
    e.ok(&["install", "rt"]);
    assert_eq!(e.current("rt"), "v2.0.0");

    let o = e.ok(&["install", "notes"]);
    let plan = o.stderr.clone();
    // Deterministic order: what each package needs comes first.
    let i_rt = plan
        .find("side by side rt v1.4.0 (needed by syncd)")
        .expect(&plan);
    let i_sync = plan
        .find("install syncd v0.3.0 (needed by notes)")
        .expect(&plan);
    let i_notes = plan.find("install notes v1.0.0").expect(&plan);
    assert!(i_rt < i_sync && i_sync < i_notes, "{plan}");

    // rt 1.4 beside the active 2.0, which did not move.
    assert_eq!(e.current("rt"), "v2.0.0");
    assert_eq!(e.versions("rt"), ["v1.4.0", "v2.0.0"]);
    assert!(e.meta("rt").contains("reason=explicit"));
    assert!(e.meta("rt").contains("auto_versions=v1.4.0"));
    assert!(e.meta("syncd").contains("reason=auto"));
    assert!(e.meta("syncd").contains("desktop=0"));
    assert!(e.meta("notes").contains("reason=explicit"));

    // Each version records its resolution and binds to it.
    let sync_dir = e.pkg("syncd").join("v0.3.0");
    assert_eq!(
        fs::read_link(sync_dir.join(".cdlvsm-deps/rt")).unwrap(),
        e.pkg("rt").join("v1.4.0")
    );
    let rec = fs::read_to_string(sync_dir.join(".cdlvsm-resolution")).unwrap();
    assert!(rec.contains("dep=rt|exact|v1.4.0||>=1.2.0 <2.0.0"), "{rec}");
    let notes_dir = e.pkg("notes").join("v1.0.0");
    assert_eq!(
        fs::read_link(notes_dir.join(".cdlvsm-deps/syncd")).unwrap(),
        e.pkg("syncd").join("current")
    );

    // A second client reuses the service: no second copy, no re-download,
    // no second registration.
    let o = e.ok(&["install", "notes-cli"]);
    assert!(
        o.stderr
            .contains("reuse syncd v0.3.0 (for notes-cli: >=0.3.0 <0.5.0)"),
        "{}",
        o.stderr
    );
    e.ok(&["install", "notes"]); // repeated
    assert_eq!(e.versions("syncd"), ["v0.3.0"]);
    let registered: Vec<_> = e
        .log()
        .into_iter()
        .filter(|l| l.ends_with("install-unit"))
        .collect();
    if user_manager() {
        assert_eq!(registered, ["v0.3.0 install-unit"], "registered once");
    }
    // Installation does not start the service.
    assert!(
        !e.log().iter().any(|l| l.ends_with(" start")),
        "{:?}",
        e.log()
    );

    let list = e.ok(&["list"]).stdout;
    assert!(list.contains("syncd  v0.3.0"), "{list}");
    assert!(
        list.contains("[auto]  needed by notes, notes-cli"),
        "{list}"
    );
    assert!(
        list.contains("rt  v2.0.0") && list.contains("also v1.4.0 for syncd"),
        "{list}"
    );
    assert!(staging_is_empty(&e));

    // Optional support is chosen explicitly and recorded.
    let o = e.ok(&["install", "editor"]);
    assert!(!o.stderr.contains("syncd"), "{}", o.stderr);
    e.ok(&["install", "editor", "--with", "sync"]);
    assert!(e.meta("editor").contains("features=sync"));
    let list = e.ok(&["list"]).stdout;
    assert!(
        list.contains("[auto]  needed by editor, notes, notes-cli"),
        "{list}"
    );
    assert!(
        list.contains("editor  v1.0.0") && list.contains("[with sync]"),
        "{list}"
    );
    let rec = fs::read_to_string(e.pkg("editor").join("v1.0.0/.cdlvsm-resolution")).unwrap();
    assert!(
        rec.contains("dep=syncd|active|v0.3.0|sync|>=0.3.0 <0.5.0"),
        "{rec}"
    );
    let o = e.fails(&["install", "editor", "--with", "voice"]);
    assert!(
        o.stderr
            .contains("no optional feature 'voice' (it offers: sync)"),
        "{}",
        o.stderr
    );
}

#[test]
fn dry_run_plans_without_changing_anything() {
    let e = Env::new("dryrun");
    e.sample();
    let o = e.ok(&["install", "notes", "--dry-run"]);
    assert!(
        o.stderr.contains("install rt v1.4.0 (needed by syncd)"),
        "{}",
        o.stderr
    );
    assert!(o.stderr.contains("Dry run: nothing was changed."));
    assert!(!e.pkg("notes").exists() && !e.pkg("rt").exists());
    assert!(staging_is_empty(&e));
}

// --- failures leave the installation as it was --------------------------------

#[test]
fn bad_archives_missing_releases_and_cycles_change_nothing() {
    let e = Env::new("failures");
    e.sample();
    e.ok(&["install", "rt"]);

    // A dependency's archive does not match its published sha256.
    let tarball = e.mirror.join(format!(
        "sample/syncd/v0.3.0/syncd-v0.3.0-{}.tar.gz",
        platform()
    ));
    let good = fs::read(&tarball).unwrap();
    let mut bad = good.clone();
    let n = bad.len();
    bad[n - 20] ^= 0xff;
    fs::write(&tarball, &bad).unwrap();
    let o = e.fails(&["install", "notes"]);
    assert!(
        o.stderr.contains(&format!(
            "syncd-v0.3.0-{}.tar.gz does not match its published sha256",
            platform()
        )),
        "{}",
        o.stderr
    );
    assert!(!e.pkg("notes").exists() && !e.pkg("syncd").exists());
    assert_eq!(
        e.versions("rt"),
        ["v2.0.0"],
        "the staged rt 1.4 was not kept"
    );
    assert!(staging_is_empty(&e));
    fs::write(&tarball, &good).unwrap();

    // A declared pin sha256 that does not match.
    e.source("pinned", "");
    e.publish(
        "pinned",
        "v1.0.0",
        &format!(
            "requires=rt >=1.0.0 <2.0.0 pin=v1.4.0 bind=exact sha256={}\n",
            "0".repeat(64)
        ),
    );
    let o = e.fails(&["install", "pinned"]);
    assert!(
        o.stderr.contains("does not match its pinned sha256"),
        "{}",
        o.stderr
    );

    // A pin naming a release that does not exist.
    e.publish(
        "pinned",
        "v1.0.1",
        "requires=rt >=1.0.0 <1.5.0 pin=v1.4.9 bind=exact\n",
    );
    let o = e.fails(&["install", "pinned"]);
    assert!(
        o.stderr
            .contains("release v1.4.9 of sample/rt has no assets (is v1.4.9 released?)"),
        "{}",
        o.stderr
    );

    // Nothing satisfies.
    e.publish("pinned", "v1.0.2", "requires=rt >=3.0.0\n");
    let o = e.fails(&["install", "pinned"]);
    assert!(o.stderr.contains("no release of rt satisfies what is needed: pinned requires rt >=3.0.0 (tried latest v2.0.0)"), "{}", o.stderr);

    // An unknown package.
    e.publish("pinned", "v1.0.3", "requires=nowhere\n");
    let o = e.fails(&["install", "pinned"]);
    assert!(
        o.stderr
            .contains("pinned requires nowhere, which is not a package cdlvsm knows"),
        "{}",
        o.stderr
    );

    // A cycle.
    e.source("ping", "");
    e.source("pong", "");
    e.publish("ping", "v1.0.0", "requires=pong\n");
    e.publish("pong", "v1.0.0", "requires=ping\n");
    let o = e.fails(&["install", "ping"]);
    assert!(
        o.stderr.contains("dependency cycle: ping -> pong -> ping"),
        "{}",
        o.stderr
    );

    // Metadata from a newer cdlvsm, or with keys this one cannot honour.
    e.publish_in(
        "sample/pinned",
        "pinned",
        "v1.0.4",
        &[
            ("pinned", "#!/bin/sh\n"),
            ("cdlvsm-package.info", "format=2\n"),
        ],
    );
    let o = e.fails(&["install", "pinned"]);
    assert!(o.stderr.contains("needs a newer cdlvsm"), "{}", o.stderr);

    assert!(!e.pkg("pinned").exists() && !e.pkg("ping").exists() && !e.pkg("pong").exists());
    assert_eq!(e.versions("rt"), ["v2.0.0"]);
    assert!(staging_is_empty(&e));
}

#[test]
fn a_failed_activation_keeps_the_client_and_a_retry_completes() {
    let e = Env::new("activation");
    e.sample();
    e.ok(&["install", "notes"]);
    e.publish(
        "syncd",
        "v0.4.0",
        "requires=rt >=1.2.0 <2.0.0 pin=v1.4.0 bind=exact\nservice=syncd\n",
    );
    e.publish(
        "notes",
        "v2.0.0",
        "requires=syncd >=0.4.0 <0.5.0 pin=v0.4.0\n",
    );

    // syncd's directory cannot take a new version: the dependency fails to
    // activate, and notes — activated last — stays at 1.0.
    fs::set_permissions(e.pkg("syncd"), fs::Permissions::from_mode(0o555)).unwrap();
    let o = e.fails(&["upgrade", "notes"]);
    fs::set_permissions(e.pkg("syncd"), fs::Permissions::from_mode(0o755)).unwrap();
    assert!(
        o.stderr.contains("Activating syncd v0.4.0 failed"),
        "{}",
        o.stderr
    );
    assert!(o.stderr.contains("notes stays at v1.0.0"), "{}", o.stderr);
    assert_eq!(e.current("notes"), "v1.0.0");
    assert_eq!(e.current("syncd"), "v0.3.0");
    assert_eq!(e.ok(&["notes"]).stdout.trim(), "notes v1.0.0");
    assert!(staging_is_empty(&e));

    let o = e.ok(&["upgrade", "notes"]);
    assert!(
        o.stderr
            .contains("Upgraded syncd v0.3.0 -> v0.4.0 (for notes)"),
        "{}",
        o.stderr
    );
    assert_eq!(e.current("notes"), "v2.0.0");
    assert_eq!(e.current("syncd"), "v0.4.0");
}

#[test]
fn an_interrupted_run_is_recovered_by_the_next() {
    let e = Env::new("recover");
    e.sample();
    e.ok(&["install", "notes"]);
    // As if killed mid-swap: the active version moved aside, a download left.
    let pkg = e.pkg("syncd");
    fs::rename(pkg.join("v0.3.0"), pkg.join(".cdlvsm-old-v0.3.0")).unwrap();
    let junk = e
        .prefix
        .join("share/cdlvsm/packages/.staging/999999/syncd-v0.4.0");
    fs::create_dir_all(&junk).unwrap();
    let o = e.ok(&["autoremove"]);
    assert!(o.stderr.contains("restored syncd v0.3.0"), "{}", o.stderr);
    assert!(o
        .stderr
        .contains("removing downloads left by an interrupted cdlvsm run"));
    assert!(pkg.join("v0.3.0/syncd").exists());
    assert!(!junk.exists());
    assert_eq!(e.ok(&["notes"]).stdout.trim(), "notes v1.0.0");
}

// --- several dependents -----------------------------------------------------------

#[test]
fn upgrading_a_shared_dependency_respects_every_dependent() {
    let e = Env::new("upgrade");
    e.sample();
    e.ok(&["install", "notes"]);
    e.ok(&["install", "notes-cli"]);
    e.publish(
        "syncd",
        "v0.4.0",
        "requires=rt >=1.2.0 <2.0.0 pin=v1.4.0 bind=exact\nservice=syncd\n",
    );

    // notes accepts only 0.3.x: refused, naming notes (not notes-cli).
    let o = e.fails(&["upgrade", "syncd"]);
    assert!(
        o.stderr
            .contains("notes requires syncd >=0.3.0 <0.4.0 (resolved v0.3.0)"),
        "{}",
        o.stderr
    );
    assert!(!o.stderr.contains("notes-cli requires"), "{}", o.stderr);
    assert!(o.stderr.contains("Nothing was changed."), "{}", o.stderr);
    assert_eq!(e.current("syncd"), "v0.3.0");
    assert_eq!(e.versions("syncd"), ["v0.3.0"]);

    // The service is running; the upgrade that brings 0.4 restarts it on
    // the new version.
    e.ok(&["service", "syncd", "start"]);
    e.publish(
        "notes",
        "v2.0.0",
        "requires=syncd >=0.4.0 <0.5.0 pin=v0.4.0\n",
    );
    e.ok(&["upgrade"]); // all: notes first, bringing syncd 0.4 with it
    assert_eq!(e.current("notes"), "v2.0.0");
    assert_eq!(e.current("syncd"), "v0.4.0");
    assert_eq!(e.current("notes-cli"), "v1.0.0");
    if user_manager() {
        let log = e.log();
        let i = log
            .iter()
            .position(|l| l == "v0.4.0 install-unit")
            .unwrap_or_else(|| panic!("{log:?}"));
        assert_eq!(log[i + 1], "v0.4.0 restart", "{log:?}");
    }
    let o = e.ok(&["upgrade"]);
    for p in ["notes", "notes-cli", "syncd", "rt"] {
        assert!(
            o.stdout.contains(&format!("{p} is already up to date")),
            "{}",
            o.stdout
        );
    }

    // A dependent that only accepts 0.3 blocks the move for a newcomer.
    e.source("old-cli", "");
    e.publish(
        "old-cli",
        "v1.0.0",
        "requires=syncd >=0.3.0 <0.4.0 pin=v0.3.0\n",
    );
    let o = e.fails(&["install", "old-cli"]);
    assert!(
        o.stderr.contains("the active syncd is the newer v0.4.0"),
        "{}",
        o.stderr
    );
}

// --- removal ----------------------------------------------------------------------

#[test]
fn uninstall_keeps_what_others_need_and_orphans_are_explicit() {
    let e = Env::new("uninstall");
    e.sample();
    e.ok(&["install", "rt"]);
    e.ok(&["install", "notes"]);
    e.ok(&["install", "notes-cli"]);
    let config = e.prefix.join("home/.config/syncd/settings");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(&config, "private").unwrap();

    e.ok(&["uninstall", "notes"]);
    assert!(
        e.pkg("syncd").join("v0.3.0/syncd").exists(),
        "notes-cli still needs it"
    );
    assert!(!e.log().iter().any(|l| l.ends_with("uninstall-unit")));
    assert_eq!(e.ok(&["notes-cli"]).stdout.trim(), "notes-cli v1.0.0");

    let o = e.fails(&["uninstall", "syncd"]);
    assert!(
        o.stderr.contains("notes-cli requires syncd >=0.3.0 <0.5.0"),
        "{}",
        o.stderr
    );
    assert!(
        o.stderr.contains("cdlvsm uninstall notes-cli syncd"),
        "{}",
        o.stderr
    );
    let o = e.fails(&["uninstall", "rt"]);
    assert!(
        o.stderr
            .contains("syncd requires rt >=1.2.0 <2.0.0 (uses rt v1.4.0)"),
        "{}",
        o.stderr
    );

    let o = e.ok(&["uninstall", "notes-cli"]);
    assert!(o.stderr.contains("no longer needed: syncd"), "{}", o.stderr);
    assert!(
        e.pkg("syncd").exists(),
        "orphans are not removed by uninstall"
    );
    let o = e.ok(&["autoremove"]);
    assert!(o.stdout.contains("Uninstalled syncd."), "{}", o.stdout);
    assert!(o.stdout.contains("Removed rt v1.4.0"), "{}", o.stdout);
    assert!(e.log().iter().any(|l| l == "v0.3.0 uninstall-unit") || !user_manager());
    assert_eq!(
        e.versions("rt"),
        ["v2.0.0"],
        "the explicit, active rt stays"
    );
    assert_eq!(fs::read_to_string(&config).unwrap(), "private");
    assert!(e.ok(&["autoremove"]).stdout.contains("Nothing to remove."));

    // A package the owner asked for is never an orphan.
    e.ok(&["install", "syncd"]);
    e.ok(&["install", "notes"]);
    e.ok(&["uninstall", "notes"]);
    assert!(e.ok(&["autoremove"]).stdout.contains("Nothing to remove."));
    // Installing an auto package by name makes it explicit.
    e.ok(&["uninstall", "syncd"]);
    e.ok(&["install", "notes"]);
    assert!(e.meta("syncd").contains("reason=auto"));
    e.ok(&["install", "syncd"]);
    assert!(e.meta("syncd").contains("reason=explicit"));
    // Removing a set together, dependents first.
    e.ok(&["uninstall", "syncd", "notes"]);
    assert!(!e.pkg("notes").exists() && !e.pkg("syncd").exists());
}

#[test]
fn a_retained_runtime_version_keeps_what_it_needs_until_it_is_unused() {
    // rt v1 is kept beside the active v2 for app's exact binding, and only
    // v1 needs helper: helper is live through (rt, v1), not through rt.
    let e = Env::new("retained");
    e.source("rt", "side-by-side=1\n");
    for n in ["helper", "app"] {
        e.source(n, "");
    }
    e.publish("helper", "v1.0.0", "");
    e.publish("rt", "v1.0.0", "requires=helper <2.0.0 pin=v1.0.0\n");
    e.publish("rt", "v2.0.0", "");
    e.publish(
        "app",
        "v1.0.0",
        "requires=rt =1.0.0 pin=v1.0.0 bind=exact\n",
    );
    e.ok(&["install", "rt"]);
    e.ok(&["install", "app"]);
    assert_eq!(e.current("rt"), "v2.0.0");
    assert_eq!(e.versions("rt"), ["v1.0.0", "v2.0.0"]);
    assert!(e.meta("helper").contains("reason=auto"));

    // Protected against uninstall and autoremove...
    let o = e.fails(&["uninstall", "helper"]);
    assert!(
        o.stderr
            .contains("rt requires helper <2.0.0 (uses helper v1.0.0)"),
        "{}",
        o.stderr
    );
    assert!(e.ok(&["autoremove"]).stdout.contains("Nothing to remove."));
    assert_eq!(e.versions("rt"), ["v1.0.0", "v2.0.0"]);
    assert!(e.pkg("helper").join("v1.0.0/helper").exists());

    // ...and against an incompatible upgrade, requested directly or brought
    // in by a new active rt (which replaces v2's dependencies, not v1's).
    e.publish("helper", "v2.0.0", "");
    let o = e.fails(&["install", "helper"]);
    assert!(
        o.stderr.contains("rt requires helper <2.0.0"),
        "{}",
        o.stderr
    );
    e.publish("rt", "v3.0.0", "requires=helper >=2.0.0\n");
    let o = e.fails(&["install", "rt"]);
    assert!(
        o.stderr.contains("rt requires helper <2.0.0"),
        "{}",
        o.stderr
    );
    assert_eq!(e.current("rt"), "v2.0.0");
    assert_eq!(e.current("helper"), "v1.0.0");

    // Once nothing uses rt v1, it and then helper are reclaimable.
    let o = e.ok(&["uninstall", "app"]);
    assert!(
        o.stderr.contains("no longer needed: helper, rt v1.0.0"),
        "{}",
        o.stderr
    );
    let o = e.ok(&["autoremove"]);
    assert!(o.stdout.contains("Removed rt v1.0.0"), "{}", o.stdout);
    assert!(o.stdout.contains("Uninstalled helper."), "{}", o.stdout);
    assert_eq!(e.versions("rt"), ["v2.0.0"]);
    assert!(!e.pkg("helper").exists());

    // Removed together with the only binding that keeps rt v1, helper may go.
    e.ok(&["install", "app"]);
    assert_eq!(e.current("helper"), "v1.0.0");
    e.ok(&["uninstall", "app", "helper"]);
    assert!(!e.pkg("helper").exists());
    let o = e.ok(&["autoremove"]);
    assert!(o.stdout.contains("Removed rt v1.0.0"), "{}", o.stdout);
}

// --- concurrency ------------------------------------------------------------------

#[test]
fn concurrent_installs_take_turns_and_share_one_service() {
    let e = Env::new("concurrent");
    e.sample();
    let root = e.prefix.join("share/cdlvsm/packages");
    fs::create_dir_all(&root).unwrap();
    // Hold the lock so all four start while it is taken.
    let held = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(root.join(".lock"))
        .unwrap();
    held.lock().unwrap();
    let spawn = |args: &[&str]| -> Child {
        e.cmd(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    };
    let children = vec![
        spawn(&["install", "notes"]),
        spawn(&["install", "notes-cli"]),
        spawn(&["install", "editor", "--with", "sync"]),
        spawn(&["install", "notes"]),
    ];
    std::thread::sleep(std::time::Duration::from_millis(500));
    assert!(
        !e.pkg("notes").exists(),
        "nothing ran while the lock was held"
    );
    held.unlock().unwrap();
    for child in children {
        let out = child.wait_with_output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{err}");
        assert!(err.contains("Waiting for another cdlvsm"), "{err}");
    }
    assert_eq!(e.versions("syncd"), ["v0.3.0"]);
    assert_eq!(e.versions("rt"), ["v1.4.0"]);
    if user_manager() {
        let registered = e
            .log()
            .into_iter()
            .filter(|l| l.ends_with("install-unit"))
            .count();
        assert_eq!(registered, 1, "{:?}", e.log());
    }
    for p in ["notes", "notes-cli", "editor"] {
        assert!(e.ok(&[p]).stdout.starts_with(p));
    }
    assert!(staging_is_empty(&e));
}

// --- services -----------------------------------------------------------------------

#[test]
fn without_a_user_manager_nothing_is_registered_or_claimed() {
    let mut e = Env::new("nomanager");
    e.sample();
    e.extra = vec![
        (
            "DBUS_SESSION_BUS_ADDRESS".into(),
            "unix:path=/nonexistent/bus".into(),
        ),
        ("XDG_RUNTIME_DIR".into(), "/nonexistent".into()),
    ];
    let o = e.ok(&["install", "syncd"]);
    // Linux without a reachable session bus; macOS has no systemd at all.
    let why = if cfg!(target_os = "linux") {
        "no systemd user manager is reachable"
    } else {
        "systemctl is not installed (no systemd)"
    };
    assert!(
        o.stderr
            .contains(&format!("syncd's user service was not registered: {why}")),
        "{}",
        o.stderr
    );
    assert!(
        o.stderr.contains("cdlvsm service syncd start"),
        "{}",
        o.stderr
    );
    assert!(
        !e.log().iter().any(|l| l.ends_with("install-unit")),
        "{:?}",
        e.log()
    );
    // The generic lifecycle still reaches the package's own launcher.
    assert_eq!(e.run(&["service", "syncd", "status"]).code, 3);
    e.ok(&["service", "syncd", "start"]);
    assert_eq!(e.run(&["service", "syncd", "status"]).code, 0);
    e.ok(&["uninstall", "syncd"]);
    assert!(e.log().iter().any(|l| l == "v0.3.0 stop"), "{:?}", e.log());

    let o = e.fails(&["service", "notes", "start"]);
    assert!(o.stderr.contains("not installed"), "{}", o.stderr);
    e.ok(&["install", "notes", "--no-service"]);
    assert!(
        e.meta("syncd").contains("service=1"),
        "--no-service is the requested package's"
    );
    let o = e.fails(&["service", "notes", "start"]);
    assert!(
        o.stderr.contains("notes is not a service package"),
        "{}",
        o.stderr
    );
    let o = e.fails(&["service", "syncd", "pair"]);
    assert!(
        o.stderr.contains("unknown service command 'pair'"),
        "{}",
        o.stderr
    );
}

/// The service package is still whole and usable: files, `current`, shim.
fn still_installed(e: &Env) {
    assert_eq!(e.current("syncd"), "v0.3.0");
    assert!(e.pkg("syncd").join("v0.3.0/syncd").exists());
    let shim = e.prefix.join("bin/cdlvsm-syncd");
    assert!(fs::symlink_metadata(&shim).is_ok_and(|m| m.file_type().is_symlink()));
    assert_eq!(
        e.run(&["service", "syncd", "status"]).code,
        0,
        "still running"
    );
}

#[test]
fn a_service_that_does_not_stop_is_not_removed() {
    let mut e = Env::new("stopfail");
    e.sample();
    e.extra = vec![
        (
            "DBUS_SESSION_BUS_ADDRESS".into(),
            "unix:path=/nonexistent/bus".into(),
        ),
        ("XDG_RUNTIME_DIR".into(), "/nonexistent".into()),
    ];
    e.ok(&["install", "notes"]);
    e.ok(&["service", "syncd", "start"]);
    let base = e.extra.clone();
    e.extra.push(("SAMPLE_FAIL_STOP".into(), "1".into()));

    // Several names: notes goes first and stays gone; syncd stays, usable.
    let o = e.fails(&["uninstall", "notes", "syncd"]);
    assert!(
        o.stderr.contains("syncd's service did not stop")
            && o.stderr
                .contains("nothing was removed; it is still installed"),
        "{}",
        o.stderr
    );
    assert!(
        o.stderr
            .contains("Already uninstalled before this failure: notes."),
        "{}",
        o.stderr
    );
    assert!(!e.pkg("notes").exists());
    still_installed(&e);

    // autoremove: the same, and nothing it would free after syncd is touched.
    let o = e.fails(&["autoremove"]);
    assert!(
        o.stderr.contains("syncd's service did not stop"),
        "{}",
        o.stderr
    );
    still_installed(&e);
    assert_eq!(e.versions("rt"), ["v1.4.0"]);

    // Retry once the service can stop.
    e.extra = base;
    let o = e.ok(&["autoremove"]);
    assert!(o.stdout.contains("Uninstalled syncd."), "{}", o.stdout);
    assert!(!e.pkg("syncd").exists() && !e.prefix.join("bin/cdlvsm-syncd").exists());
}

#[test]
fn a_failed_unit_removal_keeps_the_package() {
    if !user_manager() {
        eprintln!("skipping: no systemd user manager here");
        return;
    }
    // The sample launcher's verbs only log: no real unit is written.
    let mut e = Env::new("unitrmfail");
    e.sample();
    e.ok(&["install", "syncd"]);
    e.ok(&["service", "syncd", "start"]);
    e.extra.push(("SAMPLE_FAIL_UNINSTALL".into(), "1".into()));
    let o = e.fails(&["uninstall", "syncd"]);
    assert!(
        o.stderr.contains("removing syncd's user unit failed")
            && o.stderr.contains("still installed"),
        "{}",
        o.stderr
    );
    assert!(e.log().iter().any(|l| l == "v0.3.0 stop"), "{:?}", e.log());
    // Stopped, but otherwise whole: it can be started again or removed.
    assert_eq!(e.current("syncd"), "v0.3.0");
    assert!(e.prefix.join("bin/cdlvsm-syncd").exists());
    e.ok(&["service", "syncd", "start"]);
    e.extra.clear();
    e.ok(&["uninstall", "syncd"]);
    assert!(!e.pkg("syncd").exists());
}

#[test]
fn a_failed_registration_is_reported_on_an_installed_package() {
    if !user_manager() {
        eprintln!("skipping: no systemd user manager here");
        return;
    }
    let mut e = Env::new("unitfail");
    e.sample();
    e.extra.push(("SAMPLE_FAIL_UNIT".into(), "1".into()));
    let o = e.fails(&["install", "notes"]);
    assert!(
        o.stderr.contains("syncd is installed, but registering its user service failed; retry with `cdlvsm service syncd install-unit`"),
        "{}",
        o.stderr
    );
    assert!(
        !o.stderr.contains("Activating"),
        "not an activation failure: {}",
        o.stderr
    );
    // Everything is active and usable; only the unit is missing.
    assert_eq!(e.current("syncd"), "v0.3.0");
    assert_eq!(e.ok(&["notes"]).stdout.trim(), "notes v1.0.0");
    e.extra.clear();
    e.ok(&["service", "syncd", "install-unit"]);
}

#[test]
fn no_service_is_remembered() {
    let e = Env::new("noservice");
    e.sample();
    let o = e.ok(&["install", "syncd", "--no-service"]);
    assert!(
        o.stderr.contains("was not registered (--no-service)"),
        "{}",
        o.stderr
    );
    assert!(e.meta("syncd").contains("service=0"));
    e.publish(
        "syncd",
        "v0.3.1",
        "requires=rt >=1.2.0 <2.0.0 pin=v1.4.0 bind=exact\nservice=syncd\n",
    );
    e.ok(&["upgrade", "syncd"]);
    assert!(
        !e.log().iter().any(|l| l.ends_with("install-unit")),
        "{:?}",
        e.log()
    );
}

// --- other people's tools ---------------------------------------------------------

#[test]
fn unmanaged_tools_are_never_replaced() {
    let e = Env::new("foreign");
    e.sample();
    let bin = e.prefix.join("bin");
    fs::create_dir_all(&bin).unwrap();
    fs::write(bin.join("rt"), "#!/bin/sh\necho mine\n").unwrap();
    let o = e.fails(&["install", "rt", "--link"]);
    assert!(
        o.stderr
            .contains("was not created by cdlvsm; not replacing it"),
        "{}",
        o.stderr
    );
    assert!(o.stderr.contains("Install without --link"), "{}", o.stderr);
    assert_eq!(
        fs::read_to_string(bin.join("rt")).unwrap(),
        "#!/bin/sh\necho mine\n"
    );
    assert!(!e.pkg("rt").join("current").exists());
    // As a dependency, a foreign cdlvsm-<name> also stops the plan.
    fs::write(bin.join("cdlvsm-syncd"), "mine").unwrap();
    let o = e.fails(&["install", "notes"]);
    assert!(
        o.stderr
            .contains("cdlvsm-syncd exists and was not created by cdlvsm"),
        "{}",
        o.stderr
    );
    assert!(!e.pkg("notes").exists());
    assert_eq!(
        fs::read_to_string(bin.join("cdlvsm-syncd")).unwrap(),
        "mine"
    );
    fs::remove_file(bin.join("cdlvsm-syncd")).unwrap();
    e.ok(&["install", "rt"]);
    e.ok(&["uninstall", "rt"]);
    assert_eq!(
        fs::read_to_string(bin.join("rt")).unwrap(),
        "#!/bin/sh\necho mine\n"
    );
}

// --- the packages cdlvsm knows, with fake releases --------------------------------

#[test]
fn euglena_gets_code_and_is_pointed_at_its_shim_across_upgrades() {
    let e = Env::new("euglena");
    fake_code(&e, "v9.0.0");
    let log = e.prefix.join("euglena.log");
    let body = format!("#!/bin/sh\necho \"$*\" >> {}\n", log.display());
    // A release from before cdlvsm-package.info: the built-in definition.
    e.publish_in(
        "codelovesme/euglena-cli",
        "euglena",
        "v1.0.0",
        &[("euglena", body.as_str())],
    );

    let o = e.ok(&["install", "euglena"]);
    assert!(
        o.stderr.contains("install code v9.0.0 (needed by euglena)"),
        "{}",
        o.stderr
    );
    // code's single untiered build, recorded as requested (sdk).
    assert!(
        o.stderr.contains("has no separate 'sdk' build"),
        "{}",
        o.stderr
    );
    assert!(e.meta("code").contains("asset_base=code-sdk"));
    assert!(e.meta("code").contains("reason=auto"));
    let shim = e.prefix.join("bin/cdlvsm-code");
    assert!(
        o.stderr
            .contains(&format!("Configured euglena to use {}", shim.display())),
        "{}",
        o.stderr
    );
    assert!(
        !e.prefix.join("bin/code").exists(),
        "no bare code without --link"
    );

    fake_code(&e, "v9.1.0");
    e.ok(&["upgrade", "code"]);
    let calls = fs::read_to_string(&log).unwrap();
    assert_eq!(
        calls.lines().collect::<Vec<_>>(),
        [
            format!("code set {}", shim.display()),
            format!("code set {}", shim.display())
        ]
    );
    assert_eq!(e.ok(&["code"]).stdout.trim(), "Code v9.1.0");
    // euglena uses the active Code: removing Code is refused while it is here.
    let o = e.fails(&["uninstall", "code"]);
    assert!(
        o.stderr.contains("euglena requires code any version"),
        "{}",
        o.stderr
    );
}

#[test]
#[cfg_attr(
    not(target_os = "linux"),
    ignore = "Mike's window is WebKitGTK, which cdlvsm installs only on Linux"
)]
fn legacy_mike_upgrades_an_old_code_and_the_old_name_still_installs() {
    let e = Env::new("mike_legacy");
    for t in ["v2.10.0", "v2.16.0"] {
        fake_code(&e, t);
    }
    fs::write(e.mirror.join("codelovesme/code/latest"), "v2.16.0").unwrap();
    let mut env_pin = Env {
        prefix: e.prefix.clone(),
        mirror: e.mirror.clone(),
        extra: vec![],
        real_home: false,
    };
    env_pin
        .extra
        .push(("CDLVSM_CODE_VERSION".into(), "v2.10.0".into()));
    env_pin.ok(&["install", "code"]);
    assert_eq!(e.current("code"), "v2.10.0");

    let info = "#!/bin/sh\necho \"Mike v0.4.1\"\n";
    let app = "name=Mike\nterminal=false\n";
    e.publish_in(
        "codelovesme/mike-desktop",
        "mike-desktop",
        "v0.4.1",
        &[("mike", info), ("mike-desktop", info), ("app.info", app)],
    );
    let o = e.ok(&["install", "mike"]);
    assert!(
        o.stderr
            .contains("switch v2.10.0 -> code v2.16.0 (needed by mike)"),
        "{}",
        o.stderr
    );
    assert!(
        o.stderr.contains("system webkitgtk (for mike)"),
        "{}",
        o.stderr
    );
    assert_eq!(e.current("code"), "v2.16.0");
    assert_eq!(e.ok(&["mike"]).stdout.trim(), "Mike v0.4.1");
    assert!(e
        .prefix
        .join("xdg-data/applications/codelovesme-mike.desktop")
        .exists());

    // The legacy name installs the same release as its own package.
    e.ok(&["install", "mike-desktop"]);
    assert_eq!(e.ok(&["mike-desktop"]).stdout.trim(), "Mike v0.4.1");
    // Moving Code below what Mike needs is refused for both.
    let o = env_pin.fails(&["install", "code"]);
    assert!(
        o.stderr.contains("mike requires code >=2.12.1"),
        "{}",
        o.stderr
    );
    assert!(
        o.stderr.contains("mike-desktop requires code >=2.12.1"),
        "{}",
        o.stderr
    );
    assert_eq!(e.current("code"), "v2.16.0");
}

#[test]
fn an_install_from_an_older_cdlvsm_is_explicit_and_counts_as_a_dependent() {
    let e = Env::new("older");
    fake_code(&e, "v9.0.0");
    // Hand-built: what cdlvsm 0.4 left (no reason, no resolution record).
    let code = e.pkg("code").join("v9.0.0");
    fs::create_dir_all(&code).unwrap();
    fs::write(code.join("code"), "#!/bin/sh\necho old\n").unwrap();
    fs::set_permissions(code.join("code"), fs::Permissions::from_mode(0o755)).unwrap();
    std::os::unix::fs::symlink("v9.0.0", e.pkg("code").join("current")).unwrap();
    fs::write(e.pkg("code").join(".cdlvsm"), "pkg=code\nrepo=codelovesme/code\nasset_base=code-sdk\nenv_var=CDLVSM_CODE_VERSION\nlabel=sdk\nlink=0\n").unwrap();
    let ide = e.pkg("ide").join("v0.18.0");
    fs::create_dir_all(&ide).unwrap();
    fs::write(ide.join("ide"), "#!/bin/sh\n").unwrap();
    std::os::unix::fs::symlink("v0.18.0", e.pkg("ide").join("current")).unwrap();

    assert!(e.ok(&["autoremove"]).stdout.contains("Nothing to remove."));
    let o = e.fails(&["uninstall", "code"]);
    assert!(
        o.stderr.contains("ide requires code any version"),
        "{}",
        o.stderr
    );
    assert!(e.ok(&["list"]).stdout.contains("needed by ide"));
}

// --- platforms -------------------------------------------------------------------

#[test]
fn a_release_not_built_for_this_machine_says_so_and_changes_nothing() {
    let mut e = Env::new("platform");
    e.source("tool", "");
    e.publish("tool", "v1.0.0", "");

    // The archive for this machine's own platform installs.
    e.ok(&["install", "tool"]);
    assert_eq!(e.current("tool"), "v1.0.0");
    e.ok(&["uninstall", "tool"]);

    // The same release, asked for from a platform it has no archive for.
    e.extra
        .push(("CDLVSM_PLATFORM".into(), "aarch64-windows".into()));
    let o = e.fails(&["install", "tool"]);
    assert!(
        o.stderr.contains(&format!(
            "tool v1.0.0 is not built for aarch64-windows (built for: {}); nothing was changed",
            platform()
        )),
        "{}",
        o.stderr
    );
    assert!(!e.pkg("tool").join("v1.0.0").exists());
}
