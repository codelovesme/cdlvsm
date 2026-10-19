//! Per-user services: the generic contract between cdlvsm and a package
//! that runs as one.
//!
//! A release declaring `service=<launcher>` ships that launcher, which
//! implements these verbs (and owns how its unit is written):
//!
//! | verb             | meaning                                             |
//! |------------------|-----------------------------------------------------|
//! | `install-unit`   | register (and enable) its systemd user unit         |
//! | `uninstall-unit` | stop, disable and remove that unit                  |
//! | `start` `stop` `restart` | the obvious                                 |
//! | `status`         | exit 0 when running, 3 when not                     |
//!
//! cdlvsm runs `install-unit` after the package becomes active (and again
//! after an upgrade, followed by `restart` if it was running), and
//! `uninstall-unit` before the package is removed; if either fails, the
//! package is kept, usable, and the removal can be retried. It does not start a
//! freshly installed service, and none of this pairs a device, signs anyone
//! in or grants a command: that stays with the service and its clients.
//! Without a reachable systemd user manager nothing is registered and cdlvsm
//! says so; it never reports a unit it could not write.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::error::{fail, Result};
use crate::manifest::PackageInfo;

pub const VERBS: &[&str] = &[
    "start",
    "stop",
    "restart",
    "status",
    "install-unit",
    "uninstall-unit",
];

pub enum Manager {
    Available { linger: Option<bool> },
    Unavailable(String),
}

pub fn user_manager() -> Manager {
    let probe = Command::new("systemctl")
        .args(["--user", "show-environment"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output();
    match probe {
        Err(_) => Manager::Unavailable("systemctl is not installed (no systemd)".into()),
        Ok(out) if !out.status.success() => {
            let why = String::from_utf8_lossy(&out.stderr);
            Manager::Unavailable(format!(
                "no systemd user manager is reachable from this session ({})",
                why.lines()
                    .next()
                    .unwrap_or("systemctl --user failed")
                    .trim()
            ))
        }
        Ok(_) => {
            let uid = Command::new("id")
                .arg("-u")
                .output()
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .unwrap_or_default();
            let linger = Command::new("loginctl")
                .args(["show-user", &uid, "-p", "Linger", "--value"])
                .stderr(Stdio::null())
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).trim() == "yes");
            Manager::Available { linger }
        }
    }
}

pub fn launcher(dir: &Path, info: &PackageInfo) -> Option<PathBuf> {
    info.service.as_ref().map(|l| dir.join(l))
}

pub fn run(launcher: &Path, verb: &str) -> Result<i32> {
    let status = Command::new(launcher)
        .arg(verb)
        .stdin(Stdio::null())
        .status()
        .map_err(|e| {
            crate::error::CdlvsmError(format!("failed to run {} {verb}: {e}", launcher.display()))
        })?;
    Ok(status.code().unwrap_or(1))
}

pub fn running(launcher: &Path) -> bool {
    Command::new(launcher)
        .arg("status")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Register the service after `pkg` became active; restart it if it was
/// running before (an upgrade). Returns an error only when the package's
/// own registration failed.
pub fn register(pkg: &str, launcher: &Path, was_running: bool) -> Result<()> {
    match user_manager() {
        Manager::Unavailable(why) => {
            eprintln!(
                "note: {pkg}'s user service was not registered: {why}.\n      \
                 Start it yourself with `cdlvsm service {pkg} start` (not supervised, not started at boot)."
            );
            Ok(())
        }
        Manager::Available { linger } => {
            if run(launcher, "install-unit")? != 0 {
                return fail(format!(
                    "{pkg} is installed, but registering its user service failed; \
                     retry with `cdlvsm service {pkg} install-unit`"
                ));
            }
            if was_running && run(launcher, "restart")? != 0 {
                return fail(format!(
                    "{pkg} is installed, but restarting its service failed; see `cdlvsm service {pkg} status`"
                ));
            }
            match linger {
                Some(false) => eprintln!(
                    "note: lingering is off for this user: {pkg} runs while you are logged in and \
                     stops at logout (`loginctl enable-linger` keeps it running and starts it at boot)."
                ),
                None => eprintln!("note: could not read this user's linger setting (loginctl)."),
                Some(true) => {}
            }
            if !was_running {
                eprintln!(
                    "{pkg}'s service is registered, not started: `cdlvsm service {pkg} start`."
                );
            }
            Ok(())
        }
    }
}

/// Stop the service and remove its unit before its package goes away. A
/// detached instance (started without a unit) is stopped too: its files are
/// about to be deleted. Fails — so the caller keeps the package, still
/// usable, for a retry — when `stop` or `uninstall-unit` fails. A launcher
/// that is gone cannot be asked; that is reported and removal goes on.
pub fn unregister(pkg: &str, launcher: &Path) -> Result<()> {
    if !launcher.exists() {
        eprintln!(
            "warning: {pkg}'s service launcher {} is missing: its service could not be stopped \
             or its unit removed; check `systemctl --user list-unit-files`",
            launcher.display()
        );
        return Ok(());
    }
    let kept = "nothing was removed; it is still installed. Fix that and retry the removal";
    if running(launcher) && run(launcher, "stop")? != 0 {
        return fail(format!(
            "{pkg}'s service did not stop (`{} stop` failed); {kept}",
            launcher.display()
        ));
    }
    if let Manager::Available { .. } = user_manager() {
        if run(launcher, "uninstall-unit")? != 0 {
            return fail(format!(
                "removing {pkg}'s user unit failed (`{} uninstall-unit`); {kept}",
                launcher.display()
            ));
        }
    }
    Ok(())
}
