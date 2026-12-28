# Phase 2: work plan and checklist

The detailed steps for [Phase 2 of the roadmap](../10-roadmap.md#phase-2-containers-server-management-basic-web-ui). This document is updated every time a step is merged into `develop`, so the current status can always be read here.

**Approval:** the owner approved this plan and its [order](#owner-decisions) on 2026-12-27. Steps marked 📝 still need their own ADR.

**Final goal:** on a 1 vCPU / 512 MB VPS, within the RAM budgets, an owner can run native and container apps, limit which of them may reach each other, manage the Docker, Podman and native services of the server, and do all of it from the CLI, the terminal UI and the web UI. Release `v0.3.0`.

## How to read this

- One step is roughly one PR into `develop`. A large step may be split into several PRs; its number does not change.
- Markers:
  - 🔒 sensitive code: needs an independent review in a clean context ([code review](../dev/code-review.md)).
  - 📝 needs an ADR approved by the owner before code is written.
  - 📦 adds a dependency: needs owner approval.
- Status: ✅ done (with PR number), 🔄 in progress, ⬜ not started, ⏸️ waiting for an owner decision.
- Tests are written with each step and run at the end of the phase ([order of work](../dev/code-review.md#order-of-work)).
- A feature is finished when the CLI, the terminal UI and the web UI all have it ([interfaces](../06-interfaces.md)). In this plan the API and CLI come with the feature (M1 to M3), and the two user interfaces follow in M4 and M5.

## Progress summary

| Milestone | Contents | Steps | Status |
|---|---|---|---|
| M1 | Containers: Podman, Dockerfile, Compose, Docker | 7 | ✅ 7/7 |
| M2 | Connections between apps: declared connections, strict rules per app | 5 | ✅ 5/5 |
| M3 | Docker, Podman and server management | 9 | ✅ 9/9 |
| M4 | Basic web UI | 9 | ✅ 9/9 |
| M5 | Terminal UI | 4 | ✅ 4/4 |
| M6 | Final testing, documentation, release | 5 | 🟨 1/5 |

## M1 · Containers

- [x] **1.1** ✅ 📝 Plan, measurements of rootless Podman on every tier 1 distribution, and [ADR 0045](../adr/0045-container-runtime.md) (accepted 2026-12-27).
- [x] **1.2** ✅ The runtime of an app in the database, the API and the CLI. The `rk-<app>` of a container app gets a range of subordinate IDs ([amendment 1.2](../adr/0045-container-runtime.md#amendment-12)).
  - [x] **1.2a** ✅ Validated types for the runtime, the image and the container port; migration 0025.
  - [x] **1.2b** ✅ API, OpenAPI and CLI. A container app cannot be deployed before 1.3.
  - [x] **1.2c** ✅ 🔒 IPC request and helper code that give `rk-<app>` its subordinate IDs. Nothing sends the request before the Podman driver of 1.3.
- [x] **1.3** ✅ 🔒 The Podman driver for registry images: units composed by the helper, ports on `127.0.0.1`, health checks, zero downtime deployment, rollback, logs, app removal, and the options that relax the container defaults (API, CLI, audit log). Measures memory with several containers and checks that a container cannot reach the host's loopback.
  - [x] **1.3a** ✅ 📝 Spike on the four tier 1 distributions and [amendment 1.3](../adr/0045-container-runtime.md#amendment-13).
  - [x] **1.3b** ✅ Migration 0026: a release holds a pinned image, the deployment kind `image`, the container options of an app.
  - [x] **1.3c** ✅ 🔒 IPC and helper: per app container storage and keeper unit, subordinate IDs, image pull and removal. `rakitrad` sends the requests in 1.3e. The sandbox of the transient pull unit was not tried in the spike; the system test of 1.3g covers it.
  - [x] **1.3d** ✅ 🔒 Helper: compose the container unit and its sandbox per `systemd` version, with a fuzz target. The `helper_container_unit` target is in the CI fuzz matrix.
  - [x] **1.3e** ✅ `rakitrad`, API and CLI: deployment, health check, instance switch, rollback, logs, app removal, pruning of old images. Reading a container's journal and the health check through Podman's forwarder are verified by the system test of 1.3g.
  - [x] **1.3f** ✅ 🔒 The options that relax the container defaults, with the audit log.
  - [x] **1.3g** ✅ System test scenario, memory measurement, documentation and `CHANGELOG.md`. The `containers` scenario passes on Debian 13 ([measurements](../adr/0045-container-runtime.md#measured-with-the-implementation)); the other tier 1 distributions run before the release.
- [x] **1.4** ✅ 🔒 Dockerfile builds with rootless Podman as `rk-<app>`, with limits on memory, CPU, disk and time. `rakitra.toml` gets its container keys ([amendment 1.4](../adr/0045-container-runtime.md#amendment-14)). Measured by a spike on the four tier 1 distributions; the helper's build command runs in the system test before the release.
- [x] **1.5** ✅ 🔒 Compose: a strict parser for the accepted subset (`saphyr-parser`), one Podman pod per instance, named volumes, and stop then start for an app with a volume ([ADR 0046](../adr/0046-compose.md)). Tests are written, not run; the helper's pod unit runs in the system test before the release.
- [x] **1.6** ✅ 🔒 📝 The Docker driver: the helper runs the `docker` command from a typed spec ([ADR 0047](../adr/0047-docker.md)). The unit's design was measured by hand on Docker 29 and 20.10; the helper's code still has to run against a daemon before the release.
- [x] **1.7** ✅ 🔒 Containers on workers and on Alpine (OpenRC), and installer support.
  - [x] **1.7a** ✅ The installer adds the Podman packages with `--containers` (Debian and Ubuntu, systemd).
  - [x] **1.7b** ✅ 🔒 Container apps on workers ([amendment 1.7b](../adr/0045-container-runtime.md#amendment-17b)). Protocol version 10. Tests are written, not run; a system test with a worker is still to be written.
  - [x] **1.7c** ✅ 🔒 Container mode on Alpine (OpenRC), and `--containers` there ([amendment 1.7c](../adr/0045-container-runtime.md#amendment-17c)). Tests are written, not run; the launcher and helper code has not run on an Alpine server.

## M2 · Connections between apps

Rules for which app may reach which, for native, Podman and Docker apps. Added by the owner on 2026-12-27, after an incident on another platform (Docker Swarm) where one compromised container spread to every other one over an open internal network.

- **Strict rules are off by default** and turned on per app (K28). An app without them behaves as it does today.
- An app with strict rules reaches another app only through a connection declared for that pair. A shared server, project or network grants nothing.
- Starting point: a native app can reach the port of any other app on `127.0.0.1`. A container app cannot reach the host's loopback, so it needs a declared connection to reach another app at all. Nothing that is closed today is opened without one.
- Likely mechanism, to be proven in 2.1: `nftables` rules that match the `rk-<app>` user of native and rootless Podman traffic, and the network of the app for Docker.
- Limits: connections are between apps on the same server (between servers needs the mesh of Phase 4), and the services inside one Compose app still share its pod.

- [x] **2.1** ✅ 🔒 📝 Spike and [ADR 0049](../adr/0049-app-connections.md): `nftables` rules per `rk-<app>` user, a stable connection port for each declared connection, and a forwarder per connection for Docker. Measured on Debian 13, Ubuntu 22.04 and Alpine.
- [x] **2.2** ✅ 🔒 Migration, API and CLI: declare and remove connections, turn strict rules on for an app, audit log.
- [x] **2.3** ✅ 🔒 IPC and helper: connections and strict rules for native and Podman apps, with `systemd` and OpenRC, on the main server and on workers. The rules are there before the app starts and survive a reboot, and a strict app does not start without them. Protocol versions: IPC 14, worker link 11. Instance units written before this version get the start check when they are next written (the next deployment). Tests are written, not run; the rules run in the system test of 2.5.
- [x] **2.4** ✅ 🔒 The same for Docker apps: rules on each app's bridge, and `systemd-socket-proxyd` units that run as the source's user for connections to apps and loopback addresses. Tests are written, not run; the rules run in the system test of 2.5.
- [x] **2.5** ✅ 🔒 System test (the `connections` scenario of `rakitra-vm`: a strict app reaches its connection and nothing else of the server, for each runtime, and does not start without its rules), documentation and `CHANGELOG.md`. The scenario is written, not run; it runs with the other tests before the Phase 2 release.

## M3 · Docker, Podman and server management

The containers, images, volumes and networks of the Docker and Podman of a server, managed from Rakitra, so that an owner sets up a server with one tool (K29). API and CLI come here, the web UI and terminal UI in M4 and M5.

- Resources Rakitra did not create are listed and managed too.
- **This is root equivalent.** Full control of Docker can read and write any file of the server, so a stolen panel session gives the whole server. 3.1 decides the protections: owner only, a second factor, re-authentication, audit log, and typed operations in the helper with no raw access to the socket.
- Podman keeps a separate set of resources per user.
- Changed by the owner on 2026-12-27 ([ADR 0051](../adr/0051-server-management-owner-changes.md)): Docker Swarm is left out, because Rakitra's workers are the way to run several servers; secrets and configs are Rakitra's own, encrypted; containers Rakitra creates log through Rakitra.

- [x] **3.1** ✅ 🔒 📝 Design and ADR: [ADR 0048](../adr/0048-server-management-security.md) (security, accepted 2026-12-27) and [ADR 0050](../adr/0050-server-management-operations.md) (which operations, resources of root and other users, workers, RAM budgets). Spike on Debian 12, Ubuntu 22.04 and Alpine 3.25. Replaces parts of [ADR 0047](../adr/0047-docker.md) and K25.
- [x] **3.2** ✅ 🔒 Inventory of containers, pods, images, volumes, networks and disk use, on the main server and on workers.
- [x] **3.3** ✅ 🔒 Containers and pods: create, start, stop, restart, remove, inspect, stats and logs.
- [x] **3.4** ✅ 🔒 A terminal inside a container: `rakitra terminal` and the WebSocket API, on the main server and workers. The exec behaviour of real engines is checked by 3.10.
- [x] **3.5** ✅ 🔒 Images and registries: pull, build from a Git or archive URL, tag, push, remove, registry login, prune. Building from an uploaded archive is not done. The behaviour of real engines is checked by 3.10.
- [x] **3.6** ✅ 🔒 Volumes and networks: create, remove and prune. The behaviour of real engines is checked by 3.10.
- [x] **3.7** ✅ 🔒 Rakitra's own secrets and configs, encrypted, and stacks from Compose files. The behaviour of real engines is checked by 3.10.
- **3.8** Removed: Docker Swarm ([ADR 0051](../adr/0051-server-management-owner-changes.md)).
- [x] **3.9** ✅ 🔒 📝 Native services of the server: list, start, stop, restart, enable and logs, with `systemd` and OpenRC. OpenRC keeps no log per service ([ADR 0053](../adr/0053-native-services.md), proposed). The behaviour of real systems is checked by 3.10.
- [x] **3.10** ✅ 🔒 System test, documentation and `CHANGELOG.md`. The `managed` and `connections` scenarios are written; they run at the end of the phase.

## M4 · Basic web UI

The design is in [07-web-ui-design](../07-web-ui-design.md). The logo files it lists as an open item are needed before 4.3.

- [x] **4.1** ✅ 🔒 📝 📦 SvelteKit with `adapter-static` in `web/`, assets embedded in `rakitrad` with a strict CSP, a TypeScript client generated from OpenAPI, the translation catalogue, and the web lint and axe gates. Checks the `rakitrad` binary size and RAM budgets.
- [x] **4.2** ✅ 🔒 API the pages need and that does not exist yet: app status with CPU and RAM, server overview, and live build logs of a deployment.
- [x] **4.3** ✅ 🔒 Shell (sidebar, pickers, command palette), login with TOTP, account, active sessions.
- [x] **4.4** ✅ Server overview, projects and apps.
- [x] **4.5** ✅ Deployments with live build logs, rollback, and app logs.
- [x] **4.6** ✅ 🔒 Domains and TLS, DNS providers, env vars and secrets, Git sources, connections between apps.
- [x] **4.7** ✅ 🔒 Servers, audit log, settings (panel access), and the "Source" link (AGPL section 13).
- [x] **4.8** ✅ 🔒 Docker and Podman: containers, pods, images, volumes, networks and stacks, and Rakitra's secrets and configs.
- [x] **4.9** ✅ 🔒 Container terminal and native services.

VPN devices belong to Phase 3.

## M5 · Terminal UI

`rakitra tui`, over the local socket or any remote ([TUI](../06-interfaces.md#tui-ratatui)), with the colours of `rakitra-tokens`.

- [x] **5.1** ✅ 📦 The app list with status, CPU and RAM ([ADR 0057](../adr/0057-terminal-ui.md)).
- [x] **5.2** ✅ Streaming logs, deploy and rollback. The log and the build output are polled ([ADR 0057](../adr/0057-terminal-ui.md)).
- [x] **5.3** ✅ 🔒 Domains, env vars, connections between apps and panel mode ([ADR 0057](../adr/0057-terminal-ui.md)).
- [x] **5.4** ✅ 🔒 Docker and Podman resources and native services.

## M6 · Final testing, documentation and release

- [ ] **6.1** ⬜ All tests and local gates: fmt, clippy, tests, coverage, `cargo deny`, web lint, system tests on every image, h2spec and fuzzing. Mutation testing runs when the owner asks. Open: the CI fuzz matrix lacks `compose_stack`, `cargo deny` reports duplicate versions, and three binaries are over their size budget.
- [x] **6.2** ✅ 🔒 Self review, `/code-review` and `/security-review` of the whole phase diff.
- [x] **6.3** ✅ Acceptance test of the final goal on a 1 vCPU / 512 MB VM, with memory measurements against the budgets.
- [x] **6.4** ✅ User documentation: containers, connections, server management, web UI and terminal UI ([guides](../guides/containers.md)).
- [ ] **6.5** ⬜ Release `v0.3.0`.

## Owner decisions

Approved on 2026-12-27.

| # | Topic | Decision |
|---|---|---|
| K1 | Order | Containers come first |
| K2 | Driving Docker | The helper runs the `docker` command with fixed arguments from a typed spec, without `bollard` |
| K3 | Compose | Rakitra reads the file itself and accepts only a safe subset |
| K4 | Image builds | Always with rootless Podman or Buildah, also on a server that runs apps with Docker |
| K5 | Order of the container work | Podman, then Dockerfile, then Compose, then Docker |
| K6 | Phase 1 | Complete with no open debt. The unfinished items are [removed from scope](fase-1.md), not carried into Phase 2 |
| K7 | Order after M1 | Connections between apps, server management, web UI, terminal UI (changed by K29) |
| K8 | Releases | `v0.3.0` at the end of the phase, with a `v0.3.0-alpha.N` after M1 so containers can be tried earlier |
| K9 | Containers ([ADR 0045](../adr/0045-container-runtime.md)) | The strongest unit sandbox each distribution accepts; `slirp4netns` where it exists, `pasta` otherwise; no capabilities and a read-only root by default |
| K10 | `rakitra.toml` for containers (step 1.2) | Its container keys arrive with Dockerfile builds in 1.4, because an app from a registry image has no source |
| K11 | Relaxing the container defaults (step 1.2) | Stored on the app and set through the API and the CLI in 1.3, not in `rakitra.toml` |
| K12 | Subordinate IDs (step 1.2) | Only for container apps |
| K13 | Runtime of an app (step 1.2) | Fixed at creation; the image names its registry host; no container apps on workers before 1.7 |
| K14 | Podman spike (step 1.3) | On Ubuntu 22.04, Debian 12, Ubuntu 24.04 and Debian 13 before the formats are fixed ([amendment 1.3](../adr/0045-container-runtime.md#amendment-13)) |
| K15 | Installing Podman (step 1.3) | A deployment fails with a clear message without it; the installer adds it in 1.7 |
| K16 | Changing the image (step 1.3) | `deploy --image` takes a new image and saves it on the app |
| K17 | Persistent volumes (step 1.3) | Deferred to 1.5 |
| K18 | Running tests | CI, system tests, gates, fuzzing, mutation runs and reviews run only when Phase 2 is about to be released. Until then a step runs `cargo fmt` and `cargo check` |
| K19 | Dockerfile source (step 1.4) | A container app without an image is built from its source (upload or Git) |
| K20 | Dockerfile builds (step 1.4) | `podman build` as `rk-<app>` in a transient unit with the limits of a native build; internet allowed, host loopback closed; stopped when the app's storage passes 5 GiB or the disk runs short |
| K21 | `rakitra.toml` (step 1.4) | Only `[container] dockerfile`; relaxing the sandbox stays in the API and CLI |
| K22 | YAML parser (step 1.5) | `saphyr-parser`, if its licence and advisories pass; anchors, aliases, tags and unknown keys refused |
| K23 | Compose network (step 1.5) | One Podman pod per Compose app, so services talk over the pod's loopback |
| K24 | Volumes (step 1.5) | Named volumes per app, removed with the app after a confirmation that says so. An app with a volume deploys by stop then start |
| K25 | Docker (step 1.6) | Containers run as the IDs of `rk-<app>`, with `--cap-drop=all` and a network per app, without an opt out. Images and Dockerfiles only. Rakitra neither installs nor configures Docker |
| K26 | Workers, Alpine, installer (step 1.7) | Workers build and run with the same helper; Alpine gets a container mode without `no_new_privs`; the installer adds the Podman packages with `--containers` |
| K27 | Spikes | Measurements in VMs before the formats of 1.4 to 1.7 are fixed are allowed; they are not test runs |
| K28 | Connections between apps (new M2) | Rules for native, Podman and Docker apps. Strict rules are optional per app and off by default |
| K29 | Full Docker, Podman and server management | Added to Phase 2. Full authentication, managed databases and backups move to [Phase 3](fase-3.md) |
