//! Download/extract seam.
//!
//! Shells out to `curl`/`tar` rather than pulling in HTTP/archive crates —
//! keeps the dependency set empty and mirrors the proven shell prototype 1:1.
//! Kept behind these two functions so the implementation can be swapped (or
//! faked in tests) without touching install logic.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::error::{fail, Result};

/// Whether an external tool is on PATH (as `<tool>.exe` on Windows, where
/// curl and tar ship with the system since Windows 10).
fn on_path(tool: &str) -> bool {
    let file = format!("{tool}{}", std::env::consts::EXE_SUFFIX);
    std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join(&file).is_file()))
}

/// The program to run for `curl` or `tar`. On Windows, the system's own
/// (System32, since Windows 10): another `tar` earlier on PATH — Git's GNU
/// tar, say — reads `C:\...` as a remote host.
pub fn program(tool: &str) -> PathBuf {
    if cfg!(windows) {
        if let Some(root) = std::env::var_os("SystemRoot") {
            let system = PathBuf::from(root)
                .join("System32")
                .join(format!("{tool}.exe"));
            if system.is_file() {
                return system;
            }
        }
    }
    PathBuf::from(tool)
}

/// Assert an external tool is on PATH, or fail cleanly.
pub fn need(tool: &str) -> Result<()> {
    if !on_path(tool) && !program(tool).is_absolute() {
        return fail(format!("'{tool}' is required but not found on PATH."));
    }
    Ok(())
}

/// The latest release tag for `owner/repo`: from the GitHub API, else from
/// where `github.com/<repo>/releases/latest` redirects.
///
/// The API allows 60 unauthenticated requests an hour per address, which
/// machines sharing one (an office, CI runners) run out of; the web page
/// has no such limit, and redirects to `…/releases/tag/<tag>`.
pub fn latest_tag(repo: &str) -> Result<String> {
    if let Some(tag) = latest_tag_api(repo) {
        return Ok(tag);
    }
    let url = format!("https://github.com/{repo}/releases/latest");
    let out = Command::new(program("curl"))
        .args(["-sSLI", "-w", "\n%{url_effective}\n", &url])
        .output()
        .map_err(|e| crate::error::CdlvsmError(format!("failed to run curl: {e}")))?;
    let text = String::from_utf8_lossy(&out.stdout);
    let tag = text
        .lines()
        .rev()
        .find_map(|l| l.trim().rsplit_once("/releases/tag/"))
        .map(|(_, tag)| tag.to_string())
        .filter(|t| !t.is_empty() && !t.contains('/'));
    match tag {
        Some(tag) if out.status.success() => Ok(tag),
        _ => fail(format!("could not fetch latest release info for {repo}")),
    }
}

/// Deliberately the same grep/sed extraction the shell prototype used — not a
/// JSON dependency. Good enough for GitHub's stable `"tag_name": "..."` field.
fn latest_tag_api(repo: &str) -> Option<String> {
    let url = format!("https://api.github.com/repos/{repo}/releases/latest");
    let out = Command::new(program("curl"))
        .args(["-fsSL", &url])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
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
                            return Some(tag);
                        }
                    }
                }
            }
        }
    }
    None
}

pub fn download(url: &str, dest: &Path) -> Result<()> {
    let status = Command::new(program("curl"))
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
    let status = Command::new(program("tar"))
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
    release_assets_api(repo, tag).or_else(|| release_assets_page(repo, tag))
}

/// The asset names from the release's web page, when the API is out of
/// requests (see `latest_tag`). It carries no digests: those archives are
/// downloaded unchecked, as when no listing could be had at all.
fn release_assets_page(repo: &str, tag: &str) -> Option<Vec<Asset>> {
    let url = format!("https://github.com/{repo}/releases/expanded_assets/{tag}");
    let out = Command::new(program("curl"))
        .args(["-fsSL", &url])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let body = String::from_utf8_lossy(&out.stdout);
    let marker = format!("href=\"/{repo}/releases/download/{tag}/");
    let mut assets: Vec<Asset> = body
        .split(&marker)
        .skip(1)
        .filter_map(|rest| rest.split('"').next())
        .filter(|name| !name.is_empty() && !name.contains('/'))
        .map(|name| Asset {
            name: name.to_string(),
            sha256: None,
        })
        .collect();
    assets.dedup_by(|a, b| a.name == b.name);
    (!assets.is_empty()).then_some(assets)
}

fn release_assets_api(repo: &str, tag: &str) -> Option<Vec<Asset>> {
    let url = format!("https://api.github.com/repos/{repo}/releases/tags/{tag}");
    let out = Command::new(program("curl"))
        .args(["-fsSL", &url])
        .output()
        .ok()?;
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

/// The command that hashes a file: Windows' own `certutil -hashfile` there
/// (a `sha256sum` from Git on PATH escapes a `\` path, prefixing its output
/// with a backslash), else coreutils' `sha256sum` (Linux), else `shasum -a
/// 256` (macOS ships Perl's `shasum`, not coreutils). The hash is the first
/// 64-hex-digit word of what each prints.
fn sha256_command() -> Option<(&'static str, &'static [&'static str])> {
    if cfg!(windows) {
        return on_path("certutil").then_some(("certutil", &["-hashfile"]));
    }
    if on_path("sha256sum") {
        Some(("sha256sum", &[]))
    } else if on_path("shasum") {
        Some(("shasum", &["-a", "256"]))
    } else {
        None
    }
}

/// Fail cleanly when neither hashing command is on PATH.
pub fn need_sha256() -> Result<()> {
    match sha256_command() {
        Some(_) => Ok(()),
        None => fail(
            "'sha256sum', 'shasum' or 'certutil' is required to check downloads; none is on PATH.",
        ),
    }
}

/// The sha256 of a file, through `sha256sum` or `shasum -a 256`.
pub fn sha256_file(path: &Path) -> Result<String> {
    let Some((tool, args)) = sha256_command() else {
        return fail(
            "'sha256sum', 'shasum' or 'certutil' is required to check downloads; none is on PATH.",
        );
    };
    let mut command = Command::new(tool);
    command.args(args).arg(path);
    if tool == "certutil" {
        command.arg("SHA256");
    }
    let out = command
        .output()
        .map_err(|e| crate::error::CdlvsmError(format!("failed to run {tool}: {e}")))?;
    let text = String::from_utf8_lossy(&out.stdout);
    let hash = text
        .split_whitespace()
        .find(|w| w.len() == 64 && w.chars().all(|c| c.is_ascii_hexdigit()));
    match hash {
        Some(hash) if out.status.success() => Ok(hash.to_ascii_lowercase()),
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

/// A fresh, empty directory under the system's temporary directory.
pub fn mktemp() -> Result<PathBuf> {
    use std::sync::atomic::{AtomicU32, Ordering};
    static N: AtomicU32 = AtomicU32::new(0);
    let base = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    for _ in 0..100 {
        let n = N.fetch_add(1, Ordering::Relaxed);
        let dir = base.join(format!("cdlvsm-{}-{nanos:x}-{n}", std::process::id()));
        match fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return fail(format!("mkdir {}: {e}", dir.display())),
        }
    }
    fail(format!(
        "could not make a temporary directory in {}",
        base.display()
    ))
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

/// Set the exec bit (Unix); Windows runs any `.exe`.
#[cfg(not(unix))]
pub fn make_executable(p: &Path) -> Result<()> {
    fs::metadata(p)
        .map(|_| ())
        .map_err(|e| crate::error::CdlvsmError(format!("stat {}: {e}", p.display())))
}

#[cfg(unix)]
pub fn make_executable(p: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mut perms = fs::metadata(p)
        .map_err(|e| crate::error::CdlvsmError(format!("stat {}: {e}", p.display())))?
        .permissions();
    perms.set_mode(perms.mode() | 0o755);
    fs::set_permissions(p, perms)
        .map_err(|e| crate::error::CdlvsmError(format!("chmod {}: {e}", p.display())))
}
