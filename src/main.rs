//! cdlvsm — package manager and dispatcher for codelovesme's first-party CLI
//! tools.
//!
//! Two jobs:
//!   1. Package management: `install`/`uninstall`/`list`.
//!   2. Dispatch: `cdlvsm <pkg> <args...>` transparently execs the installed
//!      binary, forwarding argv and inheriting stdio/exit code/signals.
//!
//! Dispatch is done with a manual argv match (not clap) because the first arg
//! is either one of a fixed set of built-ins OR an arbitrary installed package
//! name with its own arbitrary trailing args — a shape a static subcommand
//! enum doesn't fit.
//!
//! RESERVED NAMES: `install`, `uninstall`, `upgrade`, `update`, `list`,
//! `service`, `autoremove`, `help`, `-h`, `--help`, `-v`, `--version` are
//! built-ins and can never be package names (catalog::RESERVED). A package
//! named one of these would be permanently unreachable via dispatch.

mod catalog;
mod desktop;
mod download;
mod error;
mod link;
mod manifest;
mod package;
mod paths;
mod resolve;
mod service;
mod state;
mod update;
mod version;

use std::process::Command;

use error::Result;
use package::{InstallOpts, Tier};

const VERSION: &str = concat!("cdlvsm ", env!("CARGO_PKG_VERSION"));

fn main() {
    let args: Vec<String> = std::env::args().collect();
    match run(&args) {
        Ok(code) => std::process::exit(code),
        Err(e) => {
            eprintln!("error: {}", e.0);
            std::process::exit(1);
        }
    }
}

fn run(args: &[String]) -> Result<i32> {
    let cmd = match args.get(1) {
        Some(c) => c.as_str(),
        None => {
            print_usage();
            return Ok(1);
        }
    };

    match cmd {
        "-h" | "--help" | "help" => {
            print_usage();
            Ok(0)
        }
        "-v" | "--version" => {
            println!("{VERSION}");
            Ok(0)
        }
        "install" => cmd_install(&args[2..]),
        "uninstall" => cmd_uninstall(&args[2..]),
        "upgrade" => cmd_upgrade(&args[2..]),
        "update" => cmd_update(&args[2..]),
        "list" => package::list().map(|_| 0),
        "autoremove" => {
            if args.len() > 2 {
                eprintln!("error: 'cdlvsm autoremove' takes no arguments");
                return Ok(1);
            }
            package::autoremove().map(|_| 0)
        }
        "service" => match (args.get(2), args.get(3), args.len()) {
            (Some(pkg), Some(verb), 4) => package::service_command(pkg, verb),
            _ => {
                eprintln!("error: usage: cdlvsm service <package> <start|stop|restart|status|install-unit|uninstall-unit>");
                Ok(1)
            }
        },
        // A flag-looking first arg is never a package name — a typo like
        // `cdlvsm -x` should be "unknown command", not "install a package
        // named -x".
        other if other.starts_with('-') => {
            eprintln!("error: unknown command '{other}'");
            print_usage();
            Ok(1)
        }
        // Anything else: treat as an installed package to dispatch to.
        pkg => dispatch(pkg, &args[2..]),
    }
}

fn cmd_install(rest: &[String]) -> Result<i32> {
    let name = match rest.first() {
        Some(n) => n.as_str(),
        None => {
            eprintln!("error: missing package name");
            print_usage();
            return Ok(1);
        }
    };

    if catalog::source(name).is_none() {
        eprintln!("error: unknown package '{name}'");
        print_usage();
        return Ok(1);
    }

    let mut opts = InstallOpts {
        tier: Tier::Sdk,
        link: false,
        desktop: true,
        features: Vec::new(),
        service: true,
        dry_run: false,
    };
    let mut flags = rest[1..].iter();
    while let Some(arg) = flags.next() {
        match arg.as_str() {
            "--runtime" => opts.tier = Tier::Runtime,
            "--sdk" => opts.tier = Tier::Sdk,
            "--link" => opts.link = true,
            "--no-desktop" => opts.desktop = false,
            "--no-service" => opts.service = false,
            "--dry-run" => opts.dry_run = true,
            "--with" => match flags.next() {
                Some(f) => opts.features.push(f.clone()),
                None => {
                    eprintln!("error: --with needs a feature name");
                    return Ok(1);
                }
            },
            other if other.starts_with("--with=") => {
                opts.features.push(other["--with=".len()..].to_string())
            }
            other => {
                eprintln!("error: unknown flag '{other}' for 'cdlvsm install {name}'");
                return Ok(1);
            }
        }
    }
    opts.features.sort();
    opts.features.dedup();

    package::install(name, &opts)?;
    Ok(0)
}

fn cmd_uninstall(rest: &[String]) -> Result<i32> {
    if rest.is_empty() {
        eprintln!("error: missing package name");
        print_usage();
        return Ok(1);
    }
    if let Some(flag) = rest.iter().find(|a| a.starts_with('-')) {
        eprintln!("error: unknown flag '{flag}' for 'cdlvsm uninstall'");
        return Ok(1);
    }
    package::uninstall(rest)?;
    Ok(0)
}

/// `cdlvsm upgrade [package]` — update one package, or all installed
/// packages when no name is given. No flags: install settings (tier, --link)
/// come from the recorded metadata; to change them, re-run `cdlvsm install`.
fn cmd_upgrade(rest: &[String]) -> Result<i32> {
    // Any flag-looking arg is an error — upgrade takes no flags.
    for arg in rest {
        if arg.starts_with('-') {
            eprintln!("error: unknown flag '{arg}' for 'cdlvsm upgrade'");
            print_usage();
            return Ok(1);
        }
    }
    if rest.len() > 1 {
        eprintln!("error: 'cdlvsm upgrade' takes at most one package name");
        print_usage();
        return Ok(1);
    }
    match rest.first() {
        Some(name) => package::upgrade(name).map(|_| 0),
        None => package::upgrade_all().map(|_| 0),
    }
}

/// Update cdlvsm itself (distinct from `upgrade`, which updates installed
/// packages) to the latest — or `CDLVSM_CLI_VERSION`-pinned — release.
fn cmd_update(rest: &[String]) -> Result<i32> {
    if !rest.is_empty() {
        eprintln!("error: 'cdlvsm update' takes no arguments");
        print_usage();
        return Ok(1);
    }
    update::update().map(|_| 0)
}

/// Dispatch to an installed package's binary, replacing this process.
fn dispatch(name: &str, rest: &[String]) -> Result<i32> {
    let target = paths::dispatch_target(name);
    if !target.exists() {
        // Distinguish "known package, not installed" from "unknown name".
        if catalog::source(name).is_some() {
            eprintln!("error: '{name}' is not installed — run `cdlvsm install {name}` first.");
        } else {
            eprintln!(
                "error: '{name}' is not an installed package and not a cdlvsm command.\n\
                 Run `cdlvsm help` to see built-in commands."
            );
        }
        return Ok(1);
    }

    // On Unix, exec() replaces this process image: same PID, so exit code and signal
    // handling (Ctrl-C, etc.) are exactly what running the target directly
    // would give — no translation logic. Default Command inherits stdin/
    // stdout/stderr, which is the transparent passthrough we want; do NOT
    // add any .stdout()/.stderr() redirection here.
    //
    // CDLVSM_INVOKED_AS tells the dispatched tool how it was launched, so its
    // own "next steps" hints can point back at `cdlvsm <pkg> …` rather than a
    // bare command name that may not exist (cdlvsm installs a `cdlvsm-<pkg>`
    // shim, not a bare `<pkg>`).
    //
    // Nothing is printed before this point, so there's no buffered output to
    // flush — exec() does not run Rust destructors/atexit.
    let mut command = Command::new(&target);
    command
        .env("CDLVSM_INVOKED_AS", format!("cdlvsm {name}"))
        .args(rest);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let err = command.exec();
        // exec() only returns on failure.
        Err(error::CdlvsmError(format!(
            "failed to exec {}: {err}",
            target.display()
        )))
    }
    // Windows has no exec: run the tool, wait, and hand back its exit code.
    // Ctrl-C reaches both processes (one console), and cdlvsm only waits.
    #[cfg(not(unix))]
    {
        let status = command
            .status()
            .map_err(|e| error::CdlvsmError(format!("failed to run {}: {e}", target.display())))?;
        Ok(status.code().unwrap_or(1))
    }
}

fn print_usage() {
    println!("{VERSION}");
    println!();
    println!("Usage:");
    println!("  cdlvsm install <package> [--runtime] [--link] [--no-desktop]");
    println!("                 [--with <feature>] [--no-service] [--dry-run]");
    println!("  cdlvsm uninstall <package>...");
    println!(
        "  cdlvsm autoremove                remove what was installed only for removed packages"
    );
    println!("  cdlvsm upgrade [package]");
    println!("  cdlvsm update");
    println!("  cdlvsm list");
    println!("  cdlvsm service <package> <start|stop|restart|status|install-unit|uninstall-unit>");
    println!("  cdlvsm <package> <args...>       run an installed package's binary");
    println!();
    println!("Packages:");
    println!("  code      the Code language toolchain (SDK tier by default;");
    println!("            --runtime for the smaller LLVM-free interpreter-only build)");
    println!("  euglena   the Euglena app CLI (scaffold/run/build Euglena apps)");
    println!("  ide       the codelovesme IDE, in the terminal: `cdlvsm ide [folder]`");
    println!("  console   the codelovesme console, a terminal in its own window: `cdlvsm console`");
    println!("  mike      Mike's desktop app: `cdlvsm mike`");
    println!("  mike-desktop  legacy name for Mike");
    println!("  mike-service  Mike's shared local service, alone (headless servers too)");
    println!("  todo      To Do in a window of its own: `cdlvsm todo`");
    println!("  home      Home in a window of its own: `cdlvsm home`");
    println!();
    println!("Flags:");
    println!("  --runtime   install code's Runtime tier instead of the default SDK tier");
    println!("  --link      also create a bare `<package>` command in $PREFIX/bin (opt-in;");
    println!("              for `code` this avoids colliding with VS Code's own `code` CLI)");
    println!(
        "  --no-desktop  an app (ide, console, mike, todo, home) is not added to the desktop's applications"
    );
    println!("              menu / search (it is by default; Linux and macOS)");
    println!("  --with <feature>  enable a package's optional feature and what it needs");
    println!("  --no-service  do not register a service package's systemd user unit");
    println!("  --dry-run     resolve and download, print the plan, change nothing");
    println!();
    println!("  `upgrade` takes no flags — it reuses the recorded install settings.");
    println!("  To change tier/--link, re-run `cdlvsm install <package>` with flags.");
    println!();
    println!("  `update` updates cdlvsm itself (in place, no restart needed) — distinct");
    println!("  from `upgrade`, which updates installed packages.");
    println!();
    println!("Env:");
    println!("  PREFIX                   install root (default: $HOME/.local)");
    println!("  CDLVSM_CODE_VERSION      pin code's version instead of latest (e.g. v0.3.0)");
    println!("  CDLVSM_EUGLENA_VERSION   pin euglena's version instead of latest");
    println!("  CDLVSM_IDE_VERSION       pin ide's version instead of latest");
    println!("  CDLVSM_CONSOLE_VERSION   pin console's version instead of latest");
    println!("  CDLVSM_MIKE_DESKTOP_VERSION   pin Mike's version instead of latest");
    println!("  CDLVSM_MIKE_SERVICE_VERSION   pin the Mike service's version instead of latest");
    println!("  CDLVSM_TODO_VERSION      pin the To Do window's version instead of latest");
    println!("  CDLVSM_HOME_VERSION      pin the Home window's version instead of latest");
    println!("  CDLVSM_CLI_VERSION       pin cdlvsm's own version for `update` (e.g. v0.3.0)");
    println!(
        "  CDLVSM_LOCAL_RELEASES    install from a local directory laid out like GitHub releases"
    );
    println!("  CDLVSM_NO_SYSTEM_INSTALL=1  report missing OS packages instead of installing them");
}
