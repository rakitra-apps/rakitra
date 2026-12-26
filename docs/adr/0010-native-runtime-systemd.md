# 0010 · Native runtime on systemd: helper operations, units and file layout

- **Status**: Accepted
- **Date**: 2026-12-12
- **Proposed by**: project maintainers
- **Approved by**: owner, 2026-12-12 (`systemctl` without `zbus`, env file copied by the helper, app files outside the data directory, status through `rakitrad`)
- **Updates**: [02-runtime](../02-runtime.md) (release layout), [09-platform-support](../09-platform-support.md) (location of `ServiceManager`)

## Context

M3 runs apps as systemd services under a Linux user `rk-<app>` ([02-runtime](../02-runtime.md#native-systemd-or-openrc)). Steps 3.1 and 3.2 need an ADR before code is written: which operations are added to the `rakitra-helper` allowlist, and how systemd is controlled (D-Bus through `zbus`, or `systemctl`).

Constraints:

- **Privilege boundary.** `rakitrad` is assumed to be breakable ([04-security](../04-security.md)). A compromised `rakitrad` does control all apps, because it deploys their code. But it may not gain more than that: it may not become root, read files owned by root, or run anything as a user other than `rk-<app>` with a full sandbox.
- **Budgets.** Helper at most 3 MB RAM and 2 MB binary. The remaining `rakitrad` binary budget is about 170 KiB out of 5 MiB.
- **Helper frame limit** of 64 KiB ([ADR 0002](0002-ipc-wire-format.md)). The env vars of one app can be much larger: 256 variables of 64 KiB is 16 MiB.
- **The `rakitrad` data directory** (`/var/lib/rakitra`) has mode `0700` ([08-data](../08-data.md)). A user `rk-<app>` cannot enter it, although 02-runtime places app releases in `/var/lib/rakitra/apps/<app>/`.
- **Two documents disagree on where `ServiceManager` lives.** Roadmap 3.2 puts it in a new crate `rakitra-runtime`, while 09-platform-support puts it in `rakitra-helper`.
- **Root must not work on a path that `rakitrad` can change.** If the helper or systemd (also root) reads, writes or changes the owner of something in a directory owned by `rakitrad`, `rakitrad` can plant a symlink to `/etc/shadow` or another root file.

## Options considered

### A. Who composes the systemd unit

1. **`rakitrad` composes the unit text, the helper only writes it.**
   - Pros: the helper stays small.
   - Cons: a compromised `rakitrad` only needs to write `User=root` or `ExecStartPre=+/bin/sh` to become root. The helper would have to parse the unit text again to prevent it, and such a parser is hard to get right.
2. **The helper composes the unit from a typed spec.** `rakitrad` only sends the values that may differ between apps: app name, port, program and arguments, and resource limits. All other directives, including `User=`, hardening and paths, are written by the helper itself.
   - Pros: no directive can be injected from outside, and no unit parser is needed.
   - Cons: unit rendering code runs as root, so it must be tested strictly and fuzzed.

### B. How to control systemd

1. **The helper runs `/usr/bin/systemctl`** with an absolute path, fixed arguments, an empty environment and a timeout. No shell.
   - Pros: no new dependency, the helper binary stays small, and behaviour matches what an admin sees in a terminal.
   - Cons: one new process per operation (a few milliseconds, and operations are rare). Status must be parsed from the text output of `systemctl show`, whose format is stable (`key=value`).
2. **`zbus` in the helper** (typed D-Bus).
   - Pros: typed calls, and subscribing to unit state changes is possible.
   - Cons: a large dependency in a root process. The helper budgets of 2 MB binary and 3 MB RAM would almost certainly be exceeded, and the attack surface as root grows.
3. **`zbus` in `rakitrad` with a polkit rule** allowing user `rakitrad` to control `rakitra-*` units.
   - Pros: the helper is not involved at all.
   - Cons: the remaining `rakitrad` binary budget of about 170 KiB is not enough for `zbus`. Polkit rules are JavaScript, which is not present on minimal servers. The unit still has to be written by root.

### C. The env file holding secrets

1. **The helper receives the env file content in an IPC message.** It does not fit, because the content can be 16 MiB while a frame is at most 64 KiB.
2. **`rakitrad` writes the env file in its data directory, and systemd reads it through `EnvironmentFile=`.** Unsafe, because systemd reads that file as root. `rakitrad` could replace it with a symlink to a root file, whose content would then end up in the environment of an app it controls.
3. **`rakitrad` prepares a staging file, and the helper copies it into a root owned directory.**
   - The helper opens the staging file without following symlinks and without blocking. After opening, it checks the file through `fstat`: it must be a regular file, owned by the `rakitrad` uid, with one link, and within the size limit.
   - So `rakitrad` can only make the helper read a file it could already read itself.
   - The copy is written as `root:root 0600` in a root directory with mode `0700`, so systemd only reads from a path owned by root.
   - The helper copies in small blocks and never holds the whole file in memory.

### D. Where app files live

1. **Keep them in `/var/lib/rakitra/apps/<app>/`**, with the data directory mode relaxed to `0711`.
   - Pros: the layout in 02-runtime does not change.
   - Cons: the data directory holding the database and key files is no longer fully closed. Its safety then depends on the mode of every file inside.
2. **Keep the `rakitrad` data directory at `0700` and move app files out:**
   - releases in `/srv/rakitra/apps/<app>/releases/<id>` and the `current` symlink, owned by `rakitrad` with mode `0755`. Root never works in this tree;
   - persistent data in `/var/lib/rakitra-apps/<app>`, created by systemd through `StateDirectory=rakitra-apps/<app>` and owned by `rk-<app>` with mode `0700`. The parent is owned by root;
   - env files in `/etc/rakitra/env/<app>.env`, `root:root 0600`, inside a root directory with mode `0700`.

## Decision

Options **A2, B1, C3 and D2**. Details follow.

### New helper allowlist

All fields are validated types from `rakitra-core`: `AppName` and `AppPort`, plus new newtypes for program paths and arguments. Paths and user names are built by the helper from those typed values and are never accepted whole from `rakitrad`.

| Request | What the helper does |
|---|---|
| `create_app_user { app }` | `useradd --system --no-create-home --shell /usr/sbin/nologin --user-group --comment "rakitra app <app>" rk-<app>`. Idempotent: an existing user with that comment counts as success, while an existing user without it is refused. |
| `delete_app_user { app }` | `userdel rk-<app>`, only if the comment matches. Fails while a process of that user still exists. |
| `write_unit { spec }` | Composes the unit from the spec, writes it atomically (temporary file then `rename`, `root:root 0644`), then `systemctl daemon-reload`. |
| `remove_unit { app, port }` | Stops and disables the unit, deletes its file, then `daemon-reload`. |
| `service { app, port, action }` | `systemctl start`, `stop` or `restart`, with `--no-ask-password` and a timeout. |
| `install_env_file { app, staging }` | Copies the staging file (C3) to `/etc/rakitra/env/<app>.env`. Size limit 2 MiB, matching the kernel limit for a process environment. |
| `remove_app_data { app }` | Deletes `/var/lib/rakitra-apps/<app>` and `/etc/rakitra/env/<app>.env` without following symlinks. Refused while a unit for the app still exists. |

- **Unit name**: `rakitra-<app>--<port>.service`. An app name may not contain `--`, so a unit name can always be split back into app and port. One unit per instance lets two releases run at the same time on different ports, which zero downtime deploy (5.6) needs.
- **Service status does not go through the helper.** Reading status needs no root rights, so `rakitrad` runs `systemctl show --property=… <unit>` itself. The helper allowlist only contains operations that really need root. This departs from roadmap 3.1, which placed status in the helper.
- **External programs** are run with fixed absolute paths (`/usr/sbin/useradd`, `/usr/sbin/userdel`, `/usr/bin/systemctl`), `env_clear`, empty stdin, size limited output and a timeout. An exit code other than 0 becomes a typed error, without quoting output into the log.
- **Protocol.** `PROTOCOL_VERSION` goes from 1 to 2, because v0.1.0 has been released ([ADR 0002](0002-ipc-wire-format.md#decision)).
- **Fuzzing.** Each new request gets a fuzz target for message parsing, plus one target for unit rendering.

### Units composed by the helper

A unit holds the fixed directives from 02-runtime, plus values from the spec:

- `User=rk-<app>` and `Group=rk-<app>`;
- `ExecStart=<program> <arguments…>`, with each argument escaped for systemd quoting rules, `%` turned into `%%`, and `$` into `$$`. Control characters and NUL are rejected while parsing;
- `WorkingDirectory=/srv/rakitra/apps/<app>/releases/<id>`;
- `Environment=PORT=<port>` and `EnvironmentFile=/etc/rakitra/env/<app>.env`;
- `StateDirectory=rakitra-apps/<app>`;
- `SocketBindAllow=tcp:<port>` and `SocketBindDeny=any`;
- `MemoryMax`, `CPUQuota` and `TasksMax` from the app's resource limits;
- `LogExtraFields=RAKITRA_APP=<app>` (since 3.7b), so the helper can read instance logs without build entries;
- full hardening from [02-runtime](../02-runtime.md#native-systemd-or-openrc).

The program must be a normalized absolute path under the app's release directory or `/srv/rakitra/toolchains/`. It runs as `rk-<app>` in a full sandbox, so this restriction is only an extra layer.

### Code layout

- **`rakitra-helper`**: `ServiceManager` (systemd now, OpenRC in M8), unit rendering, user operations and env file copying, as in 09-platform-support.
- **`rakitra-runtime`** (3.2): the `RuntimeDriver` trait on the `rakitrad` side ([02-runtime](../02-runtime.md)) and its native implementation. That implementation calls the helper for operations that need root and `systemctl show` for status.
- **3.2 needs no new dependency** (`zbus` is not used), so the dependency marker on that step goes away. `zbus` is removed from the list of main crates in 01-architecture.

## Consequences

- **Easier**:
  - A compromised `rakitrad` cannot become root through a unit or env file. At most it runs code as `rk-<app>` in the sandbox, which it could already do.
  - The helper and `rakitrad` gain no dependencies.
- **Harder**:
  - Unit rendering and `ExecStart` escaping are root code that must be correct. It is tested per character, with property tests, fuzzing, and `systemd-analyze verify` in the system test VM.
  - Operations that run `useradd` and `systemctl` can only be tested for real in a VM ([ADR 0006](0006-system-test-vm.md)). In unit tests the external program is replaced by a fake runner that records the arguments.
  - `rakitrad` needs a total env var limit per app, so the env file always fits in the 2 MiB limit. This goes into step 3.7, including changes in `rakitra-db` and the API. The limit is 1 MiB per app, counted like a process environment ([ADR 0015](0015-env-file-and-app-logs.md#env-file)).
  - The installer (M6) must create `/srv/rakitra/apps` and `/srv/rakitra/toolchains` owned by `rakitrad`, and `/etc/rakitra/env` owned by root with mode `0700`.
- **Documents updated** (after the ADR is accepted, in the same branch as the 3.1 code):
  - 02-runtime (release layout);
  - 09-platform-support (`ServiceManager` in the helper);
  - 01-architecture (`zbus` removed, new paths);
  - roadmap 3.1 (status through `rakitrad`) and 3.2 (no dependency marker, `RuntimeDriver`);
  - 04-security (env files owned by root, not by the app user).
- **Tests and CI**:
  - A new fuzz target for every helper request and for unit rendering.
  - The helper budget test is extended with the new requests.
  - System tests in the VM for users, units and services.

## Amendment 3.1

Clarifications made during implementation, without changing the decision:

- `install_env_file` only carries `{ app }`. The staging directory is not sent by `rakitrad`. The service unit written by the installer gives it to the helper through `--env-staging-dir` (default `/var/lib/rakitra/env-staging`). So, following the rule above, no path is accepted whole from `rakitrad`. The file ownership check still applies.
- The `O_NOFOLLOW` and `O_NONBLOCK` flags come from the `libc` crate, added as a direct dependency of the helper. Owner approval: 2026-12-12. The crate was already in the dependency tree through `tokio`, and only its constants are used.
- Start enables the unit (`systemctl enable --now`) so the app comes back after a reboot. Stop disables it (`disable --now`), while restart only runs `restart`. The unit has `[Install] WantedBy=multi-user.target`, `TasksMax=512`, `TimeoutStopSec=30` and `UMask=0077`.
- `remove_unit` for a unit that does not exist counts as done without calling `systemctl`. A unit that fails to stop is not deleted.
- Programs run by the helper have a 60 second timeout. `userdel` exiting with code 8 (the user still has processes) is answered as `in_use`.
- `remove_unit` for a unit whose file is already gone still runs `disable --now` and `daemon-reload`, because an earlier attempt may have deleted the file and then failed to reload. A failing `disable` on this path is only logged, because it means systemd no longer knows the unit.
- The helper only answers after the request is done. The longest request runs two programs in a row, so `rakitrad` waits up to 150 seconds for an answer (`HELPER_ANSWER_TIMEOUT`, read with `helper_answer_limits()`). On shutdown the helper also waits 150 seconds for a running request, so the helper service unit written by the installer (M6) must use a larger `TimeoutStopSec=`.
- Temporary files for units and env files get a unique number per write, so two concurrent writes each replace the file whole. The last one wins, and no file is cut short. `useradd` exiting with code 9 (name already used) is checked again in `/etc/passwd`: a user marked as Rakitra means done, and a user without the mark means `not_rakitra`. Any other `useradd` failure, including one stopped by the timeout, still fails. Leftover temporary files (after a crash, or because deletion failed) are removed when the helper starts, and leftover env files of an app are removed with its data.
- `/etc/passwd` is read as bytes, because the comments of other users are not necessarily UTF-8.
- `EnvironmentFile=` is mandatory: `rakitrad` always installs the env file before start, including an empty file for an app without env vars. So an app never runs without its secrets because of a wrong order.
- Variables from the env file override `Environment=PORT=`. `rakitrad` never writes `PORT` into the env file, because `EnvVarName` refuses it, and the port itself is still locked by `SocketBindAllow=`.
- `SocketBindAllow=` only restricts the port, not the address. An app listening on `0.0.0.0:<port>` is not yet held back by the unit, while a directive that restricts addresses (`IPAddressAllow=`) would also block the app's outgoing connections. Blocking ports 20000 to 29999 from interfaces other than loopback is the job of the firewall in step 6.3, for every security profile.

## Amendment 3.4b

The helper allowlist gains one request, `run_build`, which runs a build step as `rk-<app>` through `systemd-run` ([ADR 0012](0012-builds-and-toolchains.md#amendment-34b)). The program is `/usr/bin/systemd-run`, with a timeout of the remaining build time plus 60 seconds, not 60 seconds like other helper programs. An instance unit whose program comes from a toolchain gets `Environment=PATH=` with that toolchain's `bin` in front. Step 3.5b adds `fetch_git`, which clones a Git repository as `rk-<app>` with the same unit and a limit of 10 minutes plus 60 seconds ([ADR 0011](0011-deployments-and-releases.md#amendment-35b)).

## Amendment 3.7b

The helper allowlist gains one request, `read_logs { app, after, max }`, which reads app logs with `/usr/bin/journalctl` and only returns entries from that app's instance units ([ADR 0015](0015-env-file-and-app-logs.md#helper-request-read_logs)). `rakitrad` still is not a member of the `systemd-journal` group. Instance units now carry `LogExtraFields=RAKITRA_APP=<app>`, so the helper matches `_UID` and `RAKITRA_APP` and build entries of the same user are not read. This request raised the IPC protocol to version 4, and gets the fuzz target `helper_logs` for the `journalctl` output reader.

## Amendment 5.5d: `publish_site` and `remove_site`

The helper allowlist gains two requests for static sites: `publish_site { app, deployment, release, dir }` and `remove_site { release }`. The details, including symlink safe copying and its limits, are in [ADR 0020](0020-static-sites.md#helper-requests). Two new failure codes: `site_invalid` and `site_too_large`.

## Amendment: app directory isolation

Approved by the owner (2026-12-13). This changes D2: app directories are no longer open to other app users.

- **`/srv/rakitra/apps/<app>`** is now owned by `rakitrad` with group `rk-<app>` and mode `0750`, not `0755`. `rakitrad` remains the owner and writes sources and releases there. `rk-<app>` reads through its group, while other app users cannot enter. The content below (`releases/`, `sources/`) stays `0755`/`0644`, because closing the top directory is enough.
- **The helper creates that directory**, during `create_app_user`, once the user exists. `rakitrad` cannot give a directory to group `rk-<app>` because it is not a member of that group. `rakitrad` no longer creates the app directory. It only creates `releases/` inside it, and a build copy is refused when the app directory does not exist. The IPC request does not change.
- **Helper checks**:
  - the directory is opened with `O_DIRECTORY | O_NOFOLLOW`, then owner and mode are changed through that handle (`fchown`, `fchmod`), so a symlink or a directory swapped in after the check is never changed;
  - the app directory is only taken over if it is owned by `rakitrad`, or owned by root and still empty (left by another concurrent call, or by a helper that stopped before handing it over). A directory owned by another user is refused with `not_rakitra`.
- **No setgid**: the kernel clears the `S_ISGID` bit when `chmod` is done by a non member of the group, and `rakitrad` changes the mode of directories below. Isolating the top directory is enough.
- **App users** with uid or gid 0 in `/etc/passwd` are not considered created by Rakitra, even if the comment matches. A `useradd` that succeeds but leaves no user in `/etc/passwd` counts as failed (`command_failed`).
- For existing apps, the directory is closed at the next `create_app_user`, meaning the next deploy or start.
