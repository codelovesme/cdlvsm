//! Download/extract seam.
//!
//! Shells out to `curl`/`tar` rather than pulling in HTTP/archive crates —
//! keeps the dependency set empty and mirrors the proven shell prototype 1:1.
//! Kept behind these two functions so the implementation can be swapped (or
//! faked in tests) without touching install logic.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::error::{fail, Result};

/// Assert an external tool is on PATH, or fail cleanly.
pub fn need(tool: &str) -> Result<()> {
    let found = Command::new("sh")
        .arg("-c")
        .arg(format!("command -v {tool} >/dev/null 2>&1", tool = tool))
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !found {
        return fail(format!("'{tool}' is required but not found on PATH."));
    }
    Ok(())
}

/// Fetch the latest release tag for `owner/repo` via the GitHub API.
///
/// Deliberately the same grep/sed extraction the shell prototype used — not a
/// JSON dependency. Good enough for GitHub's stable `"tag_name": "..."` field.
pub fn latest_tag(repo: &str) -> Result<String> {
    let url = format!("https://api.github.com/repos/{repo}/releases/latest");
    let out = Command::new("curl")
        .args(["-fsSL", &url])
        .output()
        .map_err(|e| crate::error::CdlvsmError(format!("failed to run curl: {e}")))?;
    if !out.status.success() {
        return fail(format!("could not fetch latest release info for {repo}"));
    }
    let body = String::from_utf8_lossy(&out.stdout);
    for line in body.lines() {
        if let Some(idx) = line.find("\"tag_name\"") {
            // ..."tag_name": "v0.3.0",...
            let rest = &line[idx..];
            if let Some(colon) = rest.find(':') {
                let after = &rest[colon + 1..];
                if let Some(start) = after.find('"') {
                    let tail = &after[start + 1..];
                    if let Some(end) = tail.find('"') {
                        let tag = tail[..end].trim().to_string();
                        if !tag.is_empty() {
                            return Ok(tag);
                        }
                    }
                }
            }
        }
    }
    fail(format!(
        "could not determine the latest release version for {repo}"
    ))
}

pub fn download(url: &str, dest: &Path) -> Result<()> {
    let status = Command::new("curl")
        .args(["-fsSL", url, "-o"])
        .arg(dest)
        .status()
        .map_err(|e| crate::error::CdlvsmError(format!("failed to run curl: {e}")))?;
    if !status.success() {
        return fail(format!("download failed: {url}"));
    }
    Ok(())
}

pub fn extract(tarball: &Path, into: &Path) -> Result<()> {
    let status = Command::new("tar")
        .arg("-xzf")
        .arg(tarball)
        .arg("-C")
        .arg(into)
        .status()
        .map_err(|e| crate::error::CdlvsmError(format!("failed to run tar: {e}")))?;
    if !status.success() {
        return fail(format!("extraction failed: {}", tarball.display()));
    }
    Ok(())
}

/// One asset attached to a release, with GitHub's published digest when the
/// release listing carries one (`"digest": "sha256:…"`).
pub struct Asset {
    pub name: String,
    pub sha256: Option<String>,
}

/// The assets attached to release `tag` of `owner/repo`.
///
/// `None` when the listing can't be fetched (offline, rate-limited, private
/// repo) — callers then fall back to the conventional constructed name and let
/// the download itself surface the error.
///
/// Same grep-style extraction as `latest_tag`: `browser_download_url` appears
/// only inside the assets array, so its basename is the asset name; the
/// `digest` field comes earlier in the same asset object.
pub fn release_assets(repo: &str, tag: &str) -> Option<Vec<Asset>> {
    let url = format!("https://api.github.com/repos/{repo}/releases/tags/{tag}");
    let out = Command::new("curl").args(["-fsSL", &url]).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let body = String::from_utf8_lossy(&out.stdout);
    let mut assets = Vec::new();
    let mut digest: Option<String> = None;
    for line in body.lines() {
        if let Some(value) = json_string(line, "\"digest\"") {
            digest = value.strip_prefix("sha256:").map(str::to_ascii_lowercase);
            continue;
        }
        let Some(value) = json_string(line, "\"browser_download_url\"") else {
            continue;
        };
        if let Some(name) = value.rsplit('/').next() {
            if !name.is_empty() {
                assets.push(Asset {
                    name: name.to_string(),
                    sha256: digest.take(),
                });
            }
        }
        digest = None;
    }
    if assets.is_empty() {
        None
    } else {
        Some(assets)
    }
}

/// The string value of `"key": "value"` on this line, if it is there.
fn json_string<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let rest = &line[line.find(key)?..];
    let after = &rest[rest.find(':')? + 1..];
    let tail = &after[after.find('"')? + 1..];
    Some(&tail[..tail.find('"')?])
}

// --- local releases ----------------------------------------------------------
//
// `CDLVSM_LOCAL_RELEASES=<dir>` replaces GitHub with a directory laid out
// like it: `<dir>/<owner>/<repo>/latest` (a tag), `<dir>/<owner>/<repo>/<tag>/
// <asset>` and, optionally, `<asset>.sha256` beside it. It is how locally
// staged packages (never published) and isolated exercises are installed; it
// is not a registry, and nothing is fetched from the network while it is set.

pub fn local_releases() -> Option<PathBuf> {
    match std::env::var_os("CDLVSM_LOCAL_RELEASES") {
        Some(v) if !v.is_empty() => Some(PathBuf::from(v)),
        _ => None,
    }
}

fn local_assets(dir: &Path) -> Option<Vec<Asset>> {
    // A release directory that is not there is a release with no assets.
    let mut assets: Vec<Asset> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| !n.ends_with(".sha256"))
        .map(|name| {
            let sha256 = fs::read_to_string(dir.join(format!("{name}.sha256")))
                .ok()
                .and_then(|t| t.split_whitespace().next().map(str::to_ascii_lowercase));
            Asset { name, sha256 }
        })
        .collect();
    assets.sort_by(|a, b| a.name.cmp(&b.name));
    Some(assets)
}

/// The assets of a release: the local release directory's when one is set,
/// else GitHub's (`release_assets`).
pub fn list_assets(repo: &str, tag: &str) -> Option<Vec<Asset>> {
    match local_releases() {
        Some(dir) => local_assets(&dir.join(repo).join(tag)),
        None => release_assets(repo, tag),
    }
}

/// The latest release tag: GitHub's, or the local release directory's.
pub fn latest_release(repo: &str) -> Result<String> {
    match local_releases() {
        Some(dir) => {
            let path = dir.join(repo).join("latest");
            match fs::read_to_string(&path) {
                Ok(t) if !t.trim().is_empty() => Ok(t.trim().to_string()),
                _ => fail(format!(
                    "no latest release of {repo} in the local releases ({} is missing)",
                    path.display()
                )),
            }
        }
        None => latest_tag(repo),
    }
}

/// Download `asset` of release `tag` into `dest`.
pub fn fetch_asset(repo: &str, tag: &str, asset: &str, dest: &Path) -> Result<String> {
    match local_releases() {
        Some(dir) => {
            let from = dir.join(repo).join(tag).join(asset);
            fs::copy(&from, dest).map_err(|e| {
                crate::error::CdlvsmError(format!("download failed: {}: {e}", from.display()))
            })?;
            Ok(from.display().to_string())
        }
        None => {
            let url = format!("https://github.com/{repo}/releases/download/{tag}/{asset}");
            eprintln!("Downloading {url}...");
            download(&url, dest)?;
            Ok(url)
        }
    }
}

/// The command that hashes a file: coreutils' `sha256sum` (Linux), else
/// `shasum -a 256` (macOS ships Perl's `shasum`, not coreutils). Both print
/// `<hash>  <path>`.
fn sha256_command() -> Option<(&'static str, &'static [&'static str])> {
    if need("sha256sum").is_ok() {
        Some(("sha256sum", &[]))
    } else if need("shasum").is_ok() {
        Some(("shasum", &["-a", "256"]))
    } else {
        None
    }
}

/// Fail cleanly when neither hashing command is on PATH.
pub fn need_sha256() -> Result<()> {
    match sha256_command() {
        Some(_) => Ok(()),
        None => fail("'sha256sum' or 'shasum' is required but neither is on PATH."),
    }
}

/// The sha256 of a file, through `sha256sum` or `shasum -a 256`.
pub fn sha256_file(path: &Path) -> Result<String> {
    let Some((tool, args)) = sha256_command() else {
        return fail("'sha256sum' or 'shasum' is required but neither is on PATH.");
    };
    let out = Command::new(tool)
        .args(args)
        .arg(path)
        .output()
        .map_err(|e| crate::error::CdlvsmError(format!("failed to run {tool}: {e}")))?;
    let text = String::from_utf8_lossy(&out.stdout);
    match text.split_whitespace().next() {
        Some(hash) if out.status.success() && hash.len() == 64 => Ok(hash.to_string()),
        _ => fail(format!("could not hash {}", path.display())),
    }
}

// --- shared install-flow helpers --------------------------------------------
//
// Used by both `package.rs` (installing/upgrading packages) and `update.rs`
// (updating cdlvsm itself) — the download → extract → locate-binary sequence
// is identical for both.

/// This machine's platform as release archives name it, `<arch>-<os>`:
/// `x86_64-linux`, `aarch64-linux`, `aarch64-macos`, `x86_64-macos`,
/// `x86_64-windows`, `aarch64-windows`. One name for every package.
///
/// It is the platform this cdlvsm was built for — each platform gets its own
/// build — so a cdlvsm never picks another machine's archives.
/// `CDLVSM_PLATFORM` overrides it, for tests and for trying a release's
/// archive names from another machine.
pub fn platform_name() -> Result<String> {
    if let Ok(p) = std::env::var("CDLVSM_PLATFORM") {
        if !p.is_empty() {
            return Ok(p);
        }
    }
    let os = match std::env::consts::OS {
        os @ ("linux" | "macos" | "windows") => os,
        other => {
            return fail(format!(
                "cdlvsm has no prebuilt packages for the '{other}' operating system"
            ))
        }
    };
    let arch = match std::env::consts::ARCH {
        arch @ ("x86_64" | "aarch64") => arch,
        other => {
            return fail(format!(
                "cdlvsm has no prebuilt packages for the '{other}' processor"
            ))
        }
    };
    Ok(format!("{arch}-{os}"))
}

/// The platforms a release builds `<base>-<tag>-…` for, from its asset names.
pub fn platforms_in<'a>(assets: &'a [Asset], base: &str, tag: &str) -> Vec<&'a str> {
    let prefix = format!("{base}-{tag}-");
    let mut found: Vec<&str> = assets
        .iter()
        .filter_map(|a| a.name.strip_prefix(&prefix))
        .filter_map(|rest| {
            rest.strip_suffix(".tar.gz")
                .or_else(|| rest.strip_suffix(".zip"))
        })
        .filter(|p| {
            p.split_once('-')
                .is_some_and(|(arch, os)| !arch.is_empty() && !os.contains('-'))
        })
        .collect();
    found.sort();
    found.dedup();
    found
}

fn run_capture(cmd: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(cmd).args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

pub fn mktemp() -> Result<PathBuf> {
    let s = run_capture("mktemp", &["-d"])
        .ok_or_else(|| crate::error::CdlvsmError("mktemp failed".into()))?;
    Ok(PathBuf::from(s))
}

pub struct TmpGuard(pub PathBuf);
impl Drop for TmpGuard {
    fn drop(&mut self) {
        rm_rf(&self.0);
    }
}

fn rm_rf(p: &Path) {
    let _ = fs::remove_dir_all(p);
    let _ = fs::remove_file(p);
}

/// Locate the extracted stage directory: the one named exactly after the asset
/// (`stem`), else — tarball dir names haven't always tracked the asset name —
/// any `<prefix>-*` directory.
pub fn find_stage(tmp: &Path, stem: &str, prefix: &str) -> Result<PathBuf> {
    let exact = tmp.join(stem);
    if exact.is_dir() {
        return Ok(exact);
    }
    let prefix = format!("{prefix}-");
    let entries = fs::read_dir(tmp)
        .map_err(|e| crate::error::CdlvsmError(format!("read {}: {e}", tmp.display())))?;
    for entry in entries.flatten() {
        if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with(&prefix) {
                return Ok(entry.path());
            }
        }
    }
    fail(format!(
        "unexpected archive layout — no {stem}/ or {prefix}* directory found."
    ))
}

pub fn make_executable(p: &Path) -> Result<()> {
    let mut perms = fs::metadata(p)
        .map_err(|e| crate::error::CdlvsmError(format!("stat {}: {e}", p.display())))?
        .permissions();
    perms.set_mode(perms.mode() | 0o755);
    fs::set_permissions(p, perms)
        .map_err(|e| crate::error::CdlvsmError(format!("chmod {}: {e}", p.display())))
}
