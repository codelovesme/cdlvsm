//! Self-update: replace the running `cdlvsm` binary with the latest (or
//! pinned) release from GitHub, in place.
//!
//! Unlike a package (see package.rs), cdlvsm itself isn't installed under
//! `packages/<pkg>/<version>/current` — `install.sh` copies the binary
//! straight to `$PREFIX/bin/cdlvsm`. So `update` downloads the new binary and
//! renames it over the running executable's own path: on Linux and macOS that's safe
//! even while it's executing — the kernel keeps the old (now-unlinked) inode
//! alive via this process's mapped pages, and the new file takes effect on
//! the next invocation. No shell restart needed.

use std::fs;

use crate::download::{
    download, extract, find_stage, latest_tag, make_executable, mktemp, need, need_sha256,
    platform_name, platforms_in, release_assets, sha256_file, TmpGuard,
};
use crate::error::{fail, Result};

const REPO: &str = "codelovesme/cdlvsm";
const ENV_VAR: &str = "CDLVSM_CLI_VERSION";

pub fn update() -> Result<()> {
    need("curl")?;
    need("tar")?;
    let platform = platform_name()?;

    let current_version = concat!("v", env!("CARGO_PKG_VERSION"));
    let tag = match std::env::var(ENV_VAR) {
        Ok(v) if !v.is_empty() => v,
        _ => {
            eprintln!("Fetching latest release info...");
            latest_tag(REPO)?
        }
    };

    if tag == current_version {
        println!("cdlvsm is already up to date ({tag})");
        return Ok(());
    }

    let asset = format!("cdlvsm-{tag}-{platform}.tar.gz");
    let mut expected = None;
    if let Some(assets) = release_assets(REPO, &tag) {
        match assets.iter().find(|a| a.name == asset) {
            Some(found) => expected = found.sha256.clone(),
            None => {
                let built = platforms_in(&assets, "cdlvsm", &tag);
                if !built.is_empty() {
                    return fail(format!(
                        "cdlvsm {tag} is not built for {platform} (built for: {}); nothing was replaced",
                        built.join(", ")
                    ));
                }
                let names: Vec<&str> = assets.iter().map(|a| a.name.as_str()).collect();
                return fail(format!(
                    "release {tag} of {REPO} has no asset named '{asset}'.\nAvailable assets: {}",
                    names.join(", ")
                ));
            }
        }
    }

    let url = format!("https://github.com/{REPO}/releases/download/{tag}/{asset}");

    let tmp = mktemp()?;
    let _guard = TmpGuard(tmp.clone());
    let tarball = tmp.join(&asset);
    if expected.is_some() {
        need_sha256()?;
    }
    eprintln!("Downloading {url}...");
    download(&url, &tarball)?;
    if let Some(expected) = expected {
        let actual = sha256_file(&tarball)?;
        if actual != expected {
            return fail(format!(
                "{asset} does not match its published sha256 (expected {expected}, got {actual}); nothing was replaced"
            ));
        }
    }
    extract(&tarball, &tmp)?;

    let stage = find_stage(&tmp, &format!("cdlvsm-{tag}"), "cdlvsm")?;
    let exe = crate::paths::exe("cdlvsm");
    let new_bin = stage.join(&exe);
    if !new_bin.exists() {
        return fail(format!(
            "unexpected archive layout — no '{exe}' binary in {}",
            stage.display()
        ));
    }
    make_executable(&new_bin)?;

    let current_exe = std::env::current_exe().map_err(|e| {
        crate::error::CdlvsmError(format!("could not determine own executable path: {e}"))
    })?;
    let parent = current_exe.parent().ok_or_else(|| {
        crate::error::CdlvsmError(format!("no parent directory for {}", current_exe.display()))
    })?;

    // Stage the new binary next to the old one, then rename over it: the
    // rename is atomic and same-filesystem, and safe to do to a file that's
    // currently executing.
    let staged = parent.join(".cdlvsm-update.tmp");
    fs::copy(&new_bin, &staged)
        .map_err(|e| crate::error::CdlvsmError(format!("copy new binary into place: {e}")))?;
    make_executable(&staged)?;
    // Windows will not replace a running .exe, but it will rename one: the
    // old binary steps aside first, and is removed by the next update.
    if cfg!(windows) {
        let old = parent.join(".cdlvsm-old.exe");
        let _ = fs::remove_file(&old);
        fs::rename(&current_exe, &old).map_err(|e| {
            let _ = fs::remove_file(&staged);
            crate::error::CdlvsmError(format!("move {} aside: {e}", current_exe.display()))
        })?;
    }
    fs::rename(&staged, &current_exe).map_err(|e| {
        crate::error::CdlvsmError(format!("replace {}: {e}", current_exe.display()))
    })?;

    eprintln!();
    eprintln!("Updated cdlvsm {current_version} -> {tag}");
    Ok(())
}
