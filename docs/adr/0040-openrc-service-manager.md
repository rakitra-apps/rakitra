# 0040 · The OpenRC `ServiceManager`: units, status, logs and builds on Alpine

- **Status**: Accepted
- **Date**: 2026-12-23
- **Proposed by**: project maintainers
- **Approved by**: the 8.2 plan approved by the owner, 2026-12-23 (status, logs and builds are part of 8.2; logs go to a file; the master key is deferred to 8.4). ADR approved by the owner, 2026-12-23.

## Context

[ADR 0039](0039-rakitra-run.md) provides `rakitra-run`, but nothing calls it. In the code, systemd is hard wired in four places:

| Part | Today (systemd) |
|---|---|
| Write, remove, start, stop units | `bins/rakitra-helper/src/unit.rs`: unit files and `systemctl` |
| Instance status | `rakitrad` runs `systemctl show` without root ([ADR 0010](0010-native-runtime-systemd.md)) |
| App logs | the helper runs `journalctl` ([ADR 0015](0015-env-file-and-app-logs.md)) |
| Build | the helper runs `systemd-run --wait` with the unit sandbox ([ADR 0012](0012-builds-and-toolchains.md)) |

Alpine has no systemd, journal or `systemd-run`. For apps to be deployed, have their status shown and their logs read on Alpine, all four need an equivalent. Host hardening (`hardening.rs`: the firewall recovery timer, reloading `ssh`) also uses `systemctl`, but that belongs to the Alpine installer and setup in 8.4, not here.

## Decision

1. **A `ServiceManager` trait in the helper**, with two implementations: `Systemd` (the existing `unit.rs` code, behaviour unchanged) and `OpenRc`. The choice happens once when the helper starts: `/run/systemd/system` exists means systemd; `/run/openrc` exists means OpenRC; otherwise the helper refuses to start with a clear message (no guessing, in line with [09-platform-support](../09-platform-support.md)). `System` stores the choice as an enum, so there is no `dyn` and no allocation. The IPC contract (`WriteUnit`, `RemoveUnit`, `Service`) does not change.
2. **Units on OpenRC**, per instance, written by the helper from a typed spec, never from outside text:
   - `/etc/init.d/rakitra-<app>--<port>` (root, `0755`), an `openrc-run` script with `supervisor=supervise-daemon`, `command=/usr/local/libexec/rakitra/rakitra-run`, `command_args=` holding one spec path, `respawn_delay=2`, `respawn_max=0`, `depend() { need net }`. There are no secrets, app arguments or env in the script: everything is in the spec and env file that `rakitra-run` reads while root.
   - `/etc/rakitra/run/<app>--<port>.json` (root, `0600`, directory `0700`): the same `UnitSpec` that `rakitra-run` reads ([ADR 0039](0039-rakitra-run.md)). Written atomically before the script.
   - start: `rc-update add <unit> default` then `rc-service <unit> start`; stop: `rc-service <unit> stop` then `rc-update del <unit> default`; restart: `rc-service <unit> restart`. Removing an instance: stop, `rc-update del`, delete the script and spec, then remove the cgroup directory `/sys/fs/cgroup/rakitra/<app>--<port>` (ADR 0039, consequences).
   - `supervise-daemon` restarts a process that exits with any code, while systemd `Restart=on-failure` only does so on failure. This difference is recorded in 8.3.
3. **The helper allowlist grows** only by `rc-service` and `rc-update` (fixed absolute paths in `runner.rs`, empty environment, separate arguments, no shell, like `systemctl`). Unit names in arguments are always the result of `unit_name`.
4. **Degradation setting.** `--allow-degraded` for `rakitra-run` is added to `command_args` only if the file `/etc/rakitra/run.allow-degraded` exists (root, `0600`; made by the owner, there is no API to make it). The default is fail closed.
5. **Status on OpenRC** is read by `rakitrad` without root and without calling `rc-service` (which needs root for some operations): the helper is not involved. `rakitrad` reads `/run/openrc/supervise-<unit>.pid` or `/run/<unit>.pid` and `/proc/<pid>` for `MainPID`, and the presence of the script in `/etc/init.d` for `NotFound`. Mapping to `InstanceState`: live pid means `Active`; script present, no pid, and scheduled in the `default` runlevel means `Failed`; present but not scheduled means `Inactive`; no script means `NotFound`. `NRestarts` is not available from `supervise-daemon`; its value is `0` and the UI shows "not available" (8.3). Details and file names are confirmed in 8.2c against a real Alpine; if it cannot be read without root, status moves to a read only helper request `Status`, without changing `RuntimeDriver`.
6. **Logs on OpenRC** go to a file, not syslog: syslog has no reliable cursor and mixes the logs of all apps.
   - The script's `output_log` and `error_log` point at one file `/var/log/rakitra/<app>.log` (root `0600`, directory `0700`; `supervise-daemon` opens it as root with `O_APPEND`, the app only inherits the fd).
   - The helper reads that file itself (not another program): one line is one entry; `priority` is always `info` because stdout and stderr are not told apart (recorded in 8.3); the limits on lines, entry count and concurrent reads are the same as on the journal path ([`LOG_OUTPUT_LIMITS`](../../bins/rakitra-helper/src/logs.rs), `MAX_LOG_READS`).
   - Cursor: `<generation>.<offset>` (the byte at the end of the last line read; the generation rises on every rotation) so it passes `LogCursor`. A cursor from another generation is read as the start of that generation's file.
   - `copytruncate` rotation by the helper when the file exceeds 8 MiB, checked at `ReadLogs`, `Service` (start and restart) and `WriteUnit`; one old copy (`.1`) is kept. The file is removed with the app (`remove_app`).
7. **Builds on OpenRC** without `systemd-run`: the helper runs `rakitra-run --build <spec>` as a child process. The `rakitra-run` build mode (part of 8.2d) uses the same locks except: TCP bind is not restricted, connect is free, only the app build cache and a private `/tmp` are writable; cgroup `rakitra/build-<app>` with `memory.max=1G`, `cpu.max` as many as the cores, `pids.max=512`. When time runs out, the helper writes `1` to `cgroup.kill` and waits for the cgroup to be empty, so no build process is left behind. The limit of one build at a time, the 30 minute limit and the source copy flow remain in `build.rs` and do not change.
8. **The master key** on OpenRC (docs/04) is not included here; it is decided with the installer in 8.4.
   - **Changes in 8.2c** (implementation result): status is read by `rakitrad` with `rc-service <unit> status` (without root; the text `status: <word>` from stdout and stderr, the exit code is not used because `stopped` and `crashed` exit non zero): `started` is `Active`, `starting` is `Activating`, `stopping` is `Deactivating`, `stopped` and `inactive` are `Inactive`, `crashed` is `Failed`, anything else is `Other`; a missing script is `NotFound`. `MainPID` is read from `/run/<unit>.pid` and `/proc` (not verified on a real Alpine: 8.3/8.5). Logs: the cursor has the form `g=<generation>;o=<offset>` (the characters `;` and `=` already pass `LogCursor`), the generation is stored in `/var/log/rakitra/<app>.gen`; `priority` is `None` (not `info`, because stdout and stderr are not told apart), `time` is the file's last write time (the file has no per line timestamp), and `port` is the port of the instance with the newest script. A final line without a newline is not sent until it is complete. The log file is removed with the app.
   - **Changes in 8.2d** (implementation result): not a separate `--build` mode, but `rakitra-run [--allow-degraded] --job /etc/rakitra/run/build-<app>.json`. The helper writes a `JobSpec` (program, arguments, working directory, read paths, write paths, env, memory, CPU and pid limits) as a root owned 0600 file; `rakitra-run` builds the same `Plan` as for an instance (cgroup `rakitra/build-<app>`, mount namespace, Landlock, seccomp, uid change), so the build sandbox is identical to the app sandbox, with bind port 0 and without the `PORT` variable. The step time limit is the helper runner timeout (without `GRACE`); after every step, successful or not, the helper writes `1` to `cgroup.kill` and waits for `cgroup.procs` to be empty. Running out of time on OpenRC is reported as `BuildFailed`/`FetchFailed` ("ran out of time"). `git clone` uses the same path: credentials stay in a root file (`env_file`) read by `rakitra-run`, like `EnvironmentFile=` on systemd. `umask` is inherited from the helper (expected to be 022; not verified on a real Alpine).
9. **Split**: 8.2a refactor to the trait (systemd unchanged); 8.2b OpenRC units and allowlist; 8.2c status and logs; 8.2d build. There are no new dependencies.

## Consequences

- Apps on Alpine get the full `rakitra-run` isolation, and every path (deploy, status, logs, build) works without systemd. The `RuntimeDriver` contract and helper IPC do not change.
- What is not equivalent is recorded and shown in 8.3: restart on exit code 0, no `NRestarts`, no log priority, no separate `ProtectClock`/`ProtectHostname`.
- OpenRC logs are limited to 2 × 8 MiB per app; old entries disappear sooner than in the journal.
- The helper surface grows by two programs (`rc-service`, `rc-update`) and one log file read path; both are guarded by the allowlist, names from types and size limits.
- Documents updated: [02-runtime](../02-runtime.md), [09-platform-support](../09-platform-support.md), [ADR 0039](0039-rakitra-run.md) (the "Integration" part), the Phase 1 roadmap.
- Tests: rendering of scripts and specs (golden), the commands run (fake runner), status mapping from a fake directory, cursor and log rotation (limits, old generation, overlong line), cgroup kill when a build runs out of time; the isolation suite on OpenRC follows in 8.3.
