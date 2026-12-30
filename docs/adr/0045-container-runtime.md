# 0045 · Container runtime: rootless Podman, Dockerfile, Compose and Docker

- **Status**: Accepted
- **Date**: 2026-12-27
- **Proposed by**: Claude Code
- **Approved by**: owner, 2026-12-27

## Context

Phase 2 adds containers next to the native runtime ([02-runtime](../02-runtime.md#containers-optional)): images from a registry, Dockerfile builds, Compose and Docker. The constraints are unchanged: a 1 vCPU / 512 MB server, an unprivileged control plane, a small root helper, one Linux user per app, and every tier 1 distribution.

The owner approved four directions on 2026-12-27:

1. Docker is driven by the helper running the `docker` command with fixed arguments from a typed spec, not through the Engine API with `bollard`.
2. Compose files are read by Rakitra itself. Only a safe subset is accepted (`image`, `build`, `environment`, named volumes, `depends_on`, one public service) and every other key is refused.
3. Images are always built with rootless Podman or Buildah, also on a server that runs apps with Docker.
4. Order of work: Podman first, then Dockerfile builds, then Compose, then Docker.

This ADR records what the approved directions leave open, based on measurements.

## Measurements (2026-12-27)

One run per distribution in a 1 vCPU / 512 MB KVM VM from the pinned images, with a `busybox httpd` container run as a system user without a login session. Each hardening directive was tried alone, then the passing ones together.

| Distribution | Podman | `pasta` | `slirp4netns` |
|---|---|---|---|
| Ubuntu 22.04 | 3.4.4 | not packaged | works |
| Debian 12 | 4.3.1 | not supported by this Podman | works |
| Ubuntu 24.04 | 4.9.3 | works | works |
| Debian 13 | 5.4.2 | works (default) | works |
| Alpine 3.25 | 6.2.1 | works (default) | removed from Podman |

Memory charged to the unit's cgroup, without the application's own working set:

| Mode | Debian 12 | Ubuntu 22.04 | Ubuntu 24.04 | Debian 13 |
|---|---|---|---|---|
| `podman run` stays in the foreground, `slirp4netns` | 25 MiB | 37 MiB | 22 MiB | 23 MiB |
| detached, `conmon` is the main process, `slirp4netns` | 8 MiB | 24 MiB | 4 MiB | 3 MiB |
| detached, `pasta` | n/a | n/a | 30 MiB | 17 MiB |

These are single samples. Shared pages may be charged elsewhere, so step 1.3 measures again with several containers. Memory was not measured on Alpine.

Unit directives that stop rootless Podman on every distribution:

- `NoNewPrivileges=yes`, `CapabilityBoundingSet=` (empty), `CapabilityBoundingSet=CAP_SETUID CAP_SETGID`: `newuidmap` cannot write the user namespace map.
- `ProtectHome=yes` (hides `/run/user`), `PrivateDevices=yes` (hides `/dev/net/tun`), `ProtectKernelTunables=yes`, `ProtectKernelLogs=yes`, `ProtectHostname=yes`, `ProtectControlGroups=yes` with `--cgroups=split`, `RestrictNamespaces=yes`, `SystemCallFilter=@system-service`.

Directives that work:

| Directive | Debian 12 | Ubuntu 22.04 | Ubuntu 24.04 | Debian 13 |
|---|---|---|---|---|
| `PrivateTmp=yes` | yes | yes | yes | yes |
| `RestrictNamespaces=user mnt pid net ipc uts cgroup` | yes | yes | yes | yes |
| `ProtectSystem=strict` | no | no | yes | yes |
| `ProtectKernelModules`, `ProtectClock`, `RestrictRealtime`, `LockPersonality`, `SystemCallArchitectures=native` | no | no | yes | yes |
| `RestrictSUIDSGID=yes` | no | no | yes | no |
| `SystemCallFilter=~@obsolete @raw-io @reboot @swap @clock @module @cpu-emulation @debug` | no | no | yes | yes |

The likely reason for the split is that older systemd turns on `NoNewPrivileges` implicitly for several of these when `User=` is set. This was not verified.

Also tested on Ubuntu 24.04 and Debian 13: `CapabilityBoundingSet=CAP_SETUID CAP_SETGID CAP_SYS_ADMIN CAP_DAC_OVERRIDE` and `DevicePolicy=closed` with `DeviceAllow=/dev/net/tun rw` work (the latter also with `slirp4netns` on Debian 12 and Ubuntu 22.04), and `ProtectControlGroups=yes` works with `--cgroups=disabled`.

Other findings:

- The container flags `--cap-drop=all --security-opt=no-new-privileges --read-only --tmpfs=/tmp --pids-limit=128 --init` worked in every successful run.
- Without a stop timeout `systemctl stop` hangs, because the container's first process ignores SIGTERM.
- With `--log-driver=journald`, the container's output is in the journal under the unit and its `RAKITRA_APP` field.
- Debian 12 chose the `vfs` storage driver, which copies every layer in full.
- `podman build` worked on all five distributions when run outside a unit. Builds inside the sandbox were not tested.
- Alpine was not tested under a service manager. `rakitra-run` sets `no_new_privs`, so it cannot start a rootless container as it is today.

## Options considered

### A. Sandbox of a container unit

1. **The strongest set each distribution accepts** (two profiles, chosen by systemd version). Pros: the secure default. Cons: two profiles to test.
2. **One set that works everywhere** (`PrivateTmp`, the namespace list, the device list). Pros: simple. Cons: newer distributions get less than they could.

### B. Network

1. **`slirp4netns` where it exists, `pasta` otherwise.** Pros: the lowest memory. Cons: upstream is moving away from it, so this choice will be revisited.
2. **`pasta` where it exists.** Pros: upstream default. Cons: 13 to 26 MiB more per instance in the measurements.
3. **Host network.** Pros: no helper process. Cons: images that listen on port 80 cannot be remapped, and the container shares the host's loopback. Rejected.

### C. Who composes the command

The helper composes the unit and the whole `podman` command from a typed spec, as for native apps ([ADR 0010](0010-native-runtime-systemd.md)). Letting `rakitrad` pass arguments would let a compromised control plane run any container, so no other option is considered.

## Decision

**A1, B1, C**.

- **One unit per instance**, `rakitra-<app>--<port>.service`, as for native apps. `User=rk-<app>`, `Delegate=yes`, `Type=forking` with `conmon`'s PID file, `TimeoutStopSec`, `podman run -d --rm --init --cgroup-manager=cgroupfs --cgroups=split --log-driver=journald`.
- **Unit sandbox**: every directive of the table above that the server's systemd accepts, plus the device list and `CapabilityBoundingSet=CAP_SETUID CAP_SETGID CAP_SYS_ADMIN CAP_DAC_OVERRIDE`. That capability set worked on Debian 12, Ubuntu 24.04 and Debian 13 (Ubuntu 22.04 is checked in step 1.3). `CAP_SYS_ADMIN` is broad, so it limits less than it appears to. `ProtectControlGroups` stays off because `--cgroups=split` needs a writable cgroup tree.
- **Ports**: published on `127.0.0.1` only, from the same 20000 to 29999 range. The container must not reach the host's loopback services. This is a test requirement of step 1.3, not yet verified.
- **Container defaults** (only tried with `busybox`; many official images need the opt-outs): `--cap-drop=all`, `no-new-privileges`, a read only root with a `/tmp` tmpfs, a PID limit, and the app's memory and CPU limits on the unit. An app may turn off the read only root or ask for a capability from a fixed list (`CHOWN`, `SETGID`, `SETUID`, `NET_BIND_SERVICE`) in `rakitra.toml`. Both are shown in the panel and recorded in the audit log.
- **User IDs**: the helper gives each `rk-<app>` its own range of 65,536 IDs in `/etc/subuid` and `/etc/subgid`. Ranges never overlap.
- **Storage**: per app, under the app's data directory, with the `overlay` driver forced where the kernel allows it. Images are not shared between apps.
- **Supported versions**: every tier 1 distribution, so Podman 3.4 is the oldest. Podman is installed only when the first container app needs it or when the admin asks for it at setup.

## Consequences

- **A container app has a weaker host sandbox than a native app.** Its unit cannot set `NoNewPrivileges`, so a process that escapes the container is `rk-<app>` and can still run set-user-ID programs on the host. What protects the host is the user namespace, the dropped capabilities and seccomp filter inside the container, and the unprivileged user. This is stated in [04-security](../04-security.md) and in the user documentation.
- Each container instance costs memory on top of the app: roughly 3 to 30 MiB depending on distribution and network.
- Removing an app must delete files owned by its sub user IDs, which needs a helper request of its own.
- Alpine needs a container mode in `rakitra-run` or an OpenRC script of its own. It is designed in step 1.7 as an amendment to this ADR.
- Compose and Docker get their own ADRs before their steps.
- New IPC requests and unit rendering get fuzz targets, and the system tests gain a container scenario on every image.
- Updated on acceptance: [02-runtime](../02-runtime.md), [04-security](../04-security.md), [09-platform-support](../09-platform-support.md), [01-architecture](../01-architecture.md).

## Amendment 1.2

Approved by the owner on 2026-12-27. It replaces two points of the decision and records what step 1.2 stores and sends.

Changes to the decision:

- **Relaxing the container defaults** is stored on the app and set through the API and the CLI, not in `rakitra.toml`. An app that runs an image from a registry has no source, so it has no file to read. The options arrive with the driver in step 1.3. `rakitra.toml` gets its container keys with Dockerfile builds in step 1.4.
- **Subordinate IDs** are given only to the `rk-<app>` of a container app. A native app needs no user namespace, and a range it does not use is one more thing its user could abuse.

What step 1.2 adds:

- **The runtime of an app** is chosen when it is created and never changes. It is `native` (the default), `podman` or `docker`. The database already accepts `docker`, so step 1.6 does not rebuild the table; the API refuses it until then.
- **A container app** has an image and the port the process listens on inside the container. The image names its registry host (`docker.io/library/nginx:1.27`): a bare name such as `nginx` is refused, because which registry it means would depend on the server's configuration.
- **Database**: migration 0025 adds `runtime`, `image` and `container_port` to `apps`. A native app has neither of the last two, a container app has both.
- **API and CLI**: creating an app takes an optional `container` object (`image`, `port`), and `rakitra app create` takes `--image` and `--port`. Until step 1.3 a container app cannot be deployed, and until step 1.7 it cannot be created on a worker.
- **IPC**: a new request, `allocate_sub_ids { app }`, gives `rk-<app>` 65,536 IDs in `/etc/subuid` and `/etc/subgid`. It is a request of its own, not a field of `create_app_user`, so an older helper refuses what it does not know.
- **How the helper allocates**: it takes the lowest 65,536 IDs from 100000 up that no other line of `/etc/subuid` or `/etc/subgid` touches, and writes them with `usermod --add-subuids` and `--add-subgids`. One allocation runs at a time, and both files are read again afterwards: a range that someone else took meanwhile is removed. A line that cannot be parsed, or a range of the app's user that is too small or shared, stops the request without changing anything. Alpine ships without the two files, so the helper creates them empty. `userdel` removes the ranges with the user.
- **Who sends it**: nothing until step 1.3, where the Podman driver sends it when it prepares a container app.

## Amendment 1.3

Approved by the owner on 2026-12-27. It settles how the Podman driver of step 1.3 runs an app from a registry image.

### What the spike found

Rootless Podman keeps a small pause process that holds the user and mount namespaces of the `rk-<app>` user. Every later command of that user joins them. When the pause process belongs to the unit that happened to run first, it also holds that unit's private `/tmp`, and once the unit stops, other instances of the app can no longer start. On Ubuntu 22.04, Debian 12, Ubuntu 24.04 and Debian 13 a restarted instance failed this way.

The fix is a unit per container app, `rakitra-ctr-<app>.service`, that creates the namespaces before anything else runs (`Type=oneshot`, `RemainAfterExit=yes`, `ExecStart=podman unshare /bin/true`). Every instance unit of the app has `Requires=` and `After=` on it. With it, on all four distributions:

- three instances of an app start, stop and restart independently, also after all of them were stopped;
- instances come back after a reboot, and keep working when the pause process is killed;
- native overlay storage works, forced with `--storage-driver=overlay`;
- instances listen on `127.0.0.1` only;
- a container cannot reach a server that listens on the host's `127.0.0.1`, with `--network=slirp4netns:allow_host_loopback=false`;
- an idle BusyBox web server costs 4 MiB per instance (18 MiB on Ubuntu 22.04), the whole cgroup counted;
- a port below 1024 inside the container needs the `NET_BIND_SERVICE` capability.

The unit name cannot collide with an instance unit: instance units always contain `--<port>`, and an app name cannot contain two hyphens in a row.

### How the app runs

- **Storage** is in `containers/` under the app's data directory, the runtime state in `/run/rakitra-containers/<app>`. Both belong to `rk-<app>` and are closed to others. Podman refuses a `runroot` longer than 50 characters, so an app whose name is longer than 18 characters has its runtime state in `/run/rkc/<app>`.
- **The helper composes the whole unit** and the `podman run` command from a typed spec. An instance unit uses `--detach`, the conmon PID file, `--cgroups=split`, `--log-driver=journald`, `--events-backend=none` (otherwise Podman's own events appear in the app's logs) and `SuccessExitStatus=143`.
- **The image of a release** is `repository@digest`, and it runs with `--pull=never`. A rollback runs exactly the same image, also after the tag moved.
- **Environment variables** stay in the root-owned environment file. Podman gets `--env=NAME` for each, so values never appear on a command line. `PORT` is set to the container port. A container app may not use names that steer Podman or the loader: `PATH`, `HOME`, `TMPDIR`, `NOTIFY_SOCKET`, `REGISTRY_AUTH_FILE`, and names that begin with `LD_`, `XDG_`, `CONTAINER_`, `CONTAINERS_`, `PODMAN_`, `STORAGE_`, `DOCKER_`, `BUILDAH_`, `NETAVARK_`, `DBUS_`, `LISTEN_` or `SYSTEMD_`.
- **Defaults and what relaxes them** stay as decided. The options are stored on the app and each change is written to the audit log.

### Formats

- **IPC**, all new requests, so that an older helper refuses them: `pull_image` (app, image, memory limit; answers with the digest), `write_container_unit` (app, port, release, pinned image, container port, limits, names of the environment variables, writable root, capabilities) and `remove_images` (app, digests to keep). Starting, stopping and removing an instance use the existing `service` and `remove_unit`. `remove_app_data` also removes the app's keeper unit, images and container storage.
- **Database**, migration 0026: a release holds either a program or a pinned image, a deployment can have the kind `image`, and an app stores the writable root option and the added capabilities.
- **API and CLI**: a deployment of a container app has the kind `image` with an optional `image`, which is also saved to the app (`rakitra deploy --image`).

### Measured with the implementation

The `containers` system test on Debian 13 (Podman 5.4.2, 1 vCPU, 512 MiB) with three idle container apps, `MemoryCurrent` of each unit, 2026-12-27:

| Unit | Memory |
|---|---|
| Instance of an app (three of them) | 3.7 to 4.0 MiB |
| Keeper of the first app | 1.7 MiB |
| Keeper of each further app | 0.6 MiB |
| `rakitrad` | 4.2 MiB |
| `rakitra-helper` | 0.9 MiB |
| `rakitra-proxy` | 0.9 MiB |

The whole server used 133 MiB of 464 MiB. The app in the test is a small static web server, so these numbers are the cost of the container around it, not of a real app. The same run covered the sandbox of the pull unit, reading the journal of a container, and the health check through Podman's port forwarder.

### Not in step 1.3

Private registries, containers on workers and on Alpine, Dockerfile builds, Compose, and persistent volumes (step 1.5): whatever a container writes is gone after a redeployment. Step 1.3 fails with a clear message when Podman is not installed; the installer adds it in step 1.7.

## Amendment 1.4

**Images built from a Dockerfile.** Accepted 2026-12-27.

A container app created without an image is built from its source, an upload or a Git branch, like a native app. The choice is made at creation: an app with an image takes no source, and an app without one takes no image (`409 built_from_source`).

### How the image is built

- **The command** is `podman build`, run as `rk-<app>` in a transient unit with `MemoryMax=1G` and no swap, one core's quota per server core, 1024 tasks and 30 minutes. The unit has the sandbox of the app's other `podman` runs. It holds the one build slot of the server.
- **The network** of a `RUN` step reaches the internet and never the server's loopback. Podman 5 does this with `--network=slirp4netns:allow_host_loopback=false`. Older versions cannot take that option for a build, so the helper starts the build inside the rootless network namespace (`podman unshare --rootless-netns`, `--rootless-cni` before 4.0) with `--network=host`.
- **Disk** is not bounded by the unit, so the helper looks every ten seconds and stops the build when the app's container storage uses more than 5 GiB or less than 1 GiB of the disk is free. A build does not start past either limit.
- **Left behind containers** of a build that was stopped or failed are removed: every container of the app's storage whose name does not start with `rakitra-`.
- **Nothing is cached** between builds (`--layers=false`).
- **No environment variable** of the app reaches the build, so a secret never ends up in an image layer.
- **The image** is tagged `localhost/rakitra/<app>:<deployment>` and the release records its digest. Deployment, rollback and pruning then work as for a pulled image.
- **`FROM` names its registry.** No list of registries for short names is configured.

`rakitra.toml` gets one table, `[container]`, with the key `dockerfile`: a path inside the source, `Dockerfile` by default. Its other tables are refused for a container app, and `[container]` is refused for a native app.

Build units are now named `rakitra--build-<app>`, so that the pattern that stops them cannot match the unit of an app whose name starts with `build-`.

### Measured before the formats were fixed

On Ubuntu 22.04, Debian 12, Ubuntu 24.04 and Debian 13, building a small image as `rk-<app>` in a transient unit: a `RUN` step reached the internet and not a server on the host's loopback. Podman 4.3.1 and 5.4 each failed with the other's way of setting up the network, which is why the helper picks by version. A `RUN` step that asked for more memory than the unit allows was killed by the unit's limit.

### Not in step 1.4

A build cache, build arguments, private registries, and builds on workers or Alpine (step 1.7). The helper's own build command has not run in a VM yet: the system test covers it before the release.

## Amendment 1.7b

**Container apps on workers.** Accepted 2026-12-27.

A worker runs a container app with the same helper requests as main: `pull_image`, `build_image`, `write_container_unit` and `remove_images` are relayed over the agent channel ([ADR 0027](0027-agent-channel.md)). Main never reads a worker's source, so two disk requests are new: `plan_image` answers with the Dockerfile's path and `plan_compose` with the services of the Compose file. Services larger than one frame of 64 KiB are refused; their unit would not fit in one request to the helper either. The health check request says whether the port is one a container publishes, so a container without a health path is checked as on main.

The channel's protocol version is 10. A worker of another version is refused, so main and its workers are upgraded together. A worker needs Podman: install it with `--role worker --containers`. The `container_on_worker` error code is gone.

No system test runs a container app on a worker yet; one is needed before the release.


## Amendment 1.7c

**Container apps on Alpine (OpenRC).** Accepted 2026-12-27.

### What the spike found

Alpine 3.25.0 with Podman 6.2.1, by hand:

- Rootless Podman needs `podman`, `shadow-subids`, `shadow-uidmap`, `passt` and `catatonit`, cgroup v2 from the `cgroups` service and the `tun` module. There is no `slirp4netns`.
- `podman run` in the foreground under `supervise-daemon` costs about 13.5 MB of anonymous memory per instance for the waiting client. Detached, with Podman restarting the container, it costs none.
- A log driver that passes the output through to a file breaks images that open their output again, such as nginx. `k8s-file` writing into a FIFO works, with one `cat` of about 56 kB per instance that appends to the app's log.
- A Compose pod, its restarts and `podman build` work with `--network=pasta:--no-map-gw`; the host's loopback stays unreachable from the container.

### Decision

`rakitra-run --podman <spec>` takes the place of the systemd unit. It reads a spec that only root can write, makes the instance's cgroup with its memory, CPU and process limits, hands that cgroup to the app's user, becomes that user and runs `podman`. It does **not** set `no_new_privs`, because `newuidmap` needs its set-user-ID bit. Its bounding set keeps `SETUID`, `SETGID`, `SYS_ADMIN` and `DAC_OVERRIDE`, which `newuidmap` and `newgidmap` need.

The helper writes an OpenRC script per instance and one keeper script per app, which holds the user namespace of the app's containers. Containers run detached with `--restart=on-failure`. Pulls and builds run through the same launcher in the app's build cgroup, which the helper kills afterwards.

### Consequences

- **The host sandbox is weaker than on systemd.** There is no unit sandbox, no Landlock or seccomp rule of Rakitra and no `no_new_privs`. A process that escapes the container runs as `rk-<app>` on an otherwise ordinary system. The user namespace, the container's dropped capabilities and seccomp filter, and the cgroup limits remain.
- Without `--rm`, a stopped container stays until the instance is stopped or started again.
- The service status says that the instance was started, not that the container runs. The HTTP health check is what shows a container that keeps failing.
- Lines in the app's log start with the time and stream that `k8s-file` writes. The output of a build is not kept, as for a native build on OpenRC.
- Docker is not supported on OpenRC.

The launcher and helper code of this amendment has not run on an Alpine server yet; the spike ran the `podman` commands by hand. A system test is needed before the release.
