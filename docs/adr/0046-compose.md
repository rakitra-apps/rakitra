# 0046 · Compose apps: one pod per instance

- **Status**: Accepted
- **Date**: 2026-12-27
- **Proposed by**: Claude Code
- **Approved by**: owner, 2026-12-27

## Context

[ADR 0045](0045-container-runtime.md) decided that Rakitra reads Compose files itself and accepts only a safe subset. Step 1.5 has to fix the YAML parser, how the services of an app reach each other, what happens to their data, and how systemd runs several containers as one instance.

## Decision

- **Parser**: `saphyr-parser`. Its events are read into a small tree, and anchors, aliases, tags, unknown keys and more than one document are refused with the line number. No file can expand into more than it shows.
- **One Podman pod per instance.** Services share the pod's loopback, and each service name resolves to `127.0.0.1` inside it. Only the app's port is published, on the host's `127.0.0.1`. Whatever listens on that port inside the pod is the public service.
- **Named volumes per app**, kept across deployments and removed with the app, after a confirmation that says so. An app with a volume deploys by stopping the live instance before starting the next one, so two instances never write the same data. If the new instance fails, the old one is started again. An app without a volume keeps zero downtime deployment.

### What a file may say

The file is `compose.yaml`, `compose.yml`, `docker-compose.yaml` or `docker-compose.yml` at the top of the source, exactly one of them, at most 64 KiB.

| Place | Accepted |
|---|---|
| Top level | `services`, `volumes` (names only, no driver or options); `version` and `name` are ignored |
| Service | `image` or `build` (a folder, or `context` and `dockerfile`), `command` as a list, `environment`, `volumes` as `name:/path` or `name:/path:ro`, `depends_on` as a list; `expose` and `restart` are ignored |
| Limits | 1 to 8 services, 8 mounts per service, 64 command words, 128 environment variables |

`ports` is refused with a message that says why, and so is every other key. Rakitra substitutes no `${...}`: a `$` is written `$$`. `depends_on` sets the order services start in; it does not wait for one to be ready.

An `environment` entry with a value is taken as written. **It ends up in the unit file, which local users can read**, so secrets belong in the app's env vars. An entry with a name alone takes the value of the app's env var of that name, which stays in the root-owned environment file. A service sees only the variables its entry names. `PORT` alone is the app's container port.

### How it runs

- **One unit per instance**, as for other containers. `Type=forking`, and the PID file is that of the pod's infra container. The unit creates the pod and a container per service, starts the pod, and removes it when it stops. `OOMPolicy=continue`, `TimeoutStartSec=120`.
- **Containers stay in the unit's cgroup** (`--cgroups=disabled`), so the app's memory and CPU limits cover the whole instance. There is no PID limit per service; the unit's applies.
- **Podman restarts a service that fails** (`--restart=on-failure`). If the infra container stops, the unit fails and systemd restarts the instance.
- **The defaults of ADR 0045** apply to every service: no capabilities, `no-new-privileges`, a read-only root and a `/tmp` tmpfs. The app's relaxing options apply to all of its services, not to one.
- **A volume the image declares** and the file does not name is a tmpfs (`--image-volume=tmpfs`).
- **The infra container is named `<pod>_infra`.** A service name cannot make this name, and the cleanup after a build, which removes containers not named `rakitra-`, leaves it alone. The pause image is kept when old images are pruned.
- **Images** of services with `build` are tagged `localhost/rakitra/<app>/<service>:<deployment>`. A release records the digest of every service, so a rollback runs exactly the same images.

## Measurements (2026-12-27)

A spike on Ubuntu 22.04, Ubuntu 24.04, Debian 12 and Debian 13 with two BusyBox services:

- A killed service was restarted by Podman, a killed infra `conmon` made systemd restart the unit, a volume kept its data, and the containers' output was in the journal under the unit.
- With `--cgroups=split`, restarts failed on Debian 12; hence `--cgroups=disabled`.
- The instance used about 13 to 30 MiB.
- What happens when a service passes the memory limit was not verified.

The unit that the helper itself composes has not run in a VM yet: the system test covers it before the release. `--infra-name` and `--image-volume=tmpfs` were only checked in the help of Podman 3.4.

## Consequences

- A volume has no disk quota.
- Updating an app with a volume, and its rollback, has a short downtime.
- Services are not isolated from each other on the network: they share the loopback.
- A new dependency, `saphyr-parser`.
- Database migration 0028 stores whether an app is a Compose app and the services of a release.
- A Compose app is created with `rakitra app create <name> --container --compose --port <port>`. It runs on Podman only.
