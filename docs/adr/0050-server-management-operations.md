# 0050 · Server management: operations, scope and transport

- **Status**: Accepted
- **Date**: 2026-12-27
- **Proposed by**: Claude Code
- **Approved by**: owner, 2026-12-27 (all recommendations of M3 approved in advance)

## Context

[ADR 0048](0048-server-management-security.md) decided the protections of M3: a level per server that only root can raise, typed operations in the helper, and what each level allows. This record decides what those operations act on and how they travel. It also replaces the sentence of [ADR 0047](0047-docker.md) that only the deployment of apps talks to Docker.

## Decision

### Scope

| Resource | Treatment |
|---|---|
| The server's Docker daemon | Listed and managed, including what Rakitra did not create |
| Root's Podman | Listed and managed |
| Rootless Podman of the `rk-<app>` users | Listed, read only. Apps are changed through the app commands |
| Rootless Podman of other users | Not shown |
| Containers, networks and volumes Rakitra made for its apps (label `io.rakitra.app`, names `rakitra-*`) | Read only at every level, also in Docker |

A server without Docker or Podman reports that engine as absent. Rakitra installs neither for management.

### Operations

Each operation is its own helper request with validated types and a fuzz target. There is no request that carries arguments for the engine.

- **Inventory** (`view`): containers, pods, images, volumes, networks, disk use. A list is paged by at most 100 entries and 48 KiB, because a frame of the helper holds 64 KiB. Docker is listed with `--format` templates and Podman as JSON. The containers of one app's rootless Podman are listed on `systemd` servers only.
- **Inspect and stats** (`view`): chosen fields only. Environment values, command lines and labels are never part of the answer.
- **Containers and pods** (`manage`): create from a typed spec, start, stop, restart, remove, logs (the last lines, asked again to follow). Every action inspects first and acts on the ID the engine answers with. Stop is always allowed at `manage`; remove only when stopped, without force, and it keeps volumes. What Rakitra made (its labels or the `rakitra-` name) is refused. Logs keep the newest lines that fit one answer, with stderr and stdout in the order written. A new container is inspected before it starts, with the same rules, and removed again when it reaches the host below `full`. A missing image is pulled on its own first, so no variable of the container reaches the pull. On OpenRC the engine keeps its default log driver. Root's Podman starts and stops containers in its own process, which would inherit the sandbox of the helper's unit and fail or hang there, so on `systemd` `start`, `stop`, `restart` and `remove` run in a transient unit (`systemd-run`). `create`, which carries the variables of the container, stays inside the sandbox. Podman's `restart` is run as `stop` then `start`, because Podman 3.4 (Ubuntu 22.04) can fail to bind a published port again and leave the container stopped.
- **Images** (`manage`): pull, build, tag, push, remove, prune. A build takes an uploaded archive or a Git source, as app builds do. The first version takes only an `https` URL of a Git repository or an archive, which the engine fetches itself; it has the build time limit but not the memory and storage limits of app builds, and building from an upload is still open.
- **Registry login** (`manage`): the password is written once into a directory of root (`0700`) that the helper passes to the engine as its configuration, and is never read back.
- **Volumes and networks** (`manage`): create, remove, prune.
- **Secrets, configs and stacks** (`manage`): Podman secrets; Compose stacks checked with the subset parser and the refusals of ADR 0048. Docker secrets and configs exist only in Swarm and need `full`.
- **Stack design** (proposed in 3.7, not yet reviewed): since [ADR 0051](0051-server-management-owner-changes.md) a stack reads Rakitra's secrets and configs, not those of the engine. It is one network and one container per service, named `<stack>-<service>` with the service's name as network alias, not a pod and not `compose` of the engine. `rakitrad` parses the file and sends the typed requests of containers, so no new request and no second set of checks is needed. A stack is not stored. Podman resolves the aliases only with its DNS plugin; 3.10 checks this.
- **Swarm** and **native services** (`full`): decided in their own records, in 3.8 and 3.9.

The level is stored in `/etc/rakitra/server-management` (root, `0644`), with the time `full` ends. `rakitra server-management <level>` writes it directly and works only as root, on the main server and on a worker. `sudo` records the command in the server's authentication log; a change through the API, refused ones included, is in Rakitra's audit log. Workers receive the same requests over the worker channel and apply their own level.

### Terminal

The helper runs `docker exec -it` or `podman exec -it` with a pseudo terminal as its standard streams and passes bytes both ways. It does not give the engine client a controlling terminal, which would need `unsafe`; a change of the window size is sent as `SIGWINCH`. Ending the engine client leaves the process running in the container, so the helper starts each terminal with the variable `RAKITRA_TERMINAL=<random>` and, when the session ends, kills the processes of the server that carry it. Between the browser or the CLI and `rakitrad` the terminal is a WebSocket, checked for the owner role, TOTP, sudo mode and the `Origin` header before it is accepted. It ends after 10 minutes without input. At most 4 run at once on a server.

The WebSocket ends at `rakitrad` of the main server. Behind it the helper keeps the session, and `rakitrad` opens, reads, writes and closes it with one request and one answer each, so the worker link carries a terminal as it carries any other call. A browser cannot set `Origin` to another site's, so the check is: an `Origin` must be `https://` with the request's own `Host`; a request without one is taken only when it carries no cookie and, on the panel, has an `Authorization` header.

This needs:

- the `ws` feature of `axum`, which adds `tokio-tungstenite`, `tungstenite` and their hashing crates to `rakitrad`;
- `tokio-tungstenite` in the command line client;
- the `pty` feature of `rustix` in the helper.

### Budgets

The helper keeps no inventory: it parses one answer of the engine, sends a page and drops it. Its 3 MB budget and the 30 MB of `rakitrad` stay. Both are measured in the system test of 3.10.

## Spike

Measured on 2026-12-27 in throwaway virtual machines: Debian 12 (Docker 20.10.24, Podman 4.3.1), Ubuntu 22.04 (Podman 3.4.4) and Alpine 3.25 (Podman 6.2.1). Debian 13 and Ubuntu 24.04 were not tried.

- `exec -it` without a controlling terminal works on the Docker and Podman versions above: the shell gets its own terminal, `SIGWINCH` to the client resizes it, `Ctrl-C` reaches the foreground process and the exit code is passed on.
- Killing the client leaves the command running in the container. Killing the processes that carry the marker variable ends the shell and its children.
- Docker prints one JSON object per line with every value as a string. Labels are joined with commas, so a label with a comma cannot be told apart; labels are read with `.Label` or `inspect`.
- Podman is read with `--format json`, one array per list. Port fields are named `hostPort` in 3.4 and `host_port` in 4 and later, and `network ls` in 3.4 has no `--no-trunc`.
- Podman 3.4 of Ubuntu 22.04 cannot start a container on a network it created itself, because its CNI plugins are older than the configuration it writes. 3.6 has to report this.
- Podman pods need `catatonit`, and its networks need `nft`.

## Options considered

- **Reading the Docker API over its socket** instead of the command: typed answers without formatting flags, but an HTTP client in the helper and a second way to talk to Docker beside ADR 0047. Rejected.
- **Managing the rootless Podman of every user**: the helper would have to enter any account of the server. Rejected.
- **A terminal over repeated HTTP requests** to avoid the dependency: slow to type in, and more code of our own to get wrong. Rejected.

## Consequences

- What another user runs in rootless Podman is not visible in Rakitra.
- The JSON output of the engines differs between versions (Docker 20.10 to 29, Podman 3.4 to 6). The parsers ignore unknown fields of the engines' output, and are checked against recorded output of each tier 1 distribution.
