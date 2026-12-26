# 0024 · Host hardening through the helper: a firewall with confirmation

- **Status**: Accepted
- **Date**: 2026-12-23
- **Proposed by**: project maintainers
- **Approved by**: owner, 2026-12-23 (the M6 plan, step 6.3)
- **Updates**: [ADR 0010](0010-native-runtime-systemd.md) (the list of helper requests) and [04-security](../04-security.md#server-hardening-profiles)

## Context

The hardening profiles ([04-security](../04-security.md#server-hardening-profiles)) need changes outside Rakitra's directories: firewall, `sshd`, sysctl, swap and automatic updates. All of them can only be done by root, so they go through `rakitra-helper`. Two things make them different from other helper requests:

1. **A wrong firewall or `sshd` change cuts the administrator off from the server**, and a server without a console (a cheap VPS) cannot be recovered remotely.
2. These requests change the whole host, not one app. The list of helper requests is an allowlist ([ADR 0002](0002-ipc-wire-format.md)), so every change needs its own request with typed fields, not a command.

## Options considered

1. **Load the rules and hope.** Simple, but one mistyped port cuts off access.
2. **Confirmation with a timer inside the helper.** A helper that dies (OOM, restart) takes its timer with it, and the wrong rules stay.
3. **Confirmation with a transient systemd timer.** The way back is scheduled before the rules are loaded, and the timer lives without the helper.

## Decision

Option 3.

### Requests

| Request | Content |
|---|---|
| `apply_firewall { ssh_port }` | Loads the `inet rakitra` table. |
| `confirm_firewall` | Saves the rules under test. |
| `harden { step }` | One step: `sysctl`, `swap`, `auto_updates` or `ssh`. |

`ssh_port` is the type `SshPort`: 1 to 65535, not 80, not 443, and not an app port (20000 to 29999). No free strings, paths or arguments come from `rakitrad`; all file content and command lines are fixed text in the helper. The IPC protocol rises to 13.

### Firewall

Rules (table `inet rakitra`, one `input` chain): policy `drop`; loopback accepted; state `invalid` dropped; `established,related` accepted; **TCP 20000 to 29999 dropped** (app ports are only reachable through loopback by the proxy, [ADR 0010](0010-native-runtime-systemd.md#amendment-31)); ICMPv6 accepted (NDP); ping limited to 10 per second; TCP 80, 443 and the SSH port accepted. The `forward` and `output` chains are not touched.

The rules file starts with `add table` and `delete table`, so loading it replaces the table, whether it exists or not.

Order of `apply_firewall`:

1. Refuse (`firewall_pending`) if the revert timer is still active: one change at a time.
2. Write the rules to `/etc/rakitra/firewall.nft.pending` (0600) and check them with `nft -c`.
3. **Schedule the way back** with `systemd-run --on-active=60s`: load `/etc/rakitra/firewall.nft` if it exists (rules confirmed earlier), or delete the table if none ever were.
4. Load the new rules. If that fails, cancel the timer.

`confirm_firewall` only succeeds while the timer is still active (the 60 second window has not passed). It moves the pending file to `firewall.nft`, enables `rakitra-firewall.service` (which loads it at boot), then stops the timer. After the window has passed, `confirm_firewall` is refused (`nothing_pending`): the old rules are back already, and rules that are no longer active must not be saved.

The caller (the `rakitra setup` wizard, 6.4) loads the rules, then asks the user to open a **new** SSH session and confirm from that session. A session that is already open survives because `ct state established` is accepted, so it proves nothing; a new session does.

Closing SSH to the public (the strict profile) waits for WireGuard in M7. Until then the SSH port is always open.

### Hardening steps

- **sysctl**: `/etc/sysctl.d/90-rakitra.conf` (rp_filter, no redirects and source routes, syncookies, `kptr_restrict`, `dmesg_restrict`, `protected_*`, `suid_dumpable`), loaded with `sysctl -e -p`. `ip_forward` is not touched (WireGuard in M7 manages it itself).
- **swap**: a 1 GiB file `/var/swap/rakitra.swap`, created 0600 from the start, `fallocate`, `mkswap`, `swapon`, and a line in `/etc/fstab`. Only once: an existing file counts as done. A failure halfway removes the file so it does not count as done.
- **auto_updates**: writes `/etc/apt/apt.conf.d/52rakitra-auto-upgrades` and enables the apt timers. Refused (`not_installed`) if `unattended-upgrades` is not installed; the caller installs that package, not the helper (the helper does not access the package network).
- **ssh**: `/etc/ssh/sshd_config.d/00-rakitra.conf` (`00` so it is the first value `sshd` reads): no passwords, no root password login, `MaxAuthTries 3`. **Refused (`no_ssh_key`) if no login (root, or a user with uid 1000 or higher and a shell) has a key line in an `authorized_keys` regular file** (not a symlink). The file is checked with `sshd -t`; if rejected, the old content is restored. Then `systemctl reload ssh`, which does not cut open sessions.

## Consequences

- The guarantee given: wrong rules revert by themselves within 60 seconds without a running helper, and SSH passwords are not turned off when there is no key at all.
- **Limit of the guarantee:** the key check only makes sure that a key *exists*, not that its holder is the administrator who is typing. An administrator who only has a password and added someone else's key will be locked out. The wizard shows the fingerprints of the keys found before running this step.
- The helper unit uses `ProtectHome=read-only` (previously `yes`) so it can read `authorized_keys`. The helper runs as root and still does not write to `/home`.
- The helper writes in `/etc/ssh`, `/etc/sysctl.d`, `/etc/apt`, `/etc/fstab` and `/var/swap`. All paths are fixed and cannot be set from outside.
- The firewall revert uses `systemd-run`, already used by build and fetch; there is no new dependency.
- ufw and firewalld are not managed here; disabling them is part of the wizard (6.4).
- Distributions that do not use `ssh.service` (for example the name `sshd.service`) are not supported; the installer only accepts Debian and Ubuntu ([ADR 0008](0008-secret-encryption.md#amendment-61-hosts-without-systemd-creds)).
