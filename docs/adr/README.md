# Architecture Decision Records (ADR)

An ADR records an important technical decision: what was decided, why, and what follows from it. This keeps decisions from being reopened without a new reason, and tells contributors where the limits are.

## When an ADR is required

- Adding or replacing a major dependency (runtime, framework, cryptography, database driver)
- Changing a privilege boundary (what runs as root, who may talk to whom)
- Changing the IPC protocol format, the public API, the `rakitra.toml` schema or a storage format
- An exception to a rule (for example using `unsafe`, or lowering a test threshold for a crate)
- Departing from the documents in `docs/`
- A decision the owner asks to have recorded

## How to write one

1. Copy [0000-template.md](0000-template.md) to `NNNN-short-title.md` (next number in sequence).
2. Fill it in with status `Proposed`, then submit it in a pull request.
3. The owner decides: `Accepted`, `Rejected`, or asks for changes.
4. The content of an accepted ADR does not change. If a decision changes, write a new ADR with status `Supersedes NNNN`, then set the old ADR's status to `Superseded by NNNN`.

## Index

The initial concept decisions (licence, multi-server, DNS-01, distributions, domains, panel modes, working process) are recorded in [00-overview](../00-overview.md#decisions). ADRs start at `0001`.

| No | Title | Status |
|---|---|---|
| [0001](0001-monorepo.md) | A single repository (monorepo), without submodules | Accepted |
| [0002](0002-ipc-wire-format.md) | IPC wire format: length prefixed JSON | Accepted |
| [0003](0003-rusqlite.md) | SQLite access through `rusqlite`, not `sqlx` | Accepted |
| [0004](0004-local-api.md) | Local `rakitrad` API over a Unix socket | Accepted; socket access superseded by [0009](0009-api-authentication.md) |
| [0005](0005-fuzzing-harness.md) | Fuzzing harness: the libFuzzer licence and the `rakitrad` entry point | Accepted |
| [0006](0006-system-test-vm.md) | System test environment: QEMU VMs from official cloud images | Accepted |
| [0007](0007-audit-retention.md) | `audit_log` retention and backup before migration | Accepted |
| [0008](0008-secret-encryption.md) | Secret encryption: format, master key and rotation | Accepted |
| [0009](0009-api-authentication.md) | Authentication and authorization of the `rakitrad` API | Accepted |
| [0010](0010-native-runtime-systemd.md) | Native runtime on systemd: helper operations, units and file layout | Accepted |
| [0011](0011-deployments-and-releases.md) | Deployments, releases and instances: data, state machine and recovery | Accepted |
| [0012](0012-builds-and-toolchains.md) | Builds and toolchains: where builds run and where toolchains come from | Accepted |
| [0013](0013-rakitra-toml.md) | The `rakitra.toml` schema and the binary type | Accepted |
| [0014](0014-webhooks.md) | GitHub and GitLab webhooks | Accepted |
| [0015](0015-env-file-and-app-logs.md) | Env file at deploy time and app logs | Accepted |
| [0016](0016-cli.md) | The `rakitra` CLI: transport, sessions and output | Accepted |
| [0017](0017-proxy-config.md) | `rakitra-proxy`: route table, `proxy.sock` and HTTP/1.1 forwarding | Accepted |
| [0018](0018-proxy-tls.md) | `rakitra-proxy`: TLS, certificates, HTTP/2, redirect and security headers | Accepted |
| [0019](0019-acme.md) | ACME: client in `rakitrad`, challenges through the proxy and renewal schedule | Accepted |
| [0020](0020-static-sites.md) | Static sites: served by the proxy from a read only copy | Accepted |
| [0021](0021-zero-downtime-deploy.md) | Zero downtime deployment: health check, upstream switch and drain | Accepted |
| [0022](0022-panel-mode.md) | Panel modes: public and private | Accepted |
| [0023](0023-panel-domain-row.md) | The panel domain as a `domains` row without an app | Accepted |
| [0024](0024-host-hardening.md) | Host hardening through the helper: firewall with confirmation | Accepted |
| [0025](0025-setup-wizard.md) | The `rakitra setup` wizard: through rakitrad, not directly to the helper | Accepted |
| [0026](0026-internal-ca-and-join.md) | Internal CA, join tokens and worker revocation | Accepted |
| [0027](0027-agent-channel.md) | Agent channel: ALPN on 443, mTLS terminated in rakitrad | Accepted |
| [0028](0028-agent-role.md) | Agent role and desired state as versioned files | Accepted |
| [0029](0029-worker-secrets.md) | Secrets for workers: sealed to the worker's public key | Accepted |
| [0030](0030-remote-execution.md) | Deploying to a worker: build on the worker, commands from main | Accepted |
| [0031](0031-worker-disk-work.md) | Disk work on a worker through the channel | Accepted |
| [0032](0032-deploy-target.md) | The deploy engine picks the target: the worker makes the build plan | Accepted |
| [0033](0033-upload-to-worker.md) | Source uploads streamed to the worker in chunks | Accepted |
| [0034](0034-worker-proxy.md) | One proxy per server: routes and certificates sent over the channel | Accepted |
| [0035](0035-worker-status-logs.md) | App status and logs on workers read over the channel | Accepted |
| [0036](0036-worker-join-client.md) | Join client on the worker: `rakitra join` | Accepted |
| [0037](0037-agent-unit-installer.md) | Agent unit and `install.sh join` | Accepted |
| [0038](0038-worker-certificate-renewal.md) | Worker certificate renewal over the channel | Accepted |
| [0039](0039-rakitra-run.md) | `rakitra-run`: sandbox launcher for OpenRC | Accepted |
| [0040](0040-openrc-service-manager.md) | OpenRC `ServiceManager`: units, status, logs and builds on Alpine | Accepted |
| [0041](0041-alpine-installer.md) | Alpine installer: OpenRC scripts, master key as a file, host hardening without systemd | Accepted |
| [0042](0042-dns-01.md) | DNS-01: the `DnsProvider` trait, propagation check against authoritative name servers, and provider credentials | Accepted |
| [0043](0043-app-cleanup-server.md) | Cleanup of deleted apps follows the server they ran on | Accepted |
| [0044](0044-acme-consent-from-cli.md) | Turning ACME on from the CLI: the agreement is kept in the database | Accepted |
| [0045](0045-container-runtime.md) | Container runtime: rootless Podman, Dockerfile, Compose and Docker | Accepted |
| [0046](0046-compose.md) | Compose apps: one pod per instance | Accepted |
| [0047](0047-docker.md) | Docker apps: the helper runs the `docker` command | Accepted |
| [0048](0048-server-management-security.md) | Security of Docker, Podman and server management | Accepted |
| [0049](0049-app-connections.md) | Connections between apps and strict rules | Accepted |
| [0050](0050-server-management-operations.md) | Server management: operations, scope and transport | Accepted |
| [0051](0051-server-management-owner-changes.md) | Server management: no Swarm, own secrets, configs and logs | Accepted |
| [0052](0052-server-secrets-and-configs.md) | Server secrets and configs: storage and delivery | Proposed |
| [0053](0053-native-services.md) | Native services of a server | Proposed |
| [0054](0054-web-ui-delivery.md) | Web UI: embedding, serving and private access | Proposed |
| [0055](0055-panel-observability-api.md) | Usage and build logs for the panel | Proposed |
| [0056](0056-browser-terminal.md) | The terminal in the browser | Proposed |
| [0057](0057-terminal-ui.md) | The terminal UI | Proposed |
| [0058](0058-rbac.md) | Roles and project scopes | Accepted |
| [0059](0059-api-tokens.md) | API tokens | Accepted |
| [0060](0060-passkeys.md) | Passkeys | Accepted |
| [0061](0061-required-second-factor.md) | The second factor of owners and admins on a public panel | Accepted |
| [0062](0062-managed-databases.md) | Managed databases | Accepted |
| [0063](0063-backups.md) | Backups and restore | Accepted |
