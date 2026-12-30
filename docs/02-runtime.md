# 02 · Runtime: native, containers or both

This page explains how Rakitra runs applications: the native runtime, the builder, zero-downtime deployment and the memory budget of each component.

Every runtime implements one `RuntimeDriver` trait in the `rakitra-runtime` crate, so the UI and the API do not need to know where an app runs. Since step 3.2 the trait covers preparing an app (user), installing its env file, writing instances, start, stop and restart, removing instances and apps, and reading status. `build`, `health`, `logs` and `stats` are added by the steps that need them. The native implementation (`NativeDriver`) asks `rakitra-helper` for root operations and reads status through `systemctl show`, which needs no root ([ADR 0010](adr/0010-native-runtime-systemd.md)).

## Native (systemd or OpenRC)

This is the default on small servers. Native processes are managed through the `ServiceManager` trait, which has two implementations:

| Init system | Distributions | Supervision | Sandbox |
|---|---|---|---|
| **systemd** | Debian, Ubuntu, RHEL, Rocky, Alma, Fedora, Arch, openSUSE | systemd units | systemd sandbox directives |
| **OpenRC** | Alpine (and Gentoo, best effort) | `supervise-daemon` | `rakitra-run` |

### Isolation

Every application has **its own Linux user** (`rk-<app>`) and its own service.

On systemd, hardening is applied automatically: `NoNewPrivileges`, `ProtectSystem=strict`, `ProtectHome`, `PrivateTmp`, `PrivateDevices`, `ProtectKernel*`, `RestrictSUIDSGID`, `RestrictNamespaces`, `LockPersonality`, `SystemCallFilter=@system-service`, an empty `CapabilityBoundingSet=`, and `SocketBindAllow=tcp:<port>` with `SocketBindDeny=any`.

Resource limits use `MemoryMax`, `CPUQuota` and `TasksMax`. This is the main reason to use systemd: it gives the same cgroup isolation and limits as a container without the overhead of a daemon.

OpenRC has no such sandbox directives, so Rakitra ships a small launcher, **`rakitra-run`**, which wraps the app process before `exec`:

- switches to the `rk-<app>` user, sets `no_new_privs` and drops every capability;
- puts the process in a cgroup v2 with memory, CPU and pid limits;
- creates a mount namespace with a read-only root filesystem, a private `/tmp`, and only the app and `data/` directories writable;
- restricts file access with **Landlock** and system calls with **seccomp** (a profile equivalent to `@system-service`).

The helper writes one script `/etc/init.d/rakitra-<app>--<port>` per instance (`supervise-daemon`, which only calls `rakitra-run` with the path of a spec) and the spec `/etc/rakitra/run/<app>--<port>.json` (root, `0600`). Start and stop use `rc-service` and `rc-update` on the `default` runlevel ([ADR 0040](adr/0040-openrc-service-manager.md)). `--allow-degraded` is active only when the owner creates `/etc/rakitra/run.allow-degraded`.

`rakitrad` reads status without root through `rc-service <unit> status`. The helper reads logs from `/var/log/rakitra/<app>.log` (rotated at 8 MiB, one copy `.1`). On OpenRC, log entries have no priority, their time is the time the file was written, and there is no restart count.

Builds and `git clone` use `rakitra-run --job /etc/rakitra/run/build-<app>.json` with the same sandbox and limits as the temporary systemd unit. After each step the helper kills the cgroup `rakitra/build-<app>` through `cgroup.kill`.

The goal is roughly the same level of isolation as the systemd version, tested with the same test suite.

### Ports and files

Applications listen only on `127.0.0.1:<port>` (ports are allocated from 20000 to 29999) or on a Unix socket. Only the proxy is exposed to the public.

The app file layout is defined in [ADR 0010](adr/0010-native-runtime-systemd.md). The `rakitrad` data directory (`/var/lib/rakitra`, mode `0700`) is not used, because the `rk-<app>` user could not enter it.

```
/srv/rakitra/apps/<app>/        # rakitrad:rk-<app>, 0750, created by the helper; root never works inside it
  releases/<release-id>/        # immutable build output, also the working directory
  current -> releases/…         # symlink
  sources/<deployment-id>/      # source being built (since 3.4)
  sources/.<deployment-id>.part/ # upload being extracted (since 3.5)
/srv/rakitra/toolchains/        # one directory per toolchain version, for example node@24.24.0
/var/cache/rakitra-build/<app>/ # build directory: rk-<app>:rakitrad, 0750, created by the helper
/var/lib/rakitra-apps/<app>/    # persistent data: StateDirectory, owned by rk-<app>, 0700
/etc/rakitra/env/<app>.env      # env file with secrets: root, 0600, in a root 0700 directory
```

The systemd units are written by `rakitra-helper`, not by `rakitrad`: `/etc/systemd/system/rakitra-<app>--<port>.service`, one unit per instance. The helper builds the whole unit from a typed spec (app, port, release, program and arguments, resource limits), so `User=`, the sandbox and paths cannot be changed from outside. Arguments are written literally without a shell: `$VAR`, `~` and globs are not expanded.

### The builder

The builder detects the project type (similar to Nixpacks or Railpack, but native): static site, Node or Bun, Go, Rust, Python, PHP and prebuilt binary. Toolchains are installed per version in `/srv/rakitra/toolchains/` (for example `node@24.24.0`), not as global OS packages.

Since step 3.4 ([ADR 0012](adr/0012-builds-and-toolchains.md)), the `rakitra-build` crate reads `rakitra.toml` at the source root if it exists ([ADR 0013](adr/0013-rakitra-toml.md)). The file can set the type, the Node version, `npm run build`, the Go package and the start command. It is also the only way to choose the **binary** type (a prebuilt program copied into the release without a build or a toolchain). Without the file, or with `build = "auto"`, three types are recognised from files at the source root, in this order:

| File | Type | Build | Start |
|---|---|---|---|
| `go.mod` | Go | `go build -o .rakitra/app` for the `main` package at the root, or the only directory in `cmd/` (plain name: letters, digits, `._-`) | `.rakitra/app` |
| `package.json` (`package-lock.json` required) | Node | `npm ci`, then `npm run build` if a `build` script exists | a `start` script that is only `node <plain arguments>` runs directly with `node`; other `start` scripts run through `npm start`; without a `start` script: `node <main>`, or `node server.js` |
| `index.html` | static | none | no process; served by `rakitra-proxy` from a copy of the release ([ADR 0020](adr/0020-static-sites.md)) |

Marker files are read only if they are regular files (symlinks are rejected, not followed) and within a size limit. The Node version comes from `engines.node` when it matches a pinned version, otherwise the newest pinned version is used. Go always uses the newest pinned version, because Go stays backward compatible. A `go.mod` that asks for a newer version is rejected with a message naming both versions.

Builds run as `rk-<app>` through the helper request `run_build`:

- Each step is a temporary unit `rakitra--build-<app>` (`systemd-run --wait`) with the same sandbox as the app unit, `MemoryMax=1G`, a `CPUQuota` equal to the server's core count, and what is left of 30 minutes for the whole build.
- Only one build runs at a time on a server. The helper stops any leftover build unit and removes the previous `work/`, then the first step copies the source there as the app user, so root never copies source contents.
- Deleting an app also deletes its build directory, and is refused while a build is running.
- A build can write only to its cache directory and its private `/tmp`. The network stays open for `npm ci` and `go mod download`.
- Git sources are fetched through the helper request `fetch_git` with the same unit and slot: `git clone --depth=1` as `rk-<app>` into `fetch/` in the cache, at most 10 minutes, at most 1 GiB, without `.git` ([ADR 0011](adr/0011-deployments-and-releases.md#amendment-35b)).

Pinned toolchains (Node 22, 24, 26 and Go 1.26, 1.27, for x86_64 and aarch64) are downloaded by `rakitrad` with the system `curl`, checked against SHA-256, extracted and then `rename`d into place. Archives are extracted without absolute paths or `..`, without hard links, devices or FIFOs, with symlinks that may only point inside, and with limits on size and entry count.

### Static sites

A static site needs no process at all. The files are served directly by `rakitra-proxy`, so it costs 0 MB of RAM. A deployment first checks that the served folder (the source root, or `[static] dir` in `rakitra.toml`) has a regular file `index.html`, then `rakitrad` asks the helper to copy it to `/srv/rakitra/sites/<release>` (`publish_site`). On go-live, `sites` points to that release, the route table is sent again, and the old app instance (if any) is removed after draining ([zero-downtime deployment](#zero-downtime-deployment)). Retention removes the copies of pruned releases with `remove_site`. At startup `rakitrad` asks the helper to delete copies that no release owns (`prune_sites`), including those of deleted apps.

## Containers (optional)

Planned for Phase 2 ([ADR 0045](adr/0045-container-runtime.md), [work plan](roadmap/fase-2.md)). A container app runs on the main server or on a worker.

- **Rootless Podman** is recommended: no daemon and no root socket. Every instance is a systemd unit of its own that runs as the app's user, with ports published on `127.0.0.1` only. Networking uses `slirp4netns` where it exists and `pasta` otherwise. The server needs the packages `podman`, `uidmap`, `slirp4netns` and `catatonit`. On Alpine there is no unit: an OpenRC script runs `rakitra-run --podman`, Podman restarts the container itself, and the network is `pasta` ([amendment 1.7c](adr/0045-container-runtime.md#amendment-17c)).
- **Docker** is supported through the `docker` command, which the helper runs with fixed arguments from a typed spec. Because access to the Docker socket is equivalent to root, `rakitrad` is **not** added to the `docker` group. A Docker instance is a systemd unit too, and its container runs as the user IDs of `rk-<app>` with no capabilities, a read-only root and a network of its app ([ADR 0047](adr/0047-docker.md)). Rakitra neither installs nor configures Docker. While the Docker daemon does not answer, the connection rules of Docker apps are kept as last made, so that changes for other apps still apply.
- Supported: images from a registry, Dockerfile and a safe subset of Docker Compose (`image`, `build`, `command`, `environment`, named volumes, `depends_on`, one public port; other keys are refused). Images are always built with rootless Podman, also on a server that runs apps with Docker.
- A container app without an image is built from its Dockerfile as `rk-<app>`, with 1 GiB of memory, 30 minutes and at most 5 GiB of container storage ([amendment 1.4](adr/0045-container-runtime.md#amendment-14)).
- A Compose app runs all its services in one pod that systemd runs as one unit. Services reach each other by name over the pod's loopback, named volumes are kept until the app is deleted, and an app with a volume is stopped before its next version starts ([ADR 0046](adr/0046-compose.md)).

## Hybrid

One server can run, for example, a Go API natively, Postgres from an OS package and a third-party tool from a Docker image. The runtime is chosen per application.

## Managed databases

PostgreSQL, MySQL or MariaDB, Redis or Valkey, and MongoDB (containers only). Native mode uses OS packages with hardened services. Container mode uses official images. Scheduled backups go to S3-compatible storage and are encrypted before upload.

## Zero-downtime deployment

The design is in [ADR 0021](adr/0021-zero-downtime-deploy.md): the new instance starts on a new port and is checked first, the proxy switches with one table update, and the old instance is stopped only after its requests have had time to finish. A rollback is a deployment of an earlier release without a build.

Every step must be safe if interrupted (crash or power loss). When `rakitrad` starts, unfinished deployments are detected and resolved: they are either completed or failed, never left half done.

Since step 3.3 ([ADR 0011](adr/0011-deployments-and-releases.md)), a deploy engine in `rakitrad` runs deployments, one per app, in queue order. A deployment from source (upload or Git) starts with a build stage ([amendment 3.4c](adr/0012-builds-and-toolchains.md#amendment-34c)):

0. Detect the project type in `sources/<deployment-id>`, make sure its toolchain is installed (download it if not), then ask the helper to run the build. The result, `/var/cache/rakitra-build/<app>/work`, is copied to a new `releases/<id>` (at most 2 GiB and 200,000 entries), and the release and its start command are recorded in the database. The source is deleted after this stage, whether it succeeded or not. A failed step here means `build_failed`, unless the helper could not run the request (`helper_failed`). What the build prints is kept in `/var/cache/rakitra-build/.logs/<app>/<deployment>.log`, readable by root and through `GET /v1/deployments/{id}/build-log` ([ADR 0055](adr/0055-panel-observability-api.md)).
1. Prepare the `rk-<app>` user, install the env file with the app's current variables (also for rollbacks; [ADR 0015](adr/0015-env-file-and-app-logs.md#env-file)), and open a `next` instance on the lowest free port. An env var that cannot be opened means `start_failed`.
2. Write and start its unit through the helper. A leftover unit of the same app on that port is removed first. The instance must be `active` according to `systemctl show`, then stay `active` without a restart for 3 seconds, all within 30 seconds, and pass a health check: a TCP connection to its port, or `GET <path>` answered with 2xx or 3xx if the release has `[healthcheck] path`. Each attempt takes at most 5 seconds. A `Type=simple` service is already `active` as soon as its process is created, even if it crashes right away. `failed`, `inactive`, a unit that cannot be loaded, repeated restarts or a timeout mean `start_failed`.
3. One database transaction moves the app: the `next` instance becomes `live`, the old instance row is deleted and the deployment enters the `switching` state.
4. `current` points to the new release (it is removed if the release is a static site), the route table is sent, and `rakitrad` waits up to 30 seconds for the proxy to accept it. A proxy that does not answer, or cannot use the table (for example because its disk is full), does not block the deployment: it receives the table later, and until then the app's domain may answer 502.
5. If there was an old instance, running requests get 10 seconds, then it is stopped and removed. Release directories pruned by retention are deleted, and the deployment becomes `live`.

Without `--proxy-uid`, there is no proxy to wait for and no draining. Requests longer than 10 seconds and WebSockets to the old instance are cut off.

A failure before step 3 means the deployment is `failed` and the `next` instance is removed. Disk work (deleting releases, replacing `current`) runs on a separate thread, so a large directory does not block the API.

### Recovery at startup

Before working through the queue, `rakitrad` recovers:

- deployments in `switching` are finished first: the table is sent, the proxy is awaited, the old instance is drained, and they are marked `live`;
- deployments in `building` or `starting` are failed (`interrupted`);
- app units without an instance row are removed;
- `current` points to the live release, or is removed if the app runs no program;
- release directories that are not recorded are deleted;
- sources and partial uploads (`.part`) of deployments that are no longer `queued` (including unknown ids) are deleted.

Uploads still being received when `rakitrad` stopped are failed (`interrupted`) before the API socket opens ([amendment 3.5a](adr/0011-deployments-and-releases.md#amendment-35a)).

Recovery runs after the API is ready, because it may wait for the helper, but no deployment is processed before recovery finishes. A step that fails (for example because the helper does not answer) is logged, the other steps continue, and everything is retried at the next start.

Units and directories of apps that the database does not know are never touched, only reported as warnings. So a `rakitrad` started with a new database, or with one from another installation, does not delete real apps.

## Resource budget

| Component | RAM (target) | Binary size |
|---|---|---|
| `rakitrad` | ≤ 30 MB | ≤ 22 MB |
| `rakitra-proxy` | ≤ 15 MB | ≤ 6 MB |
| `rakitra-helper` | ≤ 3 MB | ≤ 2.5 MB |
| `rakitra` (CLI; RAM figure is for `rakitra bridge`) | ≤ 4 MB | ≤ 10.5 MB |
| **Total Rakitra** (without the bridge) | **≤ about 50 MB** | |

`rakitra bridge` runs only while a remote CLI session is open (one process per connection), so it is not part of the fixed total. On a 512 MB VPS, about 400 MB or more stays available to applications. These numbers are measured in CI and are a gate ([dev/testing](dev/testing.md#test-layers)): a pull request that exceeds a budget fails.

### How they are measured

- The measured binaries are static musl release builds, the same ones that are released.
- RAM is the RSS (`VmRSS`) when the binary is ready to serve, and the peak RSS (`VmHWM`) after load. Both must stay under the target. MB here means MiB.
- **Helper:** 8 parallel clients × 1,000 requests (one connection each), including requests outside the allowlist that must be rejected.
- **`rakitrad`:** 16 parallel clients × 250 HTTP requests over the API socket (one connection each). One tenth ask for a path that does not exist. The database is new for every measurement.
- **`rakitra-proxy`:** 4 clients × 24 requests over the control socket (one connection each, served one at a time). One third are route tables that fill a whole frame (1 MiB) and differ from the previous one, so the proxy decodes, writes to disk and swaps them while still holding the old table. The rest are status requests and requests that must be rejected. The state directory is new for every measurement. Then three waves of visitors hit a fake app whose response is 16 KiB, 32 visitors at a time:
  - HTTP: 64 sequential requests on one connection, with one WebSocket open beside them;
  - HTTPS: the same, plus 4 different certificates per visitor, so the cache of 128 certificates is full;
  - HTTP/2: one connection per visitor with 2 concurrent requests, so 64 concurrent requests in total.
- The 15 MB proxy target applies to this load, not to everything the proxy accepts. Each HTTP/2 request being served holds one connection to the app (about 23 KiB). In the measurement of 2026-12-19, 96 concurrent requests stayed under 15 MB, 128 used up to 15.9 MB and 192 up to 18.6 MB. The limit of 1,024 concurrent requests ([03-proxy](03-proxy.md#http2-53c)) bounds their number but does not keep RAM under 15 MB.
- **Attack load** measured on 2026-12-20, with visitors that request a 1 MiB response and then read nothing. In the first two rows, "Before" means without the 2 MiB limit on waiting responses. In the last two rows that limit already existed, but excess requests were still answered with a 503 page instead of an empty body; the load was not measured without both limits.

  | HTTP/2 load | Before | After |
  |---|---|---|
  | 256 requests on 4 connections | 39 MiB | 18 MiB |
  | 1,024 requests on 16 connections | 133 MiB | 48 MiB |
  | 25,600 requests on 256 connections (the quota of one IP address) | 132 MiB | 82 MiB |
  | 100,000 requests on 1,000 connections (close to the limit of the whole proxy) | 393 MiB | 195 MiB |

  The remainder is TLS buffers, per-connection HTTP/2 bookkeeping and connections to apps. All of it is bounded by the number of connections (1,024) and requests (1,024), not by the 15 MB budget. Over HTTP/1.1, 1,000 such TLS connections use about 46 MiB.
- **`rakitra bridge`:** 512 chunks of 64 KiB (32 MiB) sent through stdin, echoed by a fake socket, which must come back intact through stdout. Because the socket path is fixed, the bridge runs in a user and mount namespace (`unshare --user --map-root-user --mount`) with a tmpfs on `/run`, so the measurement needs no root and does not touch the host's `/run`. A runner that refuses user namespaces fails the measurement instead of skipping it.
- The logs of a measured process are not read after it is ready, so its stderr pipe is closed. The binary must keep serving even when it can no longer write logs, and every measurement proves it.
- **`rakitrad --role agent`** (limit 15 MiB): the tool runs a fake main with a temporary CA, sends 2,000 pings over the real channel and counts the pongs.
- The tool is `rakitra-budget` in `tools/budget/`, run with `just budget`.

### Builds are the biggest problem on small servers

Building a Node or Rust project can need more than 1 GB of RAM. The options:

1. **Local build:** `rakitra deploy --build-local` builds on your laptop and uploads the artifact.
2. **CI build:** GitHub Actions builds the artifact or image, and Rakitra only pulls and runs it.
3. **Separate build server** (later phase).
4. Building on the server still works with automatic swap, a build queue (one build at a time) and a memory limit for builds.
