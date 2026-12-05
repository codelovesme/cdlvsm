//! The install path on every platform cdlvsm ships for — Linux, macOS and
//! Windows — with no shell scripts and no symlinks made by the test, so the
//! same checks run on all of them.
//!
//! The package installed here is a real program: a copy of the cdlvsm
//! binary under test, released as `tool` from a local release directory
//! (`CDLVSM_LOCAL_RELEASES`). Run through its shim or `cdlvsm tool …`, it
//! answers as cdlvsm would, which shows the arguments, the environment
//! (PREFIX) and the exit code all arrive.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_cdlvsm")
}

/// This machine's archive platform, `<arch>-<os>`.
fn platform() -> String {
    format!("{}-{}", std::env::consts::ARCH, std::env::consts::OS)
}

/// A shim's file name: `name`, or `name.cmd` on Windows.
fn shim(name: &str) -> String {
    if cfg!(windows) {
        format!("{name}.cmd")
    } else {
        name.to_string()
    }
}

/// `curl`/`tar`/… as cdlvsm runs them: Windows' own System32 copy there.
fn program(tool: &str) -> PathBuf {
    if cfg!(windows) {
        let root = std::env::var_os("SystemRoot").expect("SystemRoot");
        return PathBuf::from(root)
            .join("System32")
            .join(format!("{tool}.exe"));
    }
    PathBuf::from(tool)
}

fn sha256(path: &Path) -> String {
    let out = if cfg!(windows) {
        Command::new("certutil")
            .arg("-hashfile")
            .arg(path)
            .arg("SHA256")
            .output()
    } else {
        Command::new("sha256sum").arg(path).output().or_else(|_| {
            Command::new("shasum")
                .args(["-a", "256"])
                .arg(path)
                .output()
        })
    }
    .unwrap();
    assert!(out.status.success(), "hash {}", path.display());
    String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .find(|w| w.len() == 64 && w.chars().all(|c| c.is_ascii_hexdigit()))
        .expect("a sha256 in the output")
        .to_ascii_lowercase()
}

struct Env {
    root: PathBuf,
    prefix: PathBuf,
    releases: PathBuf,
}

struct Out {
    code: i32,
    all: String,
}

fn out(o: Output) -> Out {
    Out {
        code: o.status.code().unwrap_or(-1),
        all: format!(
            "{}{}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        ),
    }
}

impl Env {
    fn new(tag: &str) -> Env {
        let root = std::env::temp_dir().join(format!("cdlvsm_pf_{}_{tag}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let prefix = root.join("prefix");
        let releases = root.join("releases");
        fs::create_dir_all(&prefix).unwrap();
        fs::create_dir_all(releases.join("packages")).unwrap();
        fs::write(
            releases.join("packages").join("tool.source"),
            "repo=sample/tool\n",
        )
        .unwrap();
        Env {
            root,
            prefix,
            releases,
        }
    }

    fn env(&self, cmd: &mut Command) {
        cmd.env("PREFIX", &self.prefix)
            .env("CDLVSM_LOCAL_RELEASES", &self.releases)
            .env("CDLVSM_NO_SYSTEM_INSTALL", "1")
            .env("XDG_DATA_HOME", self.prefix.join("xdg-data"))
            .env_remove("CDLVSM_PLATFORM")
            .env_remove("CDLVSM_TOOL_VERSION");
    }

    fn cdlvsm(&self, args: &[&str], extra: &[(&str, &str)]) -> Out {
        let mut cmd = Command::new(bin());
        cmd.args(args);
        self.env(&mut cmd);
        cmd.envs(extra.iter().copied());
        out(cmd.output().unwrap())
    }

    fn ok(&self, args: &[&str]) -> Out {
        let o = self.cdlvsm(args, &[]);
        assert_eq!(o.code, 0, "cdlvsm {args:?}:\n{}", o.all);
        o
    }

    /// Run a shim in `bin/` the way a user's shell would.
    fn shim(&self, name: &str, args: &[&str]) -> Out {
        let mut cmd = Command::new(self.prefix.join("bin").join(shim(name)));
        cmd.args(args);
        self.env(&mut cmd);
        out(cmd.output().unwrap())
    }

    /// Release `tag` of `tool` for this platform, as the latest: the real
    /// archive layout `tool-<tag>-<platform>/tool[.exe]`, with its sha256.
    fn publish(&self, tag: &str) {
        let dir = self.releases.join("sample/tool").join(tag);
        fs::create_dir_all(&dir).unwrap();
        let stem = format!("tool-{tag}-{}", platform());
        let work = self.root.join("work");
        let stage = work.join(&stem);
        fs::create_dir_all(&stage).unwrap();
        let exe = format!("tool{}", std::env::consts::EXE_SUFFIX);
        fs::copy(bin(), stage.join(exe)).unwrap();
        fs::write(stage.join("cdlvsm-package.info"), "format=1\n").unwrap();
        // Relative paths only: no tar has to read a drive letter.
        let archive = format!("{stem}.tar.gz");
        let st = Command::new(program("tar"))
            .current_dir(&work)
            .args(["-czf", &archive, &stem])
            .status()
            .unwrap();
        assert!(st.success(), "tar");
        fs::rename(work.join(&archive), dir.join(&archive)).unwrap();
        fs::write(
            dir.join(format!("{archive}.sha256")),
            sha256(&dir.join(&archive)),
        )
        .unwrap();
        fs::write(self.releases.join("sample/tool/latest"), tag).unwrap();
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn install_run_upgrade_and_uninstall_on_this_platform() {
    let e = Env::new("roundtrip");
    e.publish("v1.0.0");
    let o = e.ok(&["install", "tool"]);
    assert!(o.all.contains("Installed tool v1.0.0"), "{}", o.all);

    // The shim runs the installed program, arguments and environment intact.
    let o = e.shim("cdlvsm-tool", &["list"]);
    assert_eq!(o.code, 0, "{}", o.all);
    assert!(o.all.contains("tool  v1.0.0"), "{}", o.all);
    // So does `cdlvsm tool …`, and the program's exit code comes back.
    let o = e.ok(&["tool", "--version"]);
    assert!(o.all.starts_with("cdlvsm "), "{}", o.all);
    assert_eq!(e.cdlvsm(&["tool", "no-such-command"], &[]).code, 1);
    assert_eq!(e.shim("cdlvsm-tool", &["no-such-command"]).code, 1);

    // An upgrade moves the shim with it.
    e.publish("v1.1.0");
    let o = e.ok(&["upgrade", "tool"]);
    assert!(o.all.contains("v1.0.0 -> v1.1.0"), "{}", o.all);
    let o = e.shim("cdlvsm-tool", &["list"]);
    assert!(o.all.contains("tool  v1.1.0"), "{}", o.all);
    if cfg!(windows) {
        let text = fs::read_to_string(e.prefix.join("bin").join(shim("cdlvsm-tool"))).unwrap();
        assert!(text.contains("v1.1.0"), "{text}");
    }

    e.ok(&["uninstall", "tool"]);
    assert!(!e.prefix.join("bin").join(shim("cdlvsm-tool")).exists());
    assert!(!e.prefix.join("share/cdlvsm/packages/tool").exists());
    assert_eq!(e.cdlvsm(&["tool", "--version"], &[]).code, 1);
}

#[test]
fn a_command_of_the_same_name_that_is_not_ours_is_kept() {
    let e = Env::new("foreign");
    e.publish("v1.0.0");
    let bin_dir = e.prefix.join("bin");
    fs::create_dir_all(&bin_dir).unwrap();
    let foreign = bin_dir.join(shim("tool"));
    fs::write(&foreign, "someone else's tool\n").unwrap();

    // --link would write the bare `tool`: refused, nothing installed.
    let o = e.cdlvsm(&["install", "tool", "--link"], &[]);
    assert_eq!(o.code, 1, "{}", o.all);
    assert!(o.all.contains("Install without --link"), "{}", o.all);
    assert!(!e.prefix.join("share/cdlvsm/packages/tool/v1.0.0").exists());

    // Without it, the package installs and uninstalls around the file.
    e.ok(&["install", "tool"]);
    e.ok(&["uninstall", "tool"]);
    assert_eq!(
        fs::read_to_string(&foreign).unwrap(),
        "someone else's tool\n"
    );
}

#[test]
fn a_release_not_built_for_this_machine_says_so_and_changes_nothing() {
    let e = Env::new("elsewhere");
    e.publish("v1.0.0");
    let elsewhere = if platform() == "riscv64-linux" {
        "aarch64-windows"
    } else {
        "riscv64-linux"
    };
    let o = e.cdlvsm(&["install", "tool"], &[("CDLVSM_PLATFORM", elsewhere)]);
    assert_eq!(o.code, 1, "{}", o.all);
    assert!(
        o.all.contains(&format!(
            "tool v1.0.0 is not built for {elsewhere} (built for: {}); nothing was changed",
            platform()
        )),
        "{}",
        o.all
    );
    assert!(!e.prefix.join("share/cdlvsm/packages/tool/v1.0.0").exists());
}
