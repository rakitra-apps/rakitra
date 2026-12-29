# 0049 · Connections between apps and strict rules

- **Status**: Accepted
- **Date**: 2026-12-27
- **Proposed by**: Claude Code
- **Approved by**: owner, 2026-12-27

## Context

Every native app can reach the port of every other app on `127.0.0.1`. The owner asked for rules that decide which app may reach which, after an incident on another platform where one compromised container spread to all the others over an open network ([roadmap M2](../roadmap/fase-2.md#m2--connections-between-apps), K28). Strict rules are optional per app and off by default, and they cover native, Podman and Docker apps.

## Measurements (2026-12-27)

A hand written `nftables` table in 1 vCPU VMs from the pinned images, with a server per port and one system user per app.

| Checked | Debian 13 | Ubuntu 22.04 | Alpine 3.25 |
|---|---|---|---|
| Rules that match the `rk-<app>` user apply to native apps | yes | yes | yes |
| A `redirect` in the `nat` output hook gives a target a stable port, and changing it moves new connections | yes | yes | not repeated |
| The same rules apply to rootless Podman, because `slirp4netns` or `pasta` sends the packets as `rk-<app>` | yes (`slirp4netns`) | yes (`slirp4netns`) | yes (`pasta`) |
| A container reaches only the declared port: `slirp4netns:allow_host_loopback=true` through `10.0.2.2`, or `pasta -T,<port>` through `127.0.0.1` | yes | yes | yes |
| A Docker container on its own bridge reaches a target through `systemd-socket-proxyd` that runs as the source's user; `input` and `forward` rules on the bridge close the rest, and the internet stays open | yes | not tried | n/a |

`nftables` 1.0.2 refuses `ct original proto-dst` without `meta l4proto tcp` in front of it.

## Decision

### Model

A **connection** belongs to a source app. It has a name, unique in that app, and one target:

- **an app** on the same server, or
- **an address**, `ip:port` on the server's loopback or a private IPv4 network, for example a database the owner runs. The ports of apps (20000 to 29999) and of connections (30000 to 30999), link local addresses (cloud metadata) and public addresses (already reachable) are refused.

A connection to an app gets a **connection port** from 30000 to 30999. It never changes, while the target's instance port changes on every deployment. The source finds its targets in environment variables, `RAKITRA_CONNECT_<NAME>=<ip>:<port>`, whose value depends on the runtime. A new connection needs a redeployment of the source to set the variable (and, for a container, to open the path); removing one takes effect at once. A rootless Podman app on systemd that had a connection keeps the rules that hold its container off the rest of the loopback until a deployment replaces its instances.

### Strict rules

A **strict** app:

- reaches the internet and DNS (port 53),
- reaches its declared connections and its own instance ports,
- is refused everything else on the server itself, and every private, link local, shared (100.64.0.0/10) and multicast address;
- and its instance ports accept only the proxy, the Rakitra daemons, root, itself and apps that declared a connection to it.

The last rule goes beyond the egress wording of the plan: without it, a compromised app without strict rules could still attack a strict one.

An app without strict rules behaves as it does today. A container app with connections gets a path to the server's loopback, and on that path only its connections are open, strict or not.

### Enforcement

`rakitrad` sends the helper the complete desired state of a server in one request, `apply_connections`: for each app that is strict or has connections, its name, the flag, its instance ports and its connections. A target app appears as the port of its live instance. The helper renders one table, `inet rakitra_apps`, saves it in `/etc/rakitra/connections.nft` and loads it in one transaction. The helper resolves users to IDs itself. Sending it again is harmless.

It is sent when a connection or the flag changes, before an instance starts, when traffic switches to another instance (before the old one stops), when an app is removed and when `rakitrad` starts.

- **Native and Podman**: `output` rules that match the user ID.
- **Docker**: `input` and `forward` rules on the app's bridge. A connection to an app or to a loopback address listens on the bridge's gateway through a socket and `systemd-socket-proxyd` as `rk-<source>` (`rakitra-connect-<source>-<port>`); only that bridge may use it. A strict Docker app has an empty chain, which its unit checks before it starts.
- **Fail closed**: `rakitra-connections` loads the saved table at boot before any app. The unit of a source or a strict app checks that its chain exists before it starts, so it does not start without its rules.
- A connection port with no live target is refused, so another app cannot listen on it and pose as the target.
- **Workers**: main sends the same request over the worker channel. A target must be on the source's server.

Every change is written to the audit log. Declaring a connection needs write access to the source app and to the target app. A connection to an address also needs sudo mode (a recent re-authentication), because it can open a service of the server to a container, and so does turning strict mode off.

The helper also writes each source's variables to `/etc/rakitra/connect/<app>.env`, which units read (`rakitra-run` on OpenRC). Removing an instance makes `rakitrad` send the state again, because the helper also derives rules from the units it finds. A rules check that fails leaves the instance down until it is started or deployed again; `Restart=on-failure` does not cover a failed dependency. With `systemd` the unit of a source or a strict app gets a drop-in that requires `rakitra-connections.service` and `rakitra-chain@<chain>.service`, a unit of its own that lists the chain. The check is not a command of the app's unit: such a command would get the app's environment, `LD_PRELOAD` included, while running as root. OpenRC scripts check a mark in `/etc/rakitra/connections.d`. A private address is given to the app as it is. A source on a rootless Podman app reaches a loopback connection through `10.0.2.2` (`systemd`) or `127.0.0.1` (OpenRC).

## Options considered

- **A TCP forwarder in `rakitra-proxy`** for the stable address: no `nat` rule, but a new feature in a process with a 15 MiB budget that faces the internet, and the target would see the proxy instead of a path the kernel checks. Rejected.
- **The target's port in the source's environment**: the source would have to restart on every deployment of its target. Rejected.
- **`route_localnet` and DNAT for Docker**: one flushed table would open the server's whole loopback to containers. Rejected.
- **Network namespaces per app**: the strongest, but it changes how every native app and the proxy talk. Kept for a later decision.

## Consequences

- A strict app cannot use other loopback ports between its own processes. Unix sockets work, and so does declaring a connection to the address.
- Unix sockets are outside these rules. File permissions separate them, as today.
- The services of one Compose app share its pod.
- A tool that flushes the whole `nftables` ruleset (`flush ruleset` in `/etc/nftables.conf`) removes the rules until `rakitrad` restarts or a connection changes, and apps that already run are then not restricted. This is stated in [04-security](../04-security.md).
- Docker connections cost one `systemd-socket-proxyd` of about 1 MiB while they are used. Docker apps exist only with systemd.
- Between servers, connections need the mesh of Phase 4.
