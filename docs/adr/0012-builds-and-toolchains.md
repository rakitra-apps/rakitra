# 0012 · Builds and toolchains: where builds run, where toolchains come from

- **Status**: Accepted
- **Date**: 2026-12-13
- **Proposed by**: project maintainers
- **Approved by**: owner, 2026-12-13 (builds run as `rk-<app>` through the helper, system `curl`, pinned checksums, crates `tar` and `flate2`)
- **Updates**: [02-runtime](../02-runtime.md) (builder), [ADR 0010](0010-native-runtime-systemd.md) (helper allowlist)

## Context

Step 3.4 creates crate `rakitra-build`. It detects the project type (static, Node, Go, binary), downloads toolchains per version into `/srv/rakitra/toolchains/` with checksum verification, runs one build at a time, and limits build memory. The result is a release in `/srv/rakitra/apps/<app>/releases/<id>`, stored through `release_built` ([ADR 0011](0011-deployments-and-releases.md)).

Constraints:

- **A build runs user code.** `npm ci` runs the `postinstall` script of any package, and `go build` can run `go generate`. A build must be treated as just as untrusted as the app itself.
- **`rakitrad` is the control plane.** It holds the master key and the database. User code may not run as `rakitrad`.
- **Budgets.** The remaining `rakitrad` binary budget is about 630 KiB of 6 MiB. A TLS crate (`rustls` and its crypto backend) is not yet in the dependency tree and would very likely exceed that.
- **Small servers.** A Node build can use more than 1 GB of RAM. One build at a time, with a memory limit, is a roadmap requirement.
- Deploy sources (upload, Git) only arrive in 3.5, so in 3.4 builds are tested with source directories prepared by tests.

## Options considered

### A. Where a build runs

1. **As `rakitrad`.** Rejected: user code could read the master key and database.
2. **As `rk-<app>` in a temporary systemd unit, through the helper.** A new request `run_build { app, release }`. The helper runs `systemd-run --wait --collect` with `User=rk-<app>`, the same sandbox as the app unit ([ADR 0010](0010-native-runtime-systemd.md)), `MemoryMax`, `CPUQuota`, `TasksMax` and `RuntimeMaxSec`. The only writable directories are the build directory of that release and the app's package cache. Network is allowed, because `npm ci` and `go mod download` need it.
   - Pros: user code runs with the same rights as the app later will, no more.
   - Cons: one new helper request, and build commands must be composed by the helper from a typed spec, like `ExecStart`.

### B. How to download toolchains

1. **An HTTPS client in `rakitrad`** (`hyper` client mode, `rustls`, CA certificates).
   - Cons: a large dependency in the control plane, likely over the binary budget.
2. **System `curl`, run by `rakitrad`** with an absolute path, fixed arguments (`--proto =https --tlsv1.2 --fail --max-filesize`), an empty environment and a timeout. No shell. `curl` is installed by the installer on every tier 1 distribution.
   - Pros: no dependency and no binary growth. Integrity does not depend on TLS, because every archive is checked with a checksum (C).
   - Cons: depends on a system program.

### C. Where trusted checksums come from

1. **A toolchain list pinned in the repository** (`toolchains.toml`: version, URL, SHA-256), built into the binary. Adding a toolchain version means releasing a new Rakitra.
2. **Upstream `SHASUMS256.txt`, downloaded on the spot.** Its security only equals TLS to upstream, unless the GPG signature is verified too, which needs an OpenPGP dependency.

### D. Unpacking archives

1. **System `tar`.**
2. **Crates `tar` and `flate2` (`miniz_oxide` backend, pure Rust).**
   - Pros: can be fuzzed, and path traversal, symlinks and sizes can be checked per entry. Step 3.5 also needs it for untrusted uploaded artifacts, so it is used twice.
   - Cons: two new dependencies, both small.

## Decision

**A2, B2, C1, D2.**

- **Project type detection**, in this order:
  1. `rakitra.toml` in the source, if present, decides the type and its commands;
  2. `go.mod` → Go: `go build -o .rakitra/app ./…`, start `.rakitra/app`;
  3. `package.json` → Node: `npm ci`, then `npm run build` if there is a `build` script. Start `node` with `main` from `package.json`, or `npm start` if there is a `start` script;
  4. `index.html` at the source root → static. No process; served by the proxy in M5.
  5. Otherwise the build is refused with a message naming the files that were looked for.
- **Toolchain version**: taken from `engines.node` or `go` in `go.mod` when it matches the pinned list; otherwise the newest LTS version in the list.
- **Toolchains** are downloaded by `rakitrad` into `/srv/rakitra/toolchains/.download/`, checked against SHA-256, unpacked into a temporary directory, then renamed to `/srv/rakitra/toolchains/<name>@<version>`. There is never a half installed toolchain.
- **Build queue**: one build on the whole server. Default limits: `MemoryMax=1G`, `CPUQuota` according to core count, `RuntimeMaxSec=30min`. Build logs are read from the journal of the build unit.
- **A release** is copied from the build directory into `releases/<id>`, owned by `rakitrad`, after the build succeeds, so an app cannot write into its own release.

## Consequences

- **New dependencies**: `tar` and `flate2`, if D2 is approved.
- **New helper request**: `run_build`, with its own fuzz target and VM test.
- **System programs**: `curl` becomes a requirement, installed by the installer in M6.
- **Documents updated**: 02-runtime (builder), ADR 0010 (allowlist amendment), and testing (new fuzz target).

## Amendment 3.4a

Clarifications made while implementing crate `rakitra-build`, without changing the decision:

- **The toolchain list** is written as a Rust table in `crates/rakitra-build/src/toolchain.rs`, not `toolchains.toml`, so no TOML parser is needed and typos are caught at compile time. It holds Node 22.24.0, 24.24.0, 26.15.0 and Go 1.26.12, 1.27.5 for x86_64 and aarch64, with SHA-256 from Node `SHASUMS256.txt` and `go.dev/dl/?mode=json` (2026-12-13). Directory names use the full version, for example `node@24.24.0`, so a new version never changes a directory already used by a release.
- **Go** always uses the newest pinned version. The `go` line in `go.mod` is only used to refuse a module that asks for a version newer than every pinned one. The `main` package is looked for at the module root, then in the only directory under `cmd/`, whose name may only contain letters, digits and `._-` because it goes into the command line; the command is `go build -o .rakitra/app ./<package>`. Symlinks at the root and in `cmd/` are not followed.
- **Node** needs `package-lock.json`, because `npm ci` needs it. A `start` script that is only `node` followed by plain words (letters, digits and `._/@=:,+-`) is run directly with `node`, without an `npm` process staying alive (about 50 MB on a 512 MB server). Other scripts run through `npm start`. Without a `start` script, `node <main>` runs, or `node server.js` like the npm default.
- **`curl`** is called with `--disable` as the first argument, so `.curlrc` is not read, and without `--location`: a pinned URL is never redirected.
- **Archives** are read entry by entry in *raw* mode: GNU long names and pax headers are read by our own code with a 64 KiB limit, because the `tar` crate would read a header of any size into memory. Pax `size` is refused. The decompressed stream is also limited, so skipped data (such as the content of a directory entry) cannot become a zip bomb. A symlink may only be `../` segments followed by ordinary names, with no more `../` than its depth, and no entry is written through a symlink. A multi member gzip is read to the end. An archive without tar end blocks is refused (`Truncated`), and after them only zero bytes are accepted (counted in the stream limit); other data is refused (`TrailingData`).
- **Copying build output** to `releases/<id>` only accepts entries owned by the user who owns the build directory (which closes hard links to files of others), opens files without following symlinks and checks that what was opened is the entry that was seen, copies symlinks as symlinks under the same rules, and refuses sockets, FIFOs and devices.
- **Static sites** are detected in 3.4 but can only be deployed in M5, when `rakitra-proxy` serves them. The `releases` table stores a mandatory start program, so a release without a process needs a schema change in that step.
- **`rakitra.toml`** (detection step 1) and the **binary** type are not done yet: reading them needs a TOML parser, a dependency not yet approved, and the schema is governed by its own ADR ([adr/README](README.md)). Until that is decided, detection starts at `go.mod`. Both are done in step 3.4d ([ADR 0013](0013-rakitra-toml.md)).
- Official Node binaries are built for glibc, so they do not run on Alpine. A musl Node toolchain follows in M8.

## Amendment 3.4b

Clarifications made while implementing the helper request `run_build`, without changing the decision:

- **Request** `run_build { spec }`, where `spec` holds app, deployment id ([amendment 3.4c](#amendment-34c)), toolchain directory name (`<name>@<x.y.z>`), and 1 to 8 typed steps: `npm_ci`, `npm_run_build`, `go_build { package }`. The Go package is only a plain name (letters, digits, `._-`). All these values are checked when the request is parsed. The IPC protocol goes to version 3, and `rakitrad` waits for the build answer for 30 minutes plus 150 seconds.
- **The source** is placed by `rakitrad` in `/srv/rakitra/apps/<app>/sources/<deployment-id>`, and the **build directory** is `/var/cache/rakitra-build/<app>`, created by systemd from `CacheDirectory=` owned by `rk-<app>` with mode `0755` and `UMask=0022`, so `rakitrad` can read the result. The npm and Go caches are in the same directory.
- **One build at a time** on the whole server, enforced by the helper: another build requested during that time is answered `in_use` at once. So a build abandoned by `rakitrad` (for example by a restart) never shares a directory with the next build, and builds use no more than one helper connection slot.
- **Each step** is one `systemd-run --wait --collect` with unit `rakitra-build-<app>`, `RuntimeMaxSec` set to what is left of 30 minutes, and `TimeoutStopSec=15`. Before the first step, the helper removes `work/` of the previous build with `remove_dir_all`, which follows no symlinks, because the app user cannot delete a directory it made read only. The first step (`cp -R <source> work`) runs as the app user, so the helper never copies source content itself.
- **The build environment** is fixed: `PATH` with the toolchain `bin` in front, `HOME` and npm/Go caches in the build directory, `GOTOOLCHAIN=local` (no other Go is ever downloaded), `CGO_ENABLED=0`, `GOTELEMETRY=off`, and no npm notifications. Go is built with `-trimpath`.
- **Failure** of an app step that exits with a code other than 0 (`npm`, `go`, time out, out of memory) is reported as `build_failed`. A `systemd-run` that cannot be run or exceeds its own timeout, a failed source copy, and a missing user or toolchain are reported as helper failures. A build stops at the first failing step.
- **A leftover build unit**, for example because the helper stopped mid build (the helper only waits 150 seconds) or `systemd-run` passed its timeout, is stopped by the helper (`systemctl stop rakitra-build-*.service`) before the next build touches any directory, and before app data is removed. While the build slot is held, any build unit still running is certainly a leftover.
- **The 30 minute limit** covers stopping the leftover unit and removing the old `work/`. User, toolchain and source checks happen before the slot is taken, so those errors are not hidden by `in_use`.
- **Deleting an app** (`remove_app_data`) also removes `/var/cache/rakitra-build/<app>`, so a new app with the same name does not inherit its source and cache. This removal holds the same build slot, so it is refused with `in_use` while a build runs.
- **A toolchain program** in a unit spec must be inside a toolchain directory with a valid name (`<name>@<x.y.z>/…`). This is checked when the request is parsed, because the directory name is also written into the unit `PATH`.
- **An instance unit** with a toolchain program now gets `Environment=PATH=<toolchain>/bin:/usr/local/bin:/usr/bin:/bin`, because `npm` is a `#!/usr/bin/env node` script and `npm start` runs commands that also need `node` in `PATH`.
- **The sandbox** of instance units and build units uses one list of directives in the helper, so the two cannot drift apart by accident.

## Amendment 3.4c

Clarifications made while connecting builds to the `rakitrad` deploy engine, approved by the owner (2026-12-13):

- **Sources are named by deployment id**, not release id: `sources/<deployment-id>`, and the field `BuildSpec.release` is replaced by `deployment`. A release id is only created after a successful build, so a failed build never uses one. IPC protocol version 3 has not been released, so the version does not change.
- **The build stage** is done by `upload` and `git` deploys taken from the queue (state `building`): detection, toolchain (downloaded with a 10 minute limit if missing), `prepare_app`, `run_build`, then copying `work/` into a new `releases/<id>` with limits of 2 GiB and 200,000 entries. The app and `releases` directories are created with mode `0755` without following symlinks, because the app unit reads its release as `rk-<app>`. An existing release is never overwritten, and a failed copy is removed. After the copy, `release_built` records the release and its start command; if the database refuses it (for example more than 64 arguments), the release directory is removed.
- **A busy helper**: a build answered `in_use` (for example because a build abandoned by `rakitrad` at restart is still running) is requested again every 15 seconds, for at most 32.5 minutes, the build answer limit. After that the deploy fails with `helper_failed`.
- **One queue for all apps**: the deploy engine processes deploys one at a time for the whole server, so a long build (up to 10 minutes of toolchain download plus 32.5 minutes of build) holds up deploys of other apps, including rollbacks. This is a known limit; whether builds are separated from the deploy queue is for the owner to decide.
- **Failures**: a source that is missing or not a directory, an unrecognized type, a static site (only deployable in M5), an architecture without toolchain, a failed download, a failed build step and a failed copy are `build_failed`. A failed helper request (`prepare_app`, or `run_build` outside app steps) is `helper_failed`. Details are only logged by `rakitrad`; build step logs are in the journal.
- **Sources are removed** after the build stage, whether it succeeded or not. At start, recovery removes sources of deploys that are no longer `queued`, including ids unknown to the database. Names that are not ids are left alone. For this reason step 3.5 must record the deploy in the queue before, or together with, writing its source.

## Amendment: build directory isolation

Approved by the owner (2026-12-13), together with [the app directory isolation amendment in ADR 0010](0010-native-runtime-systemd.md#amendment-app-directory-isolation). This changes amendment 3.4b about the build directory:

- **`/var/cache/rakitra-build/<app>`** is now owned by `rk-<app>` with group `rakitrad` and mode `0750`, not `0755`. The build still writes there as `rk-<app>`, `rakitrad` reads the result through its group, and other app users cannot enter. `UMask=0022` stays, so the content is readable by `rakitrad`.
- **The helper creates it**, along with the app directory, during `create_app_user`. The helper also makes sure of it again in every `run_build`, after the build slot is taken, so a build never races with `remove_app_data`, which holds the same slot. `create_app_user` does not hold that slot, because the slot applies to the whole server: `rakitrad` must not send `create_app_user` for an app whose data is being removed. Build units no longer use `CacheDirectory=`, because systemd would reset the mode to `0755`. It is replaced by `ReadWritePaths=` for that directory, which remains the only place a build can write besides its private `/tmp`.
- **The parent directory** `/var/cache/rakitra-build` is created by the helper if missing (root, `0755` minus umask). If search permission for other users is missing, the helper adds it through the handle so `rakitrad` can still enter. Other modes chosen by root are left alone. A parent directory not owned by root, or writable by group or others, is refused, because anyone who can write there can swap an app's directory. An app's build directory is only taken over if owned by `rk-<app>` or root.
