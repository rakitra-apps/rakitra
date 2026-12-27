# 09 · Platform support

This page lists the processors and distributions Rakitra targets, how differences between distributions are handled, and what behaves differently on OpenRC.

## CPU architectures

x86_64 and aarch64. Binaries are built statically (musl) so they run on every distribution, including Alpine, without depending on a glibc version.

## Distributions

| Tier | Distributions | What it means |
|---|---|---|
| 1 | Debian 12 and 13, Ubuntu 22.04 and 24.04, Alpine 3.25 ([installer](adr/0041-alpine-installer.md)) | Fully tested in CI on every pull request and release |
| 2 | Rocky, Alma and RHEL 9 or newer, Fedora | Tested in CI on every release; bugs are fixed at normal priority |
| 3 | Arch, openSUSE, Gentoo | Best effort and community support |

## Per-distribution abstraction

Differences between distributions are isolated behind three traits in `rakitra-helper`:

| Trait | Implementations |
|---|---|
| `ServiceManager` | systemd, OpenRC |
| `PackageManager` | apt, dnf, apk, pacman, zypper |
| `Firewall` | nftables directly (the same on every distribution, table `inet rakitra`) |

### Features that differ on OpenRC

Isolation (`rakitra-run`: user, capabilities, cgroup, mounts, Landlock, seccomp) is the same on both init systems and is tested with the same `isolation` scenario ([ADR 0040](adr/0040-openrc-service-manager.md)). `rakitra-run` only runs apps under OpenRC. On systemd images whose kernel does not have Landlock ABI 4 yet (Debian 12, Ubuntu 22.04), the scenario first checks that `rakitra-run` refuses to start, then checks the rest of the sandbox with `--allow-degraded`.

The differences are in process supervision and logging. The CLI, API and web UI (Phase 2) must show them as they are and never hide them:

| Feature | systemd | OpenRC (`supervise-daemon`) |
|---|---|---|
| Restart when the process exits with code 0 | no (`Restart=on-failure`) | yes |
| Restart count (`restarts`) | `NRestarts` | not available: always 0 |
| Log priority | from the journal | not available: `priority` is empty |
| Time of a log entry | per line | time the log file was last written |
| Log storage | journal | `/var/log/rakitra/<app>.log`, 2 × 8 MiB per app |
| Separate `ProtectClock` and `ProtectHostname` | yes | no |
| `/dev/shm` inside the app sandbox | present | absent |
| Building and running Node apps | yes | not yet: the pinned Node binary is built for glibc ([ADR 0012](adr/0012-builds-and-toolchains.md)). Go, binary and static sites work |

The `restarts` and `priority` fields in the API are `null` or 0 on OpenRC. A client that displays them must say "not available on OpenRC" instead of showing a misleading 0.

The init system is detected once, when the helper starts (`/run/systemd/system` or `/run/openrc`; without either, the helper refuses to start). The distribution is detected from `/etc/os-release`. An unrecognised distribution is rejected at setup with a clear message. Rakitra never guesses silently.

## Containers

Planned for Phase 2 ([ADR 0045](adr/0045-container-runtime.md)): rootless Podman on every tier 1 distribution, so Podman 3.4 (Ubuntu 22.04) is the oldest supported version. Older systemd accepts fewer sandbox directives on a container unit, and Rakitra uses the strongest set each server accepts. On Alpine, `rakitra-run` has a container mode without `no_new_privs`, so the host sandbox is weaker there, and Docker is not supported ([amendment 1.7c](adr/0045-container-runtime.md#amendment-17c)). `rakitra-run --podman` is the exception to the isolation described above.

## Minimum requirements

- Linux kernel 5.15 or newer (Landlock, cgroup v2, `SocketBindAllow`) and nftables.
- 1 vCPU, 512 MB of RAM and 5 GB of free disk, not counting what applications need.
- Root access during installation.

## Clients

| Binary | Platforms |
|---|---|
| `rakitra` (CLI and TUI) | Linux, macOS, Windows |
| `rakitra-vpn` | Linux and macOS (Phase 3), Windows (Phase 4) |
