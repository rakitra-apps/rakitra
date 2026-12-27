# 01 · Architecture

This page describes the programs that make up Rakitra, how they talk to each other, and how several servers work together. It is the design for the whole product. `rakitra tui`, `rakitra-vpn`, the web UI and the container runtimes belong to later phases ([roadmap](10-roadmap.md)).

## Components (binaries)

| Binary | Runs as | Responsibility |
|---|---|---|
| `rakitrad` | user `rakitra` (unprivileged) | Control plane: API, SQLite, authentication, builds, deployment orchestration, serving the web UI (embedded Svelte assets). On a worker it runs with `--role agent` |
| `rakitra-helper` | root, deliberately tiny | Runs only allowlisted privileged operations: writing service units, nftables, creating per-app users, WireGuard, OS packages. It has no network access |
| `rakitra-proxy` | user `rakitra-proxy` with `CAP_NET_BIND_SERVICE` | Reverse proxy, TLS and ACME, domain routing, load balancing, rate limiting |
| `rakitra-run` | started by the init system | Sandbox launcher for native apps on OpenRC ([02-runtime](02-runtime.md#native-systemd-or-openrc)) |
| `rakitra` | the local or remote user | Command line and terminal UI (`rakitra tui`) in one binary |
| `rakitra-vpn` | client (needs admin rights for TUN) | WireGuard client with SSO or passkey sign-in and short-lived, automatic peer configuration |

**Why it is split:** each binary gets only the privileges it needs. If `rakitrad` is compromised, the attacker does **not** immediately become root. The proxy can also be restarted or upgraded without touching the control plane.

## Diagram

```
                Internet
                   │  TCP 80/443  (+ UDP 443 for WireGuard, optional)
        ┌──────────▼──────────┐
        │   nftables (deny)   │
        └──────────┬──────────┘
                   │
        ┌──────────▼──────────┐        ┌─────────────────────┐
        │   rakitra-proxy     │◄───────│ route table (push)  │
        │ TLS · ACME · routing│  UDS   │                     │
        └───┬───────────┬─────┘        │      rakitrad       │
            │           │              │  API · SQLite · Web │
   panel.domain    app.domain          │  build · deploy     │
            │           │              └───┬─────────────┬───┘
            ▼           ▼                  │ UDS         │ UDS / API
       rakitrad    ┌──────────────┐ ┌──────▼───────┐ ┌───▼──────────────┐
       (Web/API)   │ native apps  │ │rakitra-helper│ │ Podman / Docker  │
                   │ (systemd/    │ │   (root)     │ │   (optional)     │
                   │  OpenRC)     │ └──────────────┘ └──────────────────┘
                   ├──────────────┤
                   │ app container│
                   └──────────────┘

 Clients: rakitra (CLI/TUI) ── HTTPS | SSH tunnel | WireGuard ──► rakitrad
          rakitra-vpn ── WireGuard ──► private server network
          Browser ── HTTPS ──► web UI (Svelte)
```

## Communication between binaries

### Local sockets

All local communication uses **Unix domain sockets**. File permissions decide who may connect, and `SO_PEERCRED` identifies the caller. No internal TCP ports are open.

`/run/rakitra` belongs to `root:root` with mode `0755` and is created by the installer (tmpfiles.d). No Rakitra process can write to it directly. Each process has its own subdirectory, so a compromised process cannot swap another process's socket.

### API socket: `/run/rakitra/rakitrad/api.sock`

This is the `rakitrad` API, used by the local command line. Its rules are in [ADR 0004](adr/0004-local-api.md) and [ADR 0009](adr/0009-api-authentication.md). A client that closes its write side after sending a request still receives the response ([ADR 0005](adr/0005-fuzzing-harness.md#consequences)).

- **Directory:** created by the installer, owned by `rakitrad:rakitra`, mode `2750`. The setgid bit makes the socket inherit the `rakitra` group without `rakitrad` being a member of it. A directory that `rakitrad` creates itself (for development) has mode `0700`.
- **Startup checks:** `rakitrad` refuses to start if the directory is not its own, is reached through a symlink, is open to other users, is group writable, or grants group access without setgid or to a group other than `rakitra`. The group is looked up in `/etc/group` only (the installer creates it as a local system group), and only when the directory grants group access.
- **Access:** the socket has mode `0660` and the lock file `0600`. Members of the `rakitra` group (`usermod -aG rakitra <user>`) and root can connect. Every request still needs a session, except `health`, `version`, login and the root emergency path ([04-security](04-security.md#authorization)).
- **Caller identity:** the caller's uid (`SO_PEERCRED`) is read before a single byte is read and becomes the request origin (`socket:uid=<uid>`). `rakitrad` refuses to run as root.
- **Schema:** [docs/api/openapi.json](api/openapi.json), generated from `rakitra-api` with `cargo xtask openapi`.

### Helper socket: `/run/rakitra/helper/helper.sock`

Only `rakitrad` may talk to the helper.

- The helper creates the `helper/` directory (mode `0750`, group `rakitrad`) and its socket (`0660`) itself, then checks the UID of every connection.
- The UID and GID of `rakitrad` are passed with `--allowed-uid` and `--allowed-gid` by the service unit that the installer writes. The value `0` (root) is rejected, because a `rakitrad` running as root or with the root group would remove the privilege separation.
- The helper runs as root and changes groups and modes, so the path must be safe. `--socket-dir` must be an absolute path without `.` or `..`. Every directory above it must be a real directory (not a symlink), owned by root (or the helper), and not writable by group or others unless it has the sticky bit. This is why `/run/rakitra` belongs to root.
- The group and mode of the directory are changed through a handle that was checked to be the same as the inspected directory.
- A `helper.lock` file (`0600`) in that directory stops a second helper from taking over the socket of a running one. On shutdown the helper removes only the socket it created.

**What the helper can do.** The allowlist is in `rakitra_ipc::helper` ([ADR 0010](adr/0010-native-runtime-systemd.md)): create and delete `rk-<app>` users, give the user of a container app its subordinate IDs, write and delete systemd units, start, stop and restart instances, install env files, run build steps and Git clones as `rk-<app>`, and delete app data. The helper builds paths, user names and unit names itself from the typed app name and port. It runs `useradd`, `usermod`, `userdel` and `systemctl` with absolute paths, without a shell, with an empty environment, without output, and with a 60 second timeout.

**Env files.** `rakitrad` stages them in the directory given by `--env-staging-dir` (default `/var/lib/rakitra/env-staging`; on worker servers the installer points it to `/var/lib/rakitra-agent/env-staging`). The helper then copies them to `/etc/rakitra/env`. It opens them without following symlinks and without blocking, and rejects anything that is not a regular file owned by `rakitrad` with a single link, or that is larger than 2 MiB.

**Service status** does not go through the helper, because reading it does not need root.

**Private Git tokens** reach the clone through an env file in `/run/rakitra-helper/git` (tmpfs, owned by root, mode `0700`), not through unit properties, which every user can read with `systemctl show`. The file has mode `0600`, is removed after the clone whatever its result, and is swept when the helper starts ([ADR 0011, amendment 3.5d](adr/0011-deployments-and-releases.md#amendment-35d)).

### Proxy socket: `/run/rakitra/proxy/proxy.sock`

`rakitrad` pushes configuration to the proxy. The installer creates the directory, owned by `rakitra-proxy:rakitrad` with mode `2750` (the same pattern as the API directory), and the proxy serves only the `rakitrad` UID ([ADR 0017](adr/0017-proxy-config.md)).

### Protocols

- **Public API:** REST and JSON (axum), with SSE or WebSocket for live logs and events. The OpenAPI schema is generated from the Rust code (utoipa). The TypeScript client for Svelte and the Rust client for the command line are generated from the same schema.
- **Helper protocol:** strictly typed requests (Rust enum, serde, `deny_unknown_fields`), never free-form shell commands. For example: `WriteUnit { app_id, spec }`, `ApplyFirewall { profile }`, `AddWgPeer { pubkey, ip, ttl }`.
- **Proxy configuration:** `rakitrad` pushes a complete, versioned route table. The proxy saves the *last known good config* to disk, so it keeps running if `rakitrad` dies. Reload is atomic (`RwLock<Arc<…>>`) and drops no connections. The table, the messages and the config file are described in [ADR 0017](adr/0017-proxy-config.md).
- **Protocol versions:** every IPC message carries a version number. Binaries with different versions (during a staged upgrade) must reject each other with a clear error instead of misreading the message.
- **Wire format:** a frame with a big-endian `u32` length (at most 1 MiB) containing one JSON object `{"v":1,"id":…,"body":…}`. See [ADR 0002](adr/0002-ipc-wire-format.md) for the reasoning and `crates/rakitra-ipc` for the implementation.

## Multi-server

One server is **main** (it has SQLite, the web UI and the API). Other servers are **workers** that run `rakitrad --role agent`. An agent has no database and no web UI, so its footprint is even smaller ([ADR 0028](adr/0028-agent-role.md)): it stores the desired state as a versioned file and keeps apps running while main is down.

```
          ┌──────────── main ─────────────┐
          │ rakitrad (role=main) · SQLite │
          │ Web UI · API · scheduler      │
          └──────▲──────────────▲─────────┘
                 │ mTLS 443     │ mTLS 443   (connections are opened BY the worker)
       ┌─────────┴───┐    ┌─────┴───────┐
       │  worker A   │    │  worker B   │
       │ rakitrad    │    │ rakitrad    │
       │ (agent)     │    │ (agent)     │
       │ helper·proxy│    │ helper·proxy│
       └─────────────┘    └─────────────┘
```

- **Join:** on main, `rakitra server add worker-a` produces a short-lived, single-use token. On the worker, run `curl -fsSL https://get.rakitra.app | sh -s -- join https://panel.example.com --name worker-a`. The installer asks for the token without echo and then runs `rakitra join` ([ADR 0036](adr/0036-worker-join-client.md), [ADR 0037](adr/0037-agent-unit-installer.md)). The worker generates its own key pair and main signs a client certificate (Rakitra's internal CA). All later connections use **mTLS** ([ADR 0027](adr/0027-agent-channel.md)): the proxy on main passes connections with ALPN `rakitra-agent/1` straight through to `rakitrad`, which checks the worker certificate against the internal CA and the database.
- **Connection direction:** the worker connects to main (outbound, over 443, persistent WebSocket or HTTP/2). Workers open no extra ports; their ports 80 and 443 serve applications only.
- **Desired state:** main sends the specification (apps, domains, and env values encrypted for that worker). The agent keeps the latest copy on disk, so apps and the proxy on the worker keep running when main is down or the connection is lost. The agent sends back status, metrics and logs.
- **One proxy per server:** each worker has its own `rakitra-proxy` and its own certificates. An app's domain points to the IP of the worker that runs it.
- **Secrets:** environment variables are re-encrypted to the public key of the target worker. A worker can read only the secrets of its own apps.
- **Revocation:** `rakitra server remove` revokes the worker certificate, and its connection is refused immediately.
- **Main with a private panel:** the agent endpoint stays on 443 but accepts only connections with a valid client certificate (mTLS), separate from the panel routes.
- **Later phases:** a WireGuard mesh between servers for private app-to-database traffic, and moving apps between servers.

## Repository layout

```
rakitra/
├── Cargo.toml                # workspace
├── CONTRIBUTING.md           # contribution rules
├── CHANGELOG.md
├── LICENSE                   # AGPL-3.0
├── crates/
│   ├── rakitra-core/         # domain model, validation, errors
│   ├── rakitra-api/          # API types and OpenAPI (utoipa)
│   ├── rakitra-db/           # SQLite, migrations, repositories
│   ├── rakitra-auth/         # argon2, totp, webauthn, oidc, sessions, rbac
│   ├── rakitra-runtime/      # RuntimeDriver trait: native (helper and systemctl show), later podman and docker
│   ├── rakitra-build/        # detection and builds per language
│   ├── rakitra-ipc/          # UDS protocol between binaries
│   ├── rakitra-crypto/       # secret encryption (ADR 0008), signing
│   ├── rakitra-dns/          # DnsProvider trait and implementations
│   ├── rakitra-wg/           # WireGuard utilities (server and client)
│   ├── rakitra-tokens/       # TUI colours, generated from design/tokens.json by `cargo xtask tokens`
│   └── rakitra-testkit/      # fixtures, fakes, proptest generators (dev-dependency only)
├── bins/
│   ├── rakitrad/
│   ├── rakitra-helper/
│   ├── rakitra-proxy/
│   ├── rakitra-run/
│   ├── rakitra/              # CLI and TUI
│   └── rakitra-vpn/
├── fuzz/                     # cargo-fuzz targets
├── web/                      # SvelteKit (adapter-static): the panel
├── site/                     # SvelteKit: landing page and docs (Phase 5)
├── installer/install.sh
├── packaging/                # systemd units, OpenRC scripts, deb/rpm/apk (nfpm)
├── docs/
└── referensi/                # design PDFs
```

The layout shows the planned structure. Some directories and crates appear only in the phase that needs them.

**Main dependencies:** `tokio`, `axum`, `hyper`, `rustls`, `instant-acme`, `rusqlite` (bundled SQLite, [ADR 0003](adr/0003-rusqlite.md)), `argon2`, `totp-rs`, `webauthn-rs`, `openidconnect`, `clap`, `ratatui`, `gix` (git), `nftables` (JSON API), `tracing`, `rust-embed`, `utoipa`, `secrecy`, `thiserror`.

Every new dependency must pass the rules in [dev/coding-standards](dev/coding-standards.md#dependencies).
