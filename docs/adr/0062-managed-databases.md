# 0062 · Managed databases

- **Status**: Accepted
- **Date**: 2026-12-29
- **Proposed by**: Claude Code
- **Approved by**: the owner approved the recommended options of M2 in advance (2026-12-29); this record was not reviewed on its own
- **Updates**: [08-data](../08-data.md), [04-security](../04-security.md)

## Context

The [roadmap](../roadmap/fase-3.md#m2--managed-databases-and-backups) asks for PostgreSQL (native and in a container), MariaDB, Valkey and MongoDB that an app can be attached to, on a server with 1 vCPU and 512 MB.

## Options considered

1. **One shared server per engine, many logical databases.** Saves RAM, but one version and one failure domain for every app, and four engines to administer by hand.
2. **One container per database.** The same code for all engines, pinned versions, a memory limit and a Linux user per database. Costs RAM per database.
3. **Native packages for all engines.** Package names, cluster layout and authentication differ per distribution and engine.

## Decision

Option 2, plus native PostgreSQL through the distribution's package for servers where a container is too much.

### Model

- A database belongs to an environment and follows its [roles](0058-rbac.md). It has a name, an engine (`postgres`, `mariadb`, `valkey`, `mongodb`), a runtime (`container` or `native`, the latter for `postgres` only) and a memory limit.
- Its identity on the server is `db-<name>`: the Linux user `rk-db-<name>`, the unit `rakitra-db-<name>.service`. An app and a database therefore cannot take the same identity; the database refuses it in both directions.
- A container database listens on `127.0.0.1` on its own port from 31000 to 31999. A native one uses the cluster on `127.0.0.1:5432`.
- Rakitra makes the password (256 bits, hex), stores it sealed (`rakitra database v1`) and never accepts one from the caller.

### The helper fixes everything

The helper takes a typed request with the name, engine, port, image digest and memory. The image repository, the data directory, the environment variable names, the capabilities and the command of each engine are constants in the helper. Containers are rootless Podman with `--cap-drop=all`, `no-new-privileges` and only the capabilities the image's entry point needs to hand its data to its own user, plus `KILL` so that the init process can pass a stop on to the server running as that user. The container has no cgroup of its own (`--cgroups=disabled`): its processes stay in the database's unit, whose `MemoryMax=` and `TasksMax=` limit them. With a cgroup of its own, the `podman exec` of a backup or restore, which runs from another unit, may not move into it. The password reaches the container through the unit's environment file, never through an argument.

### Attaching an app

Attaching writes an encrypted env var (`DATABASE_URL` by default) and adds a [connection](0049-app-connections.md) to `127.0.0.1:<port>`, so container apps and strict apps can reach it. The app sees the change at its next deployment. A database with attached apps cannot be deleted.

### Native PostgreSQL

The administrator installs the `postgresql` package. The helper answers "not installed" otherwise and never installs packages. It creates and drops one role and one database, both named `rakitra_<name>`, by running `psql` as the `postgres` user with the SQL in a private file.

## Consequences

- Each container database costs tens to hundreds of MB. MongoDB does not fit a 512 MB server with anything else, and the CLI says so.
- Phase 3 covers the main server with systemd only. Workers and OpenRC answer "not supported"; both are follow-ups.
- The image tag per engine is a constant, so a new major version arrives with a Rakitra release. A database keeps its digest until it is deleted.
