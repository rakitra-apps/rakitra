# 0048 · Security of Docker, Podman and server management

- **Status**: Accepted
- **Date**: 2026-12-27
- **Proposed by**: Claude Code
- **Approved by**: owner, 2026-12-27

## Context

Phase 2 M3 lets an owner manage everything in Docker and Podman, and the native services of a server ([work plan](../roadmap/fase-2.md#m3--docker-podman-and-server-management)). Some of these operations give root: a privileged container, a host path mounted into a container, or a Swarm service that does either.

Two attackers matter:

1. **A stolen panel session or password.** Checks in `rakitrad` can stop this.
2. **Code execution in `rakitrad`.** Checks in `rakitrad` are worthless here. Today the helper's allowlist keeps such an attacker from becoming root ([04-security](../04-security.md)), and M3 must not give that up silently.

The owner asked on 2026-12-27 for the risk to be made as small as possible.

## Options considered

1. **All operations for any logged in owner, with re-authentication.** Easy to use. A compromised `rakitrad` is root on every server. Rejected.
2. **The helper passes requests to the Docker socket.** Covers every feature at once, and the helper cannot judge what it forwards. Rejected.
3. **Typed operations, and a level per server that only root can raise, enforced by the helper.** Chosen.
4. **No dangerous operations at all.** Safest, but does not meet the owner's goal.

## Decision

### Levels

Each server, main or worker, has one level. The helper reads it from a file that root owns and `rakitrad` cannot write, and checks it on every request.

| Level | Allows |
|---|---|
| `off` (default) | Nothing new. Rakitra manages only its own apps |
| `view` | Inventory, inspect, stats. No environment values and no secret values |
| `manage` | Create, start, stop and remove resources, logs, images, volumes, networks, secrets and configs, **without anything that reaches the host** |
| `full` | Everything, including privileged containers, host mounts and host network, Swarm, and native services |

The level is raised only with `sudo rakitra server-management <level>` in a shell on the server. The panel and the API can lower it, never raise it. `full` always ends by itself, after 1 hour by default and 24 hours at most.

### What `manage` refuses

The helper reads the request and the resource it acts on, and refuses:

- privileged mode, added capabilities, host devices, and the host's network, PID, IPC or user namespace;
- turning off seccomp or AppArmor;
- host paths, the engine's socket, and volume driver options that bind a host path;
- published ports on other addresses than `127.0.0.1`;
- starting, restarting or entering an existing container that already has any of these.

A Compose stack is checked in the same way. A Swarm operation needs `full`.

### Always, at every level

- No raw access to an engine socket and no free form command: each operation is a typed helper request, with a fuzz target.
- The panel needs the `owner` role and an enrolled TOTP. Removing, creating and opening a terminal need re-authentication.
- `full` is refused while the panel is public. Use private mode, or the CLI on the server.
- There is no shell on the host. The terminal is only inside a container, ends when idle, and its start and end are audited.
- Every change is audited, and so is a refused one.
- The units of Rakitra, SSH and the firewall cannot be stopped or disabled through native services.
- Secret values can be written and never read back.

## Consequences

- With `off`, `view` or `manage`, code execution in `rakitrad` still does not become root through M3. This depends on the refusal list being complete, so it needs tests for each entry and an independent review.
- **With `full`, code execution in `rakitrad` or a stolen owner session is root on that server.** The time limit and the private panel shrink the window and do not remove the risk.
- A container run by `manage` can still read and destroy the data of volumes it is given.
- The owner needs a shell on the server once to turn management on.
- With Docker older than 28.0, a port published on `127.0.0.1` is reachable from the same network segment ([ADR 0047](0047-docker.md)).
- Memory: the checks live in the helper, which must stay within 3 MB. Measured in step 3.1.
