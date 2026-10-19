# Package dependencies

How cdlvsm decides what a package needs, installs it, and keeps it working
for everything else that needs it. The code is `src/manifest.rs` (the
format), `src/catalog.rs` (where packages come from), `src/resolve.rs` (the
planner), `src/state.rs` (what is recorded), `src/package.rs` (staging,
activation, removal) and `src/service.rs` (per-user services).

## Package information

A release says what it needs in `cdlvsm-package.info` at the root of its
archive. Releases from before this file get cdlvsm's built-in definition for
the package, `packages/<name>.info` in this repository — same format. That is
how the dependencies that used to be install code (euglena and ide needing
Code, Mike 0.4 needing Code 2.12.1+, Mike/To Do/Home needing WebKitGTK) are
now declarations.

```text
format=1
requires=code >=2.12.1 <2.15.0 pin=v2.14.5 sha256=<hex> bind=exact
feature.mike=mike-service >=0.5.0 <1.0.0
system=webkitgtk document-portal
service=mike-service
on-dependency-change=code code set {shim:code}
```

| key | meaning |
|---|---|
| `format` | `1`. A higher number is refused: the release needs a newer cdlvsm. |
| `requires` | a cdlvsm package this release needs: name, then version comparisons (`>=` `>` `<=` `<` `=`, all must hold; none = any version), optionally `pin=` (the release to install when nothing installed satisfies — what the package was built and tested with), `sha256=` (of the pinned release's archive) and `bind=` (below). |
| `feature.<name>` | the same, but only when the owner enables the feature: `cdlvsm install <pkg> --with <name>`. Recorded, so `upgrade` keeps it; `install` without `--with` turns it off. |
| `system` | operating-system capabilities: `webkitgtk`, `document-portal`, `python3`. Checked before anything is activated; the first two are installed through apt on Debian/Ubuntu as before. Any other word is refused, not assumed present. |
| `service` | the launcher in the release that implements the service contract (below). |
| `on-dependency-change` | `<dependency> <args…>`: run `<this package> <args…>` after this package is activated or that dependency's active version moves. `{shim:<pkg>}` is replaced with `$PREFIX/bin/cdlvsm-<pkg>`. |

A version is `[v]MAJOR.MINOR.PATCH[-PRE]`: numeric parts without leading
zeros (`0` itself is fine); `PRE` is dot-separated non-empty identifiers of
`[0-9A-Za-z-]`, numeric ones again without leading zeros. It orders as
semver (a pre-release before its release). Anything else — `01.2.3`,
`1.2.3-beta..1`, `1.2.3-beta.01`, build metadata `+…`, `^`/`~` ranges — is
not a version: refused in a constraint, and a release tag spelled that way
satisfies only an empty constraint.

Unknown keys are an error. The file is public: no credentials, account or
machine configuration belong in it.

### Kinds of dependency stay apart

- **cdlvsm packages** (`requires`, `feature.*`) — Code, euglena, ide, Mike's
  packages: resolved here.
- **Operating-system packages** (`system`) — checked or installed through the
  distribution; never resolved as cdlvsm packages, never removed by cdlvsm.
- **Code modules** — pinned by the application in `.code/lock.json` and
  shipped inside its release (Mike's service carries its exact `.so`s); not
  cdlvsm's business.
- **Euglena genes** — part of the application's source; not packages.

### Bindings

- `bind=active` (default): the dependent uses the dependency's active
  version — `packages/<dep>/current`, the `cdlvsm-<dep>` shim. Moving that
  active version must keep satisfying the constraint.
- `bind=exact`: the dependent uses one installed version. Allowed only for
  packages whose versions may coexist (`code` is the only built-in one). The
  active version can move on without affecting it.

Every installed version gets `.cdlvsm-deps/<dep>` — a symlink to the
dependency it was resolved to (`<dep>/current`, or `<dep>/<version>` for an
exact binding) — so a launcher can find it without guessing from `PATH`.
`mike-service` uses `.cdlvsm-deps/code`; Desktop uses
`.cdlvsm-deps/mike-service`.

## Resolution

`install`/`upgrade` resolve the whole graph before changing anything. For a
dependency `D <constraint>` of `P`:

1. a version of D this plan already chose, if it satisfies;
2. D's active installed version, if it satisfies — **reuse**;
3. for an exact binding, the newest installed version that satisfies;
4. else a release: D's version-pin variable (`CDLVSM_CODE_VERSION`…), then
   P's `pin=`, then D's latest release — the first that satisfies. None →
   an error naming the requirement and what was tried.

A new release of D:

- not installed at all → installed and made active;
- exact binding → installed **side by side**; the active version stays;
- active binding, newer than the active version → becomes active **only if
  every installed package bound to D's active version accepts it**,
  otherwise the plan is refused, naming those packages and their
  constraints;
- active binding, *older* than the active version → refused: cdlvsm never
  downgrades a shared package automatically. Asking for the older version
  by name (with its pin variable) is the owner's explicit choice, still
  checked against everything that uses it.

Packages other than side-by-side ones have exactly one active version; a
service in particular is never installed twice. Two clients whose
constraints on one service do not overlap cannot both be installed — cdlvsm
refuses rather than starting a second instance.

Dependencies are visited by name, so the order does not depend on how a file
lists them; the plan lists each package after everything it needs. Cycles
(also through installed packages), unknown packages, missing releases,
malformed or too-new information, depth beyond 16 and plans beyond 64
packages are errors. `--dry-run` prints the plan (it downloads and verifies
what it would install, to read its information) and changes nothing.

`upgrade` with no name upgrades dependents before their dependencies, so a
client's new release brings the shared package it needs along.

## Integrity, staging and activation

Every archive is downloaded into `packages/.staging/<pid>/` and checked:
against GitHub's published `sha256` digest for the asset when the release
listing has one, and against the dependent's `sha256=` when it pins one.
A mismatch stops the plan. An asset with neither is installed with a note
that it was not verified (old releases; this is how cdlvsm worked before).

Activation happens only after the whole plan is staged, the shims it would
write are checked to be its own, and the system capabilities are present.
Packages are activated in plan order, the requested package last:

- a version directory appears by `rename` (an existing one is moved to
  `.cdlvsm-old-<tag>` first and removed after);
- `current` and shims move by renaming a new symlink over the old;
- `.cdlvsm` and `.cdlvsm-resolution` are written whole (temporary + rename).

If an activation fails, the packages already activated stay — each is a
complete install that nothing yet depends on — and the requested package
keeps its previous version; the error says which. Retrying completes it.
A service that cannot be registered after its package became active is
reported as such (exit 1), not as a failed installation.

**Not transactional:** apt installs of system capabilities, a service's unit
registration/restart, desktop menu entries and `on-dependency-change`
commands are side effects cdlvsm does not undo.

### Concurrency and recovery

`install`, `upgrade`, `uninstall` and `autoremove` hold an exclusive lock on
`packages/.lock` for their whole run; a second invocation says it is waiting
and plans afterwards against what the first left, so two clients installed
at once share one service. Dispatch (`cdlvsm <pkg>`) and `list` take no
lock; they see the old or the new version, never half of one.

A killed run leaves at most `packages/.staging/` and a `.cdlvsm-old-<tag>`.
The next locked command removes the first, and moves the second back if its
replacement never arrived (or deletes it if it did).

## What is recorded

`packages/<pkg>/.cdlvsm` keeps the install settings `upgrade` reuses plus:

- `reason=explicit|auto` — asked for by the owner, or brought in for
  another package. Installing an auto package by name makes it explicit. A
  file from an older cdlvsm has no reason and counts as explicit.
- `features=` — enabled optional features.
- `service=0|1` — whether its user service is registered (`--no-service`).
- `auto_versions=` — side-by-side versions installed only for exact-bound
  dependents.

`packages/<pkg>/<tag>/.cdlvsm-resolution` lists that version's
dependencies as resolved (`dep=<pkg>|<bind>|<version>|<feature>|<constraint>`).
Who needs a package is computed from these records of every *live* version
(and, for versions installed before records existed, from their package
information) — there is no separate index to fall out of step. The graph's
nodes are (package, version): the active version of each package is live,
and so is every version an exact binding of a live version reaches, with its
own dependencies — so a runtime kept beside a newer active one keeps what it
needs (against uninstall, autoremove and upgrades) until nothing uses it.
Making another version active replaces only the old active version's
dependencies; a retained inactive version's still count, conservatively,
until autoremove reclaims it. The walk visits each installed version once. `cdlvsm list`
shows `[auto]`, `[with …]`, `needed by …` and side-by-side versions in use.

## Removal

- `cdlvsm uninstall <pkg>…` refuses, removing nothing, while a package not
  being removed needs one of them (including an exact binding to one of its
  versions); it names those packages and the command that would remove them
  together. Several names are removed together, dependents first.
- It never removes what was installed automatically. It says what became
  unneeded; `cdlvsm autoremove` removes auto-installed packages nothing needs
  (repeatedly, as removing one can free another) and unused side-by-side
  versions it installed. Explicit packages and the active version are kept.
- Old version directories that were active once are kept, as before.
- A service is stopped and its unit removed before its files. If `stop`
  or `uninstall-unit` fails, that package is not removed: its files,
  `current` and shims stay, the command exits 1, and running it again
  retries. With several names (or in `autoremove`), packages removed before
  the failure stay removed and are named; nothing is rolled back, and a
  service's own side effects (a unit `uninstall-unit` half-removed, an
  instance `stop` half-stopped) are the launcher's. A launcher missing from
  its package cannot be asked: cdlvsm warns and removes the files. Its own
  configuration and state (`~/.config/<pkg>`, `~/.local/state/<pkg>`…) are
  never deleted. Shims are removed only when they are cdlvsm's own symlinks.

## Unmanaged tools

cdlvsm writes `$PREFIX/bin/cdlvsm-<pkg>` (and `<pkg>` with `--link`) only
when the path is absent or already its own symlink into the package. A file
or another tool's symlink there stops the plan before anything changes —
including the case `--link` used to overwrite (VS Code's `code`).

## Services

A release with `service=<launcher>` ships a launcher implementing:

| verb | |
|---|---|
| `install-unit` | write and enable its systemd user unit (pointing at this version) |
| `uninstall-unit` | stop, disable and remove that unit |
| `start` / `stop` / `restart` | |
| `status` | exit 0 when running, 3 when not |

cdlvsm runs `install-unit` after the package becomes active (also after an
upgrade, then `restart` if it had been running) and `stop` +
`uninstall-unit` before removal. It does **not** start a newly installed
service, and installing one does not pair a device, sign anyone in or grant
any command — that remains the service's and its clients' business.
`cdlvsm service <pkg> <verb>` runs a verb by hand.

Without a reachable systemd user manager (no systemd, or `systemctl --user`
cannot reach one from this session) nothing is registered and cdlvsm says
so, pointing at `cdlvsm service <pkg> start` for an unsupervised instance.
When lingering is off it notes that the service stops at logout and does not
start at boot (`loginctl enable-linger`). Only Linux with systemd is
supported for registration.

## Local releases

`CDLVSM_LOCAL_RELEASES=<dir>` replaces GitHub with a directory laid out like
it: `<dir>/<owner>/<repo>/latest`, `<dir>/<owner>/<repo>/<tag>/<asset>` and
an optional `<asset>.sha256` beside each. `<dir>/packages/<name>.source`
(`repo=`, `asset=`, `env=`, `side-by-side=1`) defines a package cdlvsm does
not know. It is how locally staged packages are installed before they are
published and how the tests run without a network. It is not a registry.

`CDLVSM_NO_SYSTEM_INSTALL=1` reports missing system capabilities instead of
installing them.

## Mike

| package | release | needs |
|---|---|---|
| `mike-service` | `mike-service-<v>-x86_64-linux.tar.gz` from `codelovesme/mike-desktop` | `code >=2.12.1 <2.15.0 pin=v2.14.5 bind=exact`, `system=python3`, `service=mike-service` |
| `mike` (`mike-desktop`, the earlier name) | `mike-desktop-<v>-…` | 0.5+: `mike-service >=<v> <<major>.<minor+1>.0 pin=<v>`, `system=webkitgtk document-portal`. 0.4.x and earlier (built-in): `code >=2.12.1`, the same system capabilities |
| a terminal client (ticket 161; name not frozen) | — | `requires=mike-service …`, no `system` GUI capability |
| `ide` with Mike support (ticket 162) | — | `feature.mike=mike-service …`; `cdlvsm install ide --with mike` |

- **Desktop**: `cdlvsm install mike` installs the service if missing or
  reuses the installed one, and the service brings its Code. Desktop's
  WebKitGTK/portal are Desktop's alone.
- **Headless server**: `cdlvsm install mike-service` — Python 3 and Code
  only, no display packages.
- **Code**: the service's modules are module ABI 1 and need Code 2.12.1 up
  to 2.15.0. With a newer Code active (2.16 today), Code 2.14.5 is installed
  beside it (or an installed 2.12.1–2.14.x reused) and the service is bound
  to it; the active Code and everything using it stay where they are.
- **One service per user**: `mike-service` is not side-by-side. A client
  needing a service version outside what another installed client accepts
  is refused, naming that client; the Desktop/service pair are released
  together, and a Desktop accepts any service of its own minor series.
  Clients still check `X-Mike-Protocol` at run time (a 426 means mismatch).
- **IDE**: IDE stays usable with its other providers without Mike. Its Mike
  support needs the service, never the CLI; once IDE releases declare
  `feature.mike`, `--with mike` selects it. Releases that do not declare it
  say "has no optional feature 'mike'". IDE itself installs nothing.
- **Pairing** happens in the service's clients after installation, never
  through cdlvsm.

No Mike 0.5 or `mike-service` release is published yet. `cdlvsm install
mike-service` from GitHub today fails with "release v0.4.1 of
codelovesme/mike-desktop has no asset named 'mike-service-…'". The tests in
`tests/mike_packages.rs` stage both packages from a mike-desktop checkout
into local releases.

## Tests

- `cargo test` — the planner against an in-memory world (a made-up graph
  with no Mike names), and the binary against throwaway prefixes and local
  releases (`tests/deps.rs`: graph install/reuse/records, hash/pin/missing/
  cycle/format failures, failed activation and retry, crash recovery,
  several dependents on upgrade, uninstall/orphans/private files,
  concurrency, services with and without a user manager, unmanaged tools,
  euglena/Code/legacy-Mike paths).
- `CDLVSM_NETWORK_TESTS=1 cargo test` — also the real GitHub installs.
- `CDLVSM_NETWORK_TESTS=1 CDLVSM_MIKE_CHECKOUT=<mike-desktop> [CDLVSM_SYSTEMD_TESTS=1] cargo test --test mike_packages`
  — the staged Mike packages with the real Code 2.14.5, and the service's
  user-unit lifecycle under the real user manager with a unique, removed
  unit and scratch state.
