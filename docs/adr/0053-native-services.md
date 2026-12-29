# ADR 0053: Native services of a server

- **Status**: Proposed
- **Date**: 2026-12-27

## Context

[ADR 0048](0048-server-management-security.md) puts the native services of a server at the `full` level and says that the units of Rakitra, SSH and the firewall cannot be stopped or disabled through them. Step 3.9 of Phase 2 decides how they are listed and changed.

## Decision

- Listing, logs and changes all need `full`, so none of them works through the public panel. Changes (start, stop, restart, enable, disable) also need sudo mode and are written to the audit log with how they ended.
- Only services are handled: no sockets, timers, mounts or targets. A name is letters, digits, `_`, `.`, `-`, `@` and `:`, so it is never an option or a path. `.service` is added for systemd.
- With systemd the name is first resolved with `systemctl show`, and the action goes to the unit's `Id`. The protections below are checked against every name of the unit, so an alias does not get around them. With OpenRC the script's link target is checked as well.
- Refused (`409`):
  - every change to `rakitra*` and `rk-*`, which are Rakitra and its apps;
  - stop and disable of `ssh`, `sshd`, `dropbear`, `nftables`, `ufw`, `firewalld`, `iptables`, `ip6tables` and `netfilter-persistent`;
  - every change to the services that power the server off, reboot, suspend or enter a rescue shell.
- With OpenRC, stop and restart use `rc-service --nodeps`, so stopping the network does not also stop SSH. The state is read from `/run/openrc` and `/etc/runlevels`; enable and disable use the `default` runlevel.
- Logs are the last lines of the unit in the journal. OpenRC keeps no log per service, so the request answers `409` there.

## Options considered

- **Listing at `view`**: more convenient, but ADR 0048 places native services at `full`, and names and states of services help an attacker.
- **An allow list of services the owner may change**: safer, but it would need its own configuration and ADR 0048 already gates this behind root raising the level.
- **D-Bus to systemd** instead of `systemctl`: typed answers, but a new dependency in the helper and nothing for OpenRC.

## Consequences

- The protections do not make `full` safe: stopping another service, such as the network, can still cut the owner off. They only stop the usual mistakes.
- `ssh.socket`, used by Ubuntu 24.04, is not a service and is therefore never touched.
- The output of `systemctl`, the journal and OpenRC's directories is checked against real systems by the system test of 3.10.
