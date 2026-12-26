# 0039 · `rakitra-run`: the sandbox launcher for OpenRC

- **Status**: Accepted
- **Date**: 2026-12-23
- **Proposed by**: project maintainers
- **Approved by**: owner, 2026-12-23 (the 8.1 plan: the `landlock` and `seccompiler` crates, fail closed without Landlock, `bins/rakitra-run`)

## Context

On systemd, the helper writes the app sandbox as unit directives ([ADR 0010](0010-native-runtime-systemd.md)). OpenRC has no such directives. [02-runtime](../02-runtime.md#native-systemd-or-openrc) sets out the `rakitra-run` launcher that wraps the app before `exec`, with roughly equivalent isolation. This document sets its form. Integration with `supervise-daemon` and the helper is 8.2.

## Decision

1. **One argument: the spec file.** `rakitra-run [--allow-degraded] <spec.json>`. The file content is the same `UnitSpec` as for systemd units ([rakitra-ipc](../../crates/rakitra-ipc/src/helper.rs)), so its types, limits and `deny_unknown_fields` are not duplicated. The helper writes it at `/etc/rakitra/run/<app>--<port>.json` (8.2). The launcher refuses a file that is not owned by root, is writable by group or other, is larger than 64 KiB, or is not a regular file; the file name must equal `<app>--<port>` from the spec. No shell, no other arguments.
2. **Lockdown order**, all in one process without `fork`, then `exec`:
   1. read the spec and env file (`/etc/rakitra/env/<app>.env`, root `0600`, format [ADR 0015](0015-env-file-and-app-logs.md)) while still root;
   2. cgroup v2: `/sys/fs/cgroup/rakitra/<app>--<port>` with `memory.max`, `cpu.max`, `pids.max` (512, the same as `TasksMax`), then move itself into it;
   3. private mount namespace (`unshare`): `/` made `rprivate` then bind mounted read only; `/tmp` a private tmpfs (`nosuid,nodev`); `/dev` a tmpfs holding `null`, `zero`, `full`, `random`, `urandom`; `/proc/sys` and `/sys` read only; only the app data directory (`/var/lib/rakitra-apps/<app>`, made by the helper, owned by `rk-<app>`) is writable;
   4. `no_new_privs`, `setgroups([])`, `setgid`, `setuid` to `rk-<app>` (read from `/etc/passwd`, UID and GID not 0), drop the bounding set, capabilities and ambient set;
   5. Landlock: the ruleset is created and its paths are opened while still root (step 3), then enforced here, after the identity changes;
   6. seccomp, last;
   7. `chdir` to the release, a fresh environment (`PORT`, `PATH`, the env file content), `execve` the program.
   A failure at any step stops the launch with a non zero exit code and a message on stderr: an app never runs with half a sandbox.
3. **Landlock** (the `landlock` crate, best available ABI): read and execute for `/usr`, `/lib`, `/bin`, `/sbin`, the toolchain directory; read for selected parts of `/etc` (`resolv.conf`, `hosts`, `ssl`, `nsswitch.conf`, `passwd`, `group`, `localtime`), `/proc/self`, a minimal `/dev`; read and execute for the app release; read and write for app data and `/tmp`. Ports: TCP bind only to the instance port (equivalent to `SocketBindAllow`/`SocketBindDeny`), connect unrestricted.
4. **seccomp** (the `seccompiler` crate): an allowlist equivalent to `@system-service` for x86_64 and aarch64, with the action `KILL_PROCESS` for syscalls outside the list, the same as systemd. Only the native architecture is allowed. The list is written in code as a table per architecture and tested by the 8.3 isolation suite.
   The mount namespace uses `rustix::thread::unshare` (only `CLONE_NEWNS`); rustix marks it deprecated because other variants are risky, so the caller uses `#[allow(deprecated)]` with a written reason. Every mount in `/proc/self/mountinfo` is made read only with its original flags kept, except app data and `/tmp`.
5. **Fail closed and `--allow-degraded`.** Never optional: cgroup, user, `no_new_privs`, capabilities, seccomp, mount namespace. Landlock and its parts (files ABI 1, network ABI 4) are required; if the kernel does not support them, `rakitra-run` refuses to run unless given `--allow-degraded`, which logs one `degraded: <feature>` line per missing feature on stderr. The helper only passes that option if the owner turns it on in the configuration (8.2). The UI shows the missing features (8.3).
6. **Dependencies**: `landlock` and `seccompiler` (owner, 2026-12-23), `rustix` with the `thread` and `mount` features, `serde_json`, `clap` (builder). No tokio. `unsafe_code = "forbid"` still applies; `unsafe` only exists in dependencies.
7. **Budget**: 3 MB RSS or less (it only lives briefly before `exec`, which replaces the process), and the binary counts toward the static musl budget.
8. **Split**: 8.1a spec, pure plan and binary skeleton; 8.1b cgroup and identity; 8.1c mounts and Landlock; 8.1d seccomp and fuzz target. Until 8.1d is done, `rakitra-run` refuses to run apps (only `--check`).

## Consequences

- The lockdown plan (paths, cgroup values, Landlock rules) is computed by a pure function from the spec, so it can be tested without root.
- A cgroup left after an app stops is reused by the next instance with the same name; the helper removes it when the unit is removed (8.2).
- Equivalent does not mean identical: there is no separate `ProtectClock`/`ProtectHostname`; seccomp and an empty `CAP` set cover them. Differences are recorded in 8.3.
