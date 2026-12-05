//! Pointers: a package's `current` version, a dependency binding, a shim.
//!
//! On Unix each is a symlink. On Windows creating a symlink needs Developer
//! Mode or an administrator, which an ordinary user installing a tool does
//! not have, so there:
//!
//! - a pointer (`current`, a binding) is a small file holding its target,
//!   read back by `read` and followed by `resolve`;
//! - a shim is `cdlvsm-<pkg>.cmd`, which runs the active version's
//!   `<pkg>.exe` and is written again whenever the active version moves.
//!
//! Both are replaced by renaming a new one over the old, as symlinks are.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

#[cfg(not(unix))]
const POINTER: &str = "cdlvsm-pointer\n";
#[cfg(not(unix))]
const SHIM_MARK: &str = "rem cdlvsm shim for ";

/// Make `link` point at `target` (which, as with a symlink, may be relative
/// to `link`'s directory).
pub fn create(target: &Path, link: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link)
    }
    #[cfg(not(unix))]
    {
        fs::write(link, format!("{POINTER}{}\n", target.display()))
    }
}

/// The target `link` was created with.
pub fn read(link: &Path) -> io::Result<PathBuf> {
    #[cfg(unix)]
    {
        fs::read_link(link)
    }
    #[cfg(not(unix))]
    {
        let text = fs::read_to_string(link)?;
        match text.strip_prefix(POINTER).map(str::trim_end) {
            Some(target) if !target.is_empty() => Ok(PathBuf::from(target)),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "not a cdlvsm pointer",
            )),
        }
    }
}

/// The path a directory pointer leads to. On Unix the system follows the
/// symlink itself, so this is `path` unchanged.
pub fn resolve(path: &Path) -> PathBuf {
    #[cfg(unix)]
    {
        path.to_path_buf()
    }
    #[cfg(not(unix))]
    {
        match read(path) {
            Ok(t) if t.is_absolute() => resolve(&t),
            Ok(t) => resolve(&path.parent().unwrap_or(Path::new(".")).join(t)),
            Err(_) => path.to_path_buf(),
        }
    }
}

/// The file name of a shim called `name` (`cdlvsm-code`, or the bare
/// `code` of `--link`): itself on Unix, `<name>.cmd` on Windows.
pub fn shim_name(name: &str) -> String {
    if cfg!(unix) {
        name.to_string()
    } else {
        format!("{name}.cmd")
    }
}

/// The text of a Windows shim running `program` with the shim's arguments,
/// handing back its exit code. Marked with the package directory it belongs
/// to, which is how `points_into` knows it as cdlvsm's own.
#[cfg(not(unix))]
pub fn shim_text(pkg_dir: &Path, program: &Path) -> String {
    format!(
        "@echo off\r\n{SHIM_MARK}{}\r\n\"{}\" %*\r\nexit /b %errorlevel%\r\n",
        pkg_dir.display(),
        program.display()
    )
}

/// Whether `path` is a pointer or shim of cdlvsm's leading inside `dir`.
pub fn points_into(path: &Path, dir: &Path) -> bool {
    #[cfg(unix)]
    {
        let Ok(target) = fs::read_link(path) else {
            return false;
        };
        let resolved = if target.is_absolute() {
            target
        } else {
            path.parent().unwrap_or(Path::new(".")).join(target)
        };
        if resolved.starts_with(dir) {
            return true;
        }
        let canon = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
        fs::canonicalize(&resolved).is_ok_and(|r| r.starts_with(&canon))
    }
    #[cfg(not(unix))]
    {
        if let Ok(target) = read(path) {
            return target.starts_with(dir);
        }
        fs::read_to_string(path).is_ok_and(|text| {
            text.lines()
                .find_map(|l| l.strip_prefix(SHIM_MARK))
                .is_some_and(|owner| Path::new(owner.trim_end()).starts_with(dir))
        })
    }
}
