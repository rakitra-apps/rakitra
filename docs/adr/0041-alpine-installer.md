# 0041 · The Alpine installer: OpenRC scripts, a file based master key and host hardening without systemd

- **Status**: Accepted
- **Date**: 2026-12-24
- **Proposed by**: project maintainers
- **Approved by**: owner, 2026-12-23 (instruction to finish M8 following the recommendations; the master key was deferred to 8.4 when the 8.2 plan was approved)

## Context

After [ADR 0040](0040-openrc-service-manager.md), apps can run on OpenRC, but Rakitra itself could not be installed on Alpine: `install.sh` refused hosts without systemd, there were no scripts for `rakitrad`, the helper and the proxy, `sysusers.d`/`tmpfiles.d` do not exist in busybox, and `rakitrad` only accepted the master key from systemd `LoadCredential=` ([ADR 0008](0008-secret-encryption.md)). `hardening.rs` also used `systemd-run`, `systemctl` and `apt`.

## Decision

1. **One OpenRC script per service** in `packaging/openrc/` (`rakitra-helper`, `rakitra-proxy`, `rakitrad`, `rakitra-agent`, `rakitra-firewall`), installed to `/etc/init.d` with the same placeholders as the systemd units. All use `supervise-daemon` with `respawn_max=0` and the same `command_user=` and `umask=0077` as the units. The directories under `/run/rakitra` are made by `checkpath` in the helper's `start_pre` (one place, because each daemon needs the directories of the others). The proxy binds ports 80 and 443 through the file capability `cap_net_bind_service` (`setcap`, set again on every install), because `supervise-daemon` cannot grant ambient capabilities.
2. **Users and directories** are made by `install-files.sh` with busybox `addgroup`/`adduser` and `mkdir`/`chmod`/`chown`, with the same users, groups and modes as `sysusers.d` and `tmpfiles.d`. Packages installed with `apk add`: `git`, `nftables`, `libcap-utils`, `su-exec`, `shadow` (for the `useradd` the helper uses).
3. **The master key on OpenRC is a file owned by `rakitrad`**: `/etc/rakitra/keys/master-1.key`, mode `0400`, directory `0700`, both owned by `rakitrad`; `rakitrad` runs with `--key-dir /etc/rakitra/keys`, so the `keys.rs` rule (owned by root or `rakitrad`, closed to others, 32 bytes) still applies. **A weaker guarantee than systemd**: there is no sealing to a TPM or host key, and a compromised `rakitrad` can read that file. The installer prints a warning to back the key up off the server. There is no equivalent of `MemorySwapMax=0`; Alpine does not use swap unless the owner turns on the swap step.
4. **cgroup v2**: `install-files.sh` sets `rc_cgroup_mode="unified"` in `/etc/rc.conf` (OpenRC mounts hybrid by default). The change only takes effect after a reboot; if `/sys/fs/cgroup` is not cgroup2 yet, the installer prints reboot instructions. Until then `rakitra-run` refuses to start (fail closed, [ADR 0039](0039-rakitra-run.md)). The installer also registers the `cgroups` service in the `sysinit` runlevel, because Alpine cloud images do not, and checks the result through `/proc/mounts` (busybox `stat` does not recognise cgroup2). Services are started with `stop` then `start` in order: the helper `restart` restarts its dependent services in the background, so the next command collides.
5. **Host hardening on OpenRC** (`hardening.rs`, chosen through `Init`):
   - *Firewall way back*: without `systemd-run`, the helper writes a fixed script (`/run/rakitra/firewall-revert.sh`, `0700`: `sleep 60` then `exec nft ...`) and starts it in the background with `start-stop-daemon --background --make-pidfile`. That process outlives the helper, just like a transient timer. "Still scheduled" is `start-stop-daemon --status`; confirmation is `--stop`.
   - Firewall at boot: the `rakitra-firewall` script, added with `rc-update add` on confirmation.
   - `sshd`: `rc-service sshd reload`. The configuration file stays `sshd_config.d/00-rakitra.conf`.
   - `sysctl`, `mkswap` and `swapon` use Alpine paths (`/sbin/...`).
   - *Automatic security updates*: Alpine has no `unattended-upgrades` and `apk` has no "security only" mode. The step writes `/etc/periodic/daily/rakitra-security-updates` (`apk upgrade`) and makes sure `crond` is running. This means all packages are upgraded within the same Alpine release branch, not only security related ones; there is no automatic reboot.
6. **`install.sh`** accepts `alpine 3.25` (`3.25.x`), picks the init from the distribution, then checks that this init is the one running. `install-files.sh` gets `--init systemd|openrc` (without `--init`: detected from the host; with `--root`: systemd). `join` uses `su-exec` and `rc-service` on Alpine.

## Consequences

- The systemd unit sandbox for `rakitrad`, the helper and the proxy (`ProtectSystem`, `SystemCallFilter`, `MemoryDenyWriteExecute` and so on) does not exist on Alpine. The remaining guarantees are: separate users, directory modes, `command_user`, and the `rakitra-run` sandbox for apps. The list is in [09-platform-support](../09-platform-support.md#features-that-are-not-equivalent-on-openrc).
- Alpine 3.20 is no longer listed as supported by the installer: the version tested in `tools/vm` is 3.25.
- Not yet proven on a real Alpine (done in 8.5): the `rc-service status` text, `capabilities`/`setcap` on the proxy, `umask=` in `supervise-daemon`, `Include sshd_config.d` in Alpine sshd, and `rc-update add` on an existing script.
