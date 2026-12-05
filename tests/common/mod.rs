//! The isolated-prefix harness shared by the dependency tests: a throwaway
//! prefix and home, and a local release directory (`CDLVSM_LOCAL_RELEASES`)
//! laid out like GitHub's.
#![allow(dead_code)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};

pub fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_cdlvsm")
}

/// This machine's archive platform, `<arch>-<os>`: what cdlvsm itself
/// looks for, so the sample releases are built for the machine under test.
pub fn platform() -> String {
    format!("{}-{}", std::env::consts::ARCH, std::env::consts::OS)
}

/// The sha256 of a file, as `sha256sum` (Linux) or `shasum -a 256` (macOS).
pub fn sha256(path: &std::path::Path) -> String {
    let out = Command::new("sha256sum")
        .arg(path)
        .output()
        .or_else(|_| {
            Command::new("shasum")
                .args(["-a", "256"])
                .arg(path)
                .output()
        })
        .unwrap();
    assert!(out.status.success(), "hash {}", path.display());
    String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .next()
        .unwrap()
        .to_string()
}

pub struct Env {
    pub prefix: PathBuf,
    pub mirror: PathBuf,
    pub extra: Vec<(String, String)>,
    /// The real HOME and XDG config (for the systemd user-unit exercise).
    pub real_home: bool,
}

pub struct Out {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl Out {
    pub fn all(&self) -> String {
        format!("{}{}", self.stdout, self.stderr)
    }
}

impl Env {
    pub fn new(tag: &str) -> Env {
        let root = std::env::temp_dir().join(format!("cdlvsm_deps_{}_{tag}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let prefix = root.join("prefix");
        let mirror = root.join("releases");
        fs::create_dir_all(prefix.join("home")).unwrap();
        fs::create_dir_all(mirror.join("packages")).unwrap();
        Env {
            prefix,
            mirror,
            extra: Vec::new(),
            real_home: false,
        }
    }

    pub fn cmd(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(bin());
        cmd.args(args)
            .env("PREFIX", &self.prefix)
            .env("XDG_DATA_HOME", self.prefix.join("xdg-data"))
            .env("CDLVSM_LOCAL_RELEASES", &self.mirror)
            .env("CDLVSM_NO_SYSTEM_INSTALL", "1")
            .env("SAMPLE_SERVICE_LOG", self.prefix.join("service.log"));
        for (k, _) in std::env::vars() {
            if k.starts_with("CDLVSM_") && k.ends_with("_VERSION") || k.starts_with("MIKE_") {
                cmd.env_remove(k);
            }
        }
        if self.real_home {
            cmd.env_remove("XDG_CONFIG_HOME");
        } else {
            cmd.env("HOME", self.prefix.join("home"))
                .env("XDG_CONFIG_HOME", self.prefix.join("home/.config"));
        }
        for (k, v) in &self.extra {
            cmd.env(k, v);
        }
        cmd
    }

    pub fn run(&self, args: &[&str]) -> Out {
        let out = self.cmd(args).output().unwrap();
        Out {
            code: out.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        }
    }

    pub fn ok(&self, args: &[&str]) -> Out {
        let o = self.run(args);
        assert_eq!(o.code, 0, "cdlvsm {args:?} failed:\n{}", o.all());
        o
    }

    pub fn fails(&self, args: &[&str]) -> Out {
        let o = self.run(args);
        assert_eq!(o.code, 1, "cdlvsm {args:?} should fail:\n{}", o.all());
        o
    }

    pub fn pkg(&self, name: &str) -> PathBuf {
        self.prefix.join("share/cdlvsm/packages").join(name)
    }

    pub fn current(&self, name: &str) -> String {
        fs::read_link(self.pkg(name).join("current"))
            .map(|t| t.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    pub fn versions(&self, name: &str) -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(self.pkg(name))
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with('v'))
            .collect();
        v.sort();
        v
    }

    pub fn meta(&self, name: &str) -> String {
        fs::read_to_string(self.pkg(name).join(".cdlvsm")).unwrap_or_default()
    }

    pub fn log(&self) -> Vec<String> {
        fs::read_to_string(self.prefix.join("service.log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    pub fn source(&self, name: &str, body: &str) {
        fs::write(
            self.mirror.join("packages").join(format!("{name}.source")),
            format!("repo=sample/{name}\n{body}"),
        )
        .unwrap();
    }

    /// Publish release `tag` of `repo` with `files` (the first is the
    /// package binary) and make it the latest.
    pub fn publish_in(
        &self,
        repo: &str,
        asset: &str,
        tag: &str,
        files: &[(&str, &str)],
    ) -> PathBuf {
        let dir = self.mirror.join(repo).join(tag);
        let stem = format!("{asset}-{tag}-{}", platform());
        let stage = self.mirror.join("work").join(&stem);
        let _ = fs::remove_dir_all(&stage);
        fs::create_dir_all(&stage).unwrap();
        fs::create_dir_all(&dir).unwrap();
        for (name, body) in files {
            let path = stage.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, body).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let tarball = dir.join(format!("{stem}.tar.gz"));
        let st = Command::new("tar")
            .arg("-czf")
            .arg(&tarball)
            .arg("-C")
            .arg(stage.parent().unwrap())
            .arg(&stem)
            .status()
            .unwrap();
        assert!(st.success());
        fs::write(dir.join(format!("{stem}.tar.gz.sha256")), sha256(&tarball)).unwrap();
        fs::write(self.mirror.join(repo).join("latest"), tag).unwrap();
        tarball
    }

    pub fn publish(&self, name: &str, tag: &str, info: &str) -> PathBuf {
        let bin = if info.contains("service=") {
            SERVICE.to_string()
        } else {
            format!("#!/bin/sh\necho \"{name} {tag} $*\"\n")
        };
        let info = format!("format=1\n{info}");
        self.publish_in(
            &format!("sample/{name}"),
            name,
            tag,
            &[(name, bin.as_str()), ("cdlvsm-package.info", info.as_str())],
        )
    }

    /// The sample graph: rt 1.4/2.0 (side by side), syncd 0.3/0.4 (a
    /// service bound to rt 1.x), notes 1.0/2.0, notes-cli, editor.
    pub fn sample(&self) {
        self.source("rt", "side-by-side=1\n");
        for n in ["syncd", "notes", "notes-cli", "editor"] {
            self.source(n, "");
        }
        self.publish("rt", "v1.4.0", "");
        self.publish("rt", "v2.0.0", "");
        let syncd = "requires=rt >=1.2.0 <2.0.0 pin=v1.4.0 bind=exact\nservice=syncd\n";
        self.publish("syncd", "v0.3.0", syncd);
        self.publish(
            "notes",
            "v1.0.0",
            "requires=syncd >=0.3.0 <0.4.0 pin=v0.3.0\n",
        );
        self.publish(
            "notes-cli",
            "v1.0.0",
            "requires=syncd >=0.3.0 <0.5.0 pin=v0.3.0\n",
        );
        self.publish(
            "editor",
            "v1.0.0",
            "requires=rt\nfeature.sync=syncd >=0.3.0 <0.5.0 pin=v0.3.0\n",
        );
        // The latest syncd is 0.3.0 until a test publishes 0.4.0.
        fs::write(self.mirror.join("sample/syncd/latest"), "v0.3.0").unwrap();
    }
}

/// A service launcher implementing cdlvsm's service verbs by logging them
/// (`<version dir> <verb>`), with `status` answering from a marker file.
pub const SERVICE: &str = r#"#!/bin/sh
here=$(basename "$(dirname "$(readlink -f "$0")")")
echo "$here ${1:-}" >> "$SAMPLE_SERVICE_LOG"
case "${1:-}" in
  status) [ -f "$SAMPLE_SERVICE_LOG.running" ] && exit 0; exit 3 ;;
  start|restart) touch "$SAMPLE_SERVICE_LOG.running" ;;
  stop) [ -z "${SAMPLE_FAIL_STOP:-}" ] || exit 1; rm -f "$SAMPLE_SERVICE_LOG.running" ;;
  uninstall-unit) [ -z "${SAMPLE_FAIL_UNINSTALL:-}" ] || exit 1; rm -f "$SAMPLE_SERVICE_LOG.running" ;;
  install-unit) [ -z "${SAMPLE_FAIL_UNIT:-}" ] || exit 1 ;;
esac
exit 0
"#;

pub fn user_manager() -> bool {
    Command::new("systemctl")
        .args(["--user", "show-environment"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

pub fn staging_is_empty(e: &Env) -> bool {
    fs::read_dir(e.prefix.join("share/cdlvsm/packages/.staging"))
        .map(|mut d| d.next().is_none())
        .unwrap_or(true)
}

/// A Code release whose binary only reports its version.
pub fn fake_code(e: &Env, tag: &str) {
    let body = format!("#!/bin/sh\necho 'Code {tag}'\n");
    e.publish_in("codelovesme/code", "code", tag, &[("code", body.as_str())]);
}
