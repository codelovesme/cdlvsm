//! Filesystem layout for cdlvsm-managed installs.
//!
//! Everything hangs off `$PREFIX` (default `$HOME/.local`):
//!
//!   $PREFIX/share/cdlvsm/packages/<pkg>/<version>/   extracted package
//!   $PREFIX/share/cdlvsm/packages/<pkg>/current      symlink -> active version
//!   $PREFIX/bin/cdlvsm-<pkg>                          shim -> current/<pkg>
//!   $PREFIX/bin/<pkg>                                 bare command (only with --link)
//!
//! On Windows `$PREFIX` defaults to `%LOCALAPPDATA%\cdlvsm`, binaries are
//! `<pkg>.exe`, `current` is a pointer file and a shim is `cdlvsm-<pkg>.cmd`
//! (see link.rs).

use std::path::PathBuf;

pub fn prefix() -> PathBuf {
    if let Some(p) = std::env::var_os("PREFIX") {
        return PathBuf::from(p);
    }
    if cfg!(windows) {
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            return PathBuf::from(local).join("cdlvsm");
        }
    }
    // Fall back to $HOME/.local. If HOME itself is unset (extremely unusual),
    // use ".local" relative to cwd rather than panicking — a clean best-effort.
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    home.join(".local")
}

pub fn bin_dir() -> PathBuf {
    prefix().join("bin")
}

pub fn packages_root() -> PathBuf {
    prefix().join("share").join("cdlvsm").join("packages")
}

pub fn package_dir(pkg: &str) -> PathBuf {
    packages_root().join(pkg)
}

pub fn current_link(pkg: &str) -> PathBuf {
    package_dir(pkg).join("current")
}

/// Per-package install metadata (`.cdlvsm` key=value file): how the package
/// was installed (repo, asset base, version-pin env var, tier label, link).
/// `upgrade` reads it to reuse the exact settings; `install`/`upgrade` rewrite
/// it. Lives at the package-dir level, so `uninstall`'s `rm_rf` removes it and
/// `list` (which only iterates subdirs) never sees it.
pub fn metadata_path(pkg: &str) -> PathBuf {
    package_dir(pkg).join(".cdlvsm")
}

/// The active version's directory, through `current`.
pub fn active_dir(pkg: &str) -> PathBuf {
    crate::link::resolve(&current_link(pkg))
}

/// A package's binary file name: `<pkg>`, or `<pkg>.exe` on Windows.
pub fn exe(pkg: &str) -> String {
    format!("{pkg}{}", std::env::consts::EXE_SUFFIX)
}

/// The binary cdlvsm dispatches to: `.../packages/<pkg>/current/<pkg>`.
/// Binary name == package name for every package cdlvsm manages.
pub fn dispatch_target(pkg: &str) -> PathBuf {
    active_dir(pkg).join(exe(pkg))
}
