# Phase 1: MVP work plan and checklist

The detailed steps for [Phase 1 of the roadmap](../10-roadmap.md#phase-1-mvp-end-to-end-native-deployment-multi-server). This document is updated every time a step is merged into `develop`, so the current status can always be read here.

**Change of order (2026-12-23):** the basic web UI (formerly M7) moved to [Phase 2](../10-roadmap.md#phase-2-containers-databases-full-authentication-basic-web-ui), so Phase 1 focuses on the CLI and API. Later milestones were renumbered (multi-server M8 to M7, Alpine M9 to M8, DNS-01 M10 to M9). The installer stays M6 and final testing moved from M11 to M10. All references in `docs/` were updated.

**Phase 1 was closed (owner decision, 2026-12-26):** the owner considers Phase 1 finished. The following items were **not done or not yet proven** and are recorded as debt, so their boxes stay empty: 10.1 (distribution matrix in CI), 10.2b (BIND/Knot and OpenRC), and 10.7e (12 hour soak; only 90 minutes so far). `v0.2.0` was released the same day (10.5).

**Final goal** (roadmap criteria): Node apps and static sites can be deployed to the main server and workers on Debian, Ubuntu, and Alpine, on a 1 vCPU / 512 MB VPS, within the RAM budgets. Release `v0.2.0`.

## How to read this

- One step is roughly one PR into `develop`. A large step may be split into several PRs; its number does not change.
- Milestones follow the roadmap order: single server Debian/Ubuntu, then proxy and ACME, multi-server, Alpine/OpenRC, and additional DNS providers. After each milestone the result is already usable on its own.
- Markers:
  - 🔒 sensitive code: needs an independent review in a clean context ([code review](../dev/code-review.md)).
  - 📝 needs an ADR approved by the owner before code is written.
  - 📦 adds a dependency: needs owner approval.
- Status: ✅ done (with PR number), 🔄 in progress, ⬜ not started, ⏸️ waiting for an owner decision.

## Progress summary

| Milestone | Contents | Steps | Status |
|---|---|---|---|
| M0 | Phase 1 preparation | 4 | ✅ 4/4 |
| M1 | Domain, data and crypto | 4 | ✅ 4/4 |
| M2 | Authentication and API | 5 | ✅ 5/5 |
| M3 | Native systemd runtime (single server) | 7 | ✅ 7/7 |
| M4 | CLI | 3 | ✅ 3/3 |
| M5 | `rakitra-proxy` + ACME HTTP-01 | 7 | ✅ 7/7 |
| M6 | Installer and `rakitra setup` (Debian/Ubuntu) | 4 | ✅ 4/4 |
| M7 | Multi-server | 5 | ✅ 5/5 |
| M8 | Alpine/OpenRC + `rakitra-run` | 5 | ✅ 5/5 |
| M9 | DNS-01 | 4 | ✅ |
| M10 | Final testing, security, resilience, benchmarks, documentation, release `v0.2.0` | 34 | Closed with debt (see the note above) |

## M0 · Phase 1 preparation

What must exist before feature code is written, so the following steps can be tested in a real environment.

- [x] **0.1** ✅ This plan is approved by the owner, together with its [decisions](#owner-decisions) (2026-12-10).
- [x] **0.2** ✅ 📝 [ADR 0006](../adr/0006-system-test-vm.md) (accepted, #24): the system test environment: QEMU VMs from official cloud images of Debian 12/13, Ubuntu 22.04/24.04, and Alpine 3.20+, run through `just vm <distro> <test>`. Used for every test that needs systemd or OpenRC, nftables, cgroup v2, Linux users, and root. Images are verified by checksum.
- [x] **0.3** ✅ The system test harness [`tools/vm`](../../tools/vm/README.md) (`rakitra-vm`, #25): boots a VM, installs the musl build binaries, runs the `smoke` scenario, collects logs, and shuts the VM down. Default 1 vCPU / 512 MB. The five tier 1 images are pinned and pass.
- [x] **0.4** ✅ The `just system <image>` gate (PRs that touch the helper, runtime, proxy, installer, or `rakitra-run`) and `just system-all` (every distribution, before a release), recorded in [code review](../dev/code-review.md#1-automated-gates-ci) and [testing](../dev/testing.md#system-tests) (#25).

## M1 · Domain, data and crypto

- [x] **1.1** ✅ The domain model in `rakitra-core`: validated newtypes for project and app names, hostnames (IDNA, no wildcard except with DNS-01), ports (20000 to 29999), release paths, env var names, and memory/CPU sizes. Parsed once at the system boundary, with property tests and fuzz targets.
  - **1.1a** (#26): project, environment, and app names, hostnames, and wildcards ([rules](../06-interfaces.md#name-and-value-rules)). ASCII only: Unicode input is refused with a punycode hint, without an IDNA dependency (owner decision 2026-12-10).
  - **1.1b** (#27): ports, paths inside a release, env var names, memory, and CPU, plus the `core_domain` fuzz target for all types above. Paths also refuse every control character, not only NUL.
- [x] **1.2** ✅ Migration `0002`: `servers`, `projects`, `environments`, `apps`, `domains`. All `STRICT`, with `CHECK` constraints that match the Rust validation. Repositories and a migration test from `0001`. Other tables are created with their code, each with its own migration (owner decision 2026-12-10): `env_vars` in 1.4, `users`/`credentials`/`sessions` in 2.1 and 2.2, `deployments`/`releases` in 3.3, `certificates` in 5.3.
  - **1.2a** (#28): the new ids (`ServerId`, `ProjectId`, `EnvironmentId`, `AppId`, `DomainId`), `ServerName`, migration `0002` ([schema](../08-data.md#workload-migration-0002)), `RESTRICT` deletion, and tests that the SQL `CHECK`s and the Rust types give the same answers.
  - **1.2b** (#29): repositories to create, read, list, and delete, each in one transaction with its audit entry ([repository](../08-data.md#workload-repository)). `DomainHost` (hostname or wildcard) and the conversion of memory and CPU limits from the stored numbers were added to `rakitra-core`.
- [x] **1.3** ✅ 📝 `audit_log` retention and pre-migration backups (deferred from Phase 0, [08-data](../08-data.md#migrations)): deletion only for entries above the age limit, and recorded in the log itself.
  - ADR [0007](../adr/0007-audit-retention.md) accepted (2026-12-10): a 90 day floor in a trigger, history only cut from the start, `--audit-retention-days` (default 365), and the last 3 pre-migration backups kept.
  - **1.3a** (#31): migration `0003` (triggers: 90 day floor, cut from the start, no `REPLACE`), `Database::purge_audit` in batches of 5,000 with an `audit.purge` entry, and rotation of 3 pre-migration backups ([retention](../08-data.md#audit-log-retention-migration-0003)).
  - **1.3b** (#32): `rakitrad --audit-retention-days` (90 to 3650, default 365), retention at startup and every 24 hours, and log warnings for backups that cannot be removed and audit entries dated in the future.
- [x] **1.4** ✅ 🔒 📝 📦 The `rakitra-crypto` crate: XChaCha20-Poly1305 secret encryption with AAD bound to the app and variable name, `SecretString` in every API, zeroize. ADR: where the master key lives and how it is loaded, and key rotation. Includes the `env_vars` table migration, whose ciphertext shape the ADR decides.
  - ADR [0008](../adr/0008-secret-encryption.md) accepted (2026-12-11): XChaCha20-Poly1305 with AAD bound to app and name, HKDF-SHA256 per purpose, the key from a systemd credential (`LoadCredentialEncrypted`), rotation with a key id in the header, and 6 direct RustCrypto/iqlusion dependencies.
  - **1.4a** (#34): the `rakitra-crypto` crate (`MasterKey`, `Keyring` with an active and old keys, `seal_env`/`open_env` format v1, errors without secret contents), failpoints for the random source, HKDF, and encryption, and the `crypto_env` fuzz target.
  - **1.4b** (#36): migration `0004` (`env_vars`: `CHECK`s on the sealed value shape and key id, at most 256 per app, a row cannot move to another app or name, `RESTRICT`), repository set/read/list/delete with an audit without values, the row count per key, and batched `rekey_env` rotation ([env vars](../08-data.md#env-vars-migrations-0004-and-0013)).
  - The [second amendment to ADR 0008](../adr/0008-secret-encryption.md#amendment-14c) (path and file mode rules for keys, refusing to start on a wrong active key, rotation that skips corrupt rows) was applied in 1.4c and approved by the owner (2026-12-11).
  - **1.4c** (#37): `rakitrad --key-dir` (default `$CREDENTIALS_DIRECTORY`), checks on the key directory and file, refusing to start without a key or when a key used by the table is missing, and rotation at startup ([loading the master key](../04-security.md#loading-the-master-key)).

## M2 · Authentication and API

- [x] **2.1** ✅ 🔒 📦 The `rakitra-auth` crate: Argon2id passwords (parameters fitted to 512 MB of RAM), TOTP and recovery codes, constant time comparison, identical failed login responses for existing and missing users. Includes the `users` and `credentials` table migration.
  - Owner decisions (2026-12-11):
    - Argon2id m = 12 MiB, t = 3, p = 1, hashed one at a time;
    - TOTP written in house on top of `hmac` and `sha1` (RustCrypto), not `totp-rs`;
    - the TOTP secret sealed by `rakitra-crypto` with its own HKDF key and the user id as AAD (ADR 0008 amendment in 2.1b);
    - the `argon2` dependency (with the `blake2` and `base64ct` it pulls in; `blake2` is listed directly only for its `zeroize` feature), `sha1`, `hmac`, and `ctutils`, with the `zeroize` feature on `argon2`, `blake2`, `hmac`, and `sha1`.
  - **2.1a** (#39): the `rakitra-auth` crate (passwords of at least 12 characters and at most 1,024 bytes, a versioned 49 byte Argon2id hash, a dummy hash; RFC 6238 TOTP with a ±1 step window and no reuse; 10 recovery codes of 80 bits, SHA-256 hashed), failpoints for the random source, Argon2id, and HMAC, and the `auth_input` fuzz target.
  - Additional owner decision (2026-12-11): passwords are normalized to NFKC (the `unicode-normalization` dependency, which pulls in `tinyvec`).
  - **2.1b** (#40): `UserId`, sealing of the TOTP secret in `rakitra-crypto` (HKDF key `rakitra totp v1`, user id as AAD, 65 bytes; [ADR 0008 amendment](../adr/0008-secret-encryption.md#amendment-21b)), and NFKC normalization for passwords.
  - **2.1c** (#41): `Username`, migration `0005` (`users`, `credentials`: password hash, sealed TOTP secret, recovery code hashes, with `CHECK`s on their shapes), repositories with audit, single use through *compare-and-set* in SQL, and the key check and rotation at startup covering TOTP secrets ([accounts](../08-data.md#accounts-migration-0005)).
  - Owner decision (2026-12-11): a problem with a TOTP secret at startup only raises a warning, and a locked out user is recovered through the root emergency path in 2.4.
  - **2.1d** (#43): `rakitrad::login::sign_in`: identical response and cost for existing and missing users (dummy hash), a second factor of TOTP or recovery code, each usable only once, and the `user.sign_in` audit entry.
- [x] **2.2** ✅ 🔒 Server side sessions: a `__Host-` cookie with `Secure`, `HttpOnly`, `SameSite=Strict`, a CSRF token, idle and absolute timeouts, session list and revocation, and reauthentication (sudo mode) for sensitive actions. Includes the `sessions` table migration.
  - **2.2a** (#44): `SessionToken` in `rakitra-auth` (256 random bits, `rks1_` + hex, a labelled SHA-256 hash, a derived CSRF token compared in constant time), `SessionId` in `rakitra-core`, a failpoint for the random source, and the `auth_input` fuzz target covering session tokens.
  - **2.2b** (#45): migration `0006` (`sessions`: token hash, absolute limit, last use, sudo window, at most 16 per user), a repository with audit, login that opens the session in its transaction, and session revocation when a password changes ([sessions](../08-data.md#sessions-migration-0006)).
  - **2.2c** (#46): `rakitrad::session`: a session from a bearer token or the `__Host-rakitra-session` cookie (not both), a CSRF token for cookie requests that change state, the session `Set-Cookie`, reauthentication for sudo mode, and removal of expired sessions every 24 hours.
- [x] **2.3** ✅ 🔒 Brute force protection: rate limit and progressive lockout per account and per IP, with bounded state. Must be in place before the login endpoint opens in 2.5, because the Argon2id queue in `rakitra-auth` is globally bounded (8 callers) and a login flood could fill it. Besides the per account and per IP limits, a global login limit is needed, so that a flood from many addresses cannot exhaust the queue and an admin password change still works. Reauthentication (`reauth`) checks a password too, so it is limited by the same rules.
  - `rakitrad::throttle`: a delay per username from the 5th wrong attempt (1 second, doubling, at most 15 minutes), per origin from the 10th attempt that did not sign in (IPv4, IPv6 /64, or socket uid; at most 1 hour), and a global token bucket (10 attempts, one more every 500 ms). An attempt is counted on entry and settled with a ticket, so parallel requests cannot get past the delay. The tables are bounded to 1,024 usernames and 4,096 origins. Installed in `sign_in` and `reauth` before Argon2id ([04-security](../04-security.md#authentication-web-ui-and-api)).
- [x] **2.4** ✅ 🔒 📝 Authorization at the service layer (the `owner` role for the MVP, full RBAC in Phase 2) and an audit log for every state changing action. An ADR updating [ADR 0004](../adr/0004-local-api.md): the local socket also requires a login, except for the root emergency path. That path must be able to reset a user's TOTP and recovery codes, because `rakitrad` still starts when a TOTP secret cannot be opened (2.1c).
  - [ADR 0009](../adr/0009-api-authentication.md). The socket for the `rakitra` group (directory `2750` with setgid, socket `0660`), the caller uid as the request origin, `rakitrad::access` (caller, operation, sudo mode, root emergency path), and `create_first_owner` and `reset_second_factor` in the database. The endpoints that use them arrive in 2.5.
- [x] **2.5** ✅ API endpoints: auth, users (first admin), projects, apps, domains, env, audit (deployment endpoints moved to 3.3). Generated OpenAPI, consistent errors, body size limits.
  - **2.5a**: router state (`Database`, `Keyring`, `Throttle`, clock), a JSON body of at most 64 KiB with `deny_unknown_fields` ([ADR 0004 amendment](../adr/0004-local-api.md#amendment-25a)), new error codes with `Retry-After` and `WWW-Authenticate`, and the session endpoints: login (`POST /v1/session`, `bearer` or `cookie` transport), read session, logout, and reauthentication (`POST /v1/session/reauth`). (#49)
  - **2.5b**: your own account: list and revoke your sessions, change password, enroll TOTP (the server creates the secret, which waits in memory until confirmed with a code), remove TOTP, and new recovery codes. Changing a credential needs sudo mode and revokes other sessions. New error codes `conflict` and `422` ([ADR 0004 amendment](../adr/0004-local-api.md#amendment-25b)). (#50)
  - **2.5c**: users: list, create, delete (the last owner stays), reset password, reset the second factor, and revoke all sessions of a user, including the root emergency path without a session and creating the first owner. Sudo operations are checked again when written through the caller's session ([ADR 0004 amendment](../adr/0004-local-api.md#amendment-25c)). (#51)
  - **2.5d**: projects, environments, apps, and servers: list, read, create, and delete (list only for servers). Deleting a project needs sudo mode. `rakitrad` registers the `main` server on first start, and apps run there unless they name another ([ADR 0004 amendment](../adr/0004-local-api.md#amendment-25d)). (#52)
  - **2.5e**: domains and env vars of an app: list, add, read, and delete domains; list env var names, set, delete, and reveal values. Revealing a value needs sudo mode and is recorded in the audit log as `env.reveal` in the same transaction that reads the value ([ADR 0004 amendment](../adr/0004-local-api.md#amendment-25e)). (#53)
  - **2.5f**: a paged audit log (`GET /v1/audit`) and an [authorization matrix](../api/authorization.md) tested for every operation in OpenAPI, so an endpoint without a row fails CI ([ADR 0004 amendment](../adr/0004-local-api.md#amendment-25f)). (#54)
  - Owner decision (2026-12-12): deployment endpoints are done in step 3.3, because the `deployments` table is only created there. Schemathesis is postponed, because installing it adds a Python tool to the toolchain and CI gate.

## M3 · Native systemd runtime (single server)

- [x] **3.1** ✅ 🔒 📝 The helper allowlist grows: create and remove the `rk-<app>` user, write and remove systemd units from a typed spec, start, stop, and restart services, install a `0600` env file, and delete app data. `rakitrad` reads service status itself, because that needs no root. No shell, every argument validated, a fuzz target for every new request ([ADR 0010](../adr/0010-native-runtime-systemd.md)). (#57)
- [x] **3.2** ✅ The `rakitra-runtime` crate: a `RuntimeDriver` trait and a native implementation that calls the helper for root operations and `systemctl show` for status. systemd is controlled through `systemctl` without a shell, and the helper composes units with every hardening directive ([ADR 0010](../adr/0010-native-runtime-systemd.md)). The helper client reads answers with a 150 second deadline. (#58)
- [x] **3.3** ✅ The release layout `/srv/rakitra/apps/<app>/releases/<id>`, an atomically swapped `current` symlink, port allocation, and recovery of half finished deploys when `rakitrad` starts. Includes the `deployments` and `releases` table migration (deploy state machine and port per instance), and the deployment API endpoints with their rows in the [authorization matrix](../api/authorization.md) (moved from 2.5). ([ADR 0011](../adr/0011-deployments-and-releases.md)) (#60, #61, #62)
- [x] **3.4** ✅ 📦 The `rakitra-build` crate: project type detection (static, Node, Go, binary), toolchains per version in `/srv/rakitra/toolchains/` downloaded with checksum verification, a queue of 1 build, a build memory limit. ([ADR 0012](../adr/0012-builds-and-toolchains.md)) (#65, #67, #68, #69, #70)
  - **3.4a**: the `rakitra-build` crate: Go, Node, and static detection; a list of toolchains pinned by SHA-256; downloads through the system `curl`; safe `.tar.gz` extraction (the `tar` and `flate2` dependencies); copying build output into a release directory; the `build_archive` fuzz target ([amendment 3.4a](../adr/0012-builds-and-toolchains.md#amendment-34a)). (#65)
  - **3.4b**: the `run_build` helper request: every build step runs as `rk-<app>` in a `systemd-run` unit with the app sandbox, a 1 GB memory limit, and a 30 minute limit; IPC protocol version 3; the toolchain `PATH` for instances; the `helper_build` fuzz target ([amendment 3.4b](../adr/0012-builds-and-toolchains.md#amendment-34b)). (#67)
  - **3.4c**: the build stage in the deploy engine: the source in `sources/<deployment-id>`, detection, toolchain download, `run_build`, copying build output into a new release, and source cleanup during recovery ([amendment 3.4c](../adr/0012-builds-and-toolchains.md#amendment-34c)). (#68)
  - **App directory isolation**: `/srv/rakitra/apps/<app>` owned by `rakitrad:rk-<app>` and the build directory owned by `rk-<app>:rakitrad`, both `0750` and created by the helper ([isolation amendment](../adr/0012-builds-and-toolchains.md#amendment-build-directory-isolation)). (#69)
  - **3.4d**: `rakitra.toml` (the `toml` dependency, parser only) and the binary type: the source is copied into a release without a build; the `build_config` fuzz target ([ADR 0013](../adr/0013-rakitra-toml.md)). (#70)
- [x] **3.5** ✅ 🔒 Deploy sources: artifact upload (tar, protected against path traversal, symlinks, and zip bombs) and Git (shallow clone with timeout and size limit). (#71, #72, #73, #74, #75, #76)
  - **3.5a**: `.tar.gz` upload through `POST /v1/apps/{id}/deployments` (`application/gzip`, at most 512 MiB, contents 2 GiB / 200,000 entries, 2 concurrent uploads, 15 minutes); queued before it is read (table `receiving_uploads`, migration `0009`); error code `archive_invalid` ([amendment 3.5a](../adr/0011-deployments-and-releases.md#amendment-35a)). (#71)
  - **3.5b**: the `fetch_git` helper request: `git clone --depth=1` as `rk-<app>` through `systemd-run` (https only, without hooks, submodules, or LFS; 512 MB, 10 minutes, 1 GiB / 200,000 entries); the `GitUrl` and `GitBranch` types ([amendment 3.5b](../adr/0011-deployments-and-releases.md#amendment-35b)). (#72)
  - **3.5c**: a Git source per app in the database and API, and a `git` deploy that fetches the repository and builds it. (#73)
  - **3.5d**: HTTPS tokens for private repositories, sealed with their own HKDF key ([ADR 0008 amendment](../adr/0008-secret-encryption.md#amendment-35d)), reaching git through a root `0600` `EnvironmentFile=` on tmpfs, not a unit property; `PUT`/`DELETE /v1/apps/{id}/git/token`, with the token removed when the URL host changes ([amendment 3.5d](../adr/0011-deployments-and-releases.md#amendment-35d)). (#74, #75, #76)
- [x] **3.6** ✅ 🔒 GitHub and GitLab webhooks: constant time HMAC signature verification, a branch filter, and idempotence against redelivery. (#78, #79, #80)
  - **3.6a**: a 256 bit webhook secret sealed with the `rakitra webhook v1` key ([amendment 3.6a](../adr/0008-secret-encryption.md#amendment-36a)), constant time GitHub and GitLab verification in `rakitra-auth`, the `git_webhooks` and `webhook_deliveries` tables (migration `0012`) recording pushes idempotently and merging queued ones ([ADR 0014](../adr/0014-webhooks.md)). (#78)
  - **3.6b**: `POST`/`DELETE /v1/apps/{id}/git/webhook` creates (showing the secret once) and removes a webhook, `has_webhook` in the Git source details; the webhook secret is checked and rotated at startup; delivery ids older than 7 days are removed in the retention pass. (#79)
  - **3.6c**: the receiver endpoint `POST /v1/hooks/{id}/{github|gitlab}` without a session: a body of at most 1 MiB read before anything else, the same `401` for every delivery without a valid signature, JSON only, the `webhook_delivery` fuzz target ([ADR 0014](../adr/0014-webhooks.md#receiving-endpoint)). (#80)
- [x] **3.7** ✅ Encrypted env vars injected through a `root:root 0600` env file read by systemd ([ADR 0010](../adr/0010-native-runtime-systemd.md)); app logs from journald, streamable (SSE). ([ADR 0015](../adr/0015-env-file-and-app-logs.md)) (#81, #82, #83)
  - **3.7a**: a total env var limit of 1 MiB per app (migration `0013`, error code `env_too_large`); the env file with env var values is written on every start, rollback included, through a staging area removed after the helper installs it. (#81)
  - **3.7b**: the `read_logs` helper request (IPC protocol version 4) reads the logs of an app's instance units from `journalctl` line by line, with a `LogCursor`, messages of at most 4 KiB, and answers of at most 48 KiB; matches `_UID` and `RAKITRA_APP` (`LogExtraFields` in the instance unit), at most 2 concurrent reads; the `helper_logs` fuzz target. (#82)
  - **3.7c**: `GET /v1/apps/{id}/logs` and the SSE stream `GET /v1/apps/{id}/logs/stream` (`log` events, `id` = cursor, `Last-Event-ID`, 1 second poll, 15 second keep alive, 1 hour lifetime, at most 4 streams, error code `too_many_log_streams`); the session is read again every round without recording use; the `api_log_request` fuzz target ([ADR 0015](../adr/0015-env-file-and-app-logs.md#log-api)). (#83)

## M4 · CLI

- [x] **4.1** The `rakitra` binary: `rakitra <resource> <action>` structure, table output plus `--json`, exit codes per [06-interfaces](../06-interfaces.md#cli), secrets from stdin or `--from-file`, prompts only on a TTY ([ADR 0016](../adr/0016-cli.md)).
  - **4.1a**: 📝 ADR 0016: transport, bridge, config file, output, exit codes, and `GET /v1/apps`. (#84)
  - **4.1b**: the `rakitra-client` crate (a typed API client: one HTTP/1.1 connection, a 30 second deadline per request, answers of at most 4 MiB) and the `rakitra` binary with the `version` command: `--json` as is, errors as `ErrorBody`, exit codes, server text stripped of control and bidi characters. The prompt without echo moved to 4.2a (first used by `login`), the table formatter to 4.3a (first used by resource lists). (#85)
- [x] **4.2** Transport: the local socket and an SSH tunnel (`ssh <host> rakitra bridge`, without TCP port forwarding). Remote configuration stored with mode `0600`. HTTPS transport to the public panel moved to 5.7 (owner decision 2026-12-16).
  - **4.2a**: the `local` remote, `login`/`logout` with prompts without echo, `--no-input`, a `0600` config file, the `GET /v1/apps` endpoint. (#86, #87)
  - **4.2b**: `rakitra bridge` and `ssh://` remotes.
    - **4.2b-1**: `rakitra bridge` (`std` threads, no async runtime) and measuring the `rakitra` binary size and bridge RSS in `just budget`. (#88)
    - **4.2b-2**: `ssh://` remotes, the remote list in the config file, `remote list|use|remove`, `login <address> [--as <name>]`, the `cli_remote` fuzz target. (#89)
- [x] **4.3** MVP commands: `login`, `app`, `deploy`, `logs`, `rollback`, `env`, `domain`, `server`, `dns`, `panel`. Completed gradually as the milestones that provide the features land: `panel` in 5.7, `server` in 7.1, `dns` in 9.4.
  - **4.3a**: table formatter, `project`, `environment`, `app`, `env`, `git`.
    - **4.3a-1**: table formatter, `project`, `environment`, `app` (list, show, create, delete), delete confirmation, and reauthentication (sudo mode) in the CLI. (#90)
    - **4.3a-2**: `env`, `git`, and `app create --git/--branch`. (#91)
  - **4.3b**: `deploy` (Git, `--archive`, `--dir`), `deployment`, `release`, `rollback`, `logs -f`, `domain`.
    - **4.3b-1**: `deploy` (Git and `--archive`, streaming upload in `rakitra-client`), `deployment`, `release`, `rollback`. (#92)
    - **4.3b-2**: `deploy --dir` (packed while being sent) and `domain` (list, add, delete). (#93)
    - **4.3b-3**: `logs` and `logs -f` (the SSE stream read incrementally in `rakitra-client`, reopened from the last cursor). (#94, #95)
  - **4.3c**: the root emergency path, `user`, `session`, `audit`.
    - **4.3c-1**: `user` (list, create, delete, reset-password, reset-second-factor, revoke-sessions) and the root emergency path through the CLI. (#96)
    - **4.3c-2**: `session` (show, list, revoke) and `audit list`. (#97)

## M5 · `rakitra-proxy` + ACME HTTP-01

- [x] **5.1** ✅ 🔒 📦 The `rakitra-proxy` binary: hyper HTTP/1.1 and WebSocket, host and path prefix routing, configuration from `rakitrad` through `/run/rakitra/proxy/proxy.sock`, a *last known good config* on disk, atomic reload. Budget gate of 15 MB RAM or less. HTTP/2 moved to 5.3 together with TLS ALPN (owner decision 2026-12-17, [ADR 0017](../adr/0017-proxy-config.md)).
  - **5.1a**: 📝 ADR 0017: route table, `proxy.sock` messages, last configuration on disk, route matching, forwarding, and basic limits. (#100)
  - **5.1b**: `rakitra_ipc::proxy` messages and a validated `RouteTable`, the `rakitra-proxy` binary skeleton (socket, UID check, on disk config, status), the `proxy_routes` fuzz target, and proxy RSS in `just budget`. (#100)
  - **5.1c**: HTTP/1.1 forwarding: route matching, hop by hop and `X-Forwarded-*` headers, WebSocket, timeouts, and a simple error page. (#101, #102)
    - **5.1c-1**: route matching, HTTP/1.1 forwarding with a connection pool, headers, timeouts and connection limits, the error page, `--listen`. (#101)
    - **5.1c-2**: WebSocket, and forwarding load in `just budget`. (#102)
  - **5.1d**: the `rakitrad` side: the table built from `domains` and live instances and sent on change, at startup, and periodically; plus `just system`. (#103, #105)
    - **5.1d-1**: the route table sender in `rakitrad`, `--proxy-uid` and `--proxy-socket`, triggers from domains and go live. (#103)
    - **5.1d-2**: a `just system` scenario: deploy an app, add a domain, then a request through the proxy reaching the app. This scenario found a status reading bug on systemd 252 (Debian 12), fixed in #104. (#105)
- [x] **5.2** ✅ 🔒 Protocol protection: request smuggling, ambiguous duplicate headers, header and body size limits, header and body timeouts (slowloris), a DoS resistant hasher. Parser fuzz targets. The h2spec test moved to 5.3 because it only tests HTTP/2 (owner decision 2026-12-19).
  - **5.2a**: heads of exactly 32 KiB in both directions, refusal of ambiguous requests, and headers with underscores dropped ([amendment](../adr/0017-proxy-config.md#amendment-52a)). (#106)
  - **5.2b**: body size limit, minimum upload rate, and per IP connection limit ([amendment](../adr/0017-proxy-config.md#amendment-52b)). (#107)
  - **5.2c**: a set of raw byte smuggling tests and the `proxy_request` fuzz target, which found mixed up responses in hyper ([amendment](../adr/0017-proxy-config.md#amendment-52c)). (#108)
  - **5.2d**: a minimum rate for reading responses ([amendment](../adr/0017-proxy-config.md#amendment-52d)). (#110)
- [x] **5.3** ✅ 🔒 📦 HTTP/2 through ALPN, rustls TLS with SNI and certificate storage; HTTP to HTTPS and www to non-www redirects; default security headers; the h2spec test. Includes the `certificates` table migration. The design is in [ADR 0018](../adr/0018-proxy-tls.md).
  - **5.3a**: 📝 ADR 0018: TLS backend, certificates in the proxy, IPC messages, HTTP/2 limits, redirects, and default headers. (#113)
  - **5.3b**: 📦 TLS in the proxy: `--listen-tls`, certificate selection from SNI, certificate storage, its IPC messages with a fuzz target, and a 6 MiB binary budget. (#114)
  - **5.3c**: 📦 HTTP/2 through ALPN, per stream limits, and `just h2spec`. (#117)
  - **5.3d**: the `rakitrad` side: migration `0014` (`certificates`), sealed private keys, and their sender. (#115)
  - **5.3e**: HTTP to HTTPS and www to non-www redirects and default security headers, with their API and CLI. (#116, #118)
    - **5.3e-1**: `redirect_to` in the API, CLI, database, and route table. (#116)
    - **5.3e-2**: redirects and default headers in the proxy. (#118)
- [x] **5.4** ✅ 🔒 📦 ACME (`instant-acme`): HTTP-01 and TLS-ALPN-01, renewal 30 days before expiry, backoff when rate limited. Tested against Pebble in a VM, not real Let's Encrypt. The host downloads Pebble with a pinned hash and uploads it over SSH, so the VM still has no network and the *ready made image* of ADR 0006 was not built (ADR 0006 amendment).
  - **5.4a** ✅: 📝 [ADR 0019](../adr/0019-acme.md): the client in `rakitrad`, challenge messages, scheduling, backoff, and account. (#120)
  - **5.4b** ✅: 📦 proxy: the `Challenges` message with a fuzz target, HTTP-01 and TLS-ALPN-01 answers, redirect exceptions. (#121)
  - **5.4c** ✅: 📦 `rakitrad`: the `instant-acme` client, account (migration `0016`), orders, and a new binary limit.
    - **5.4c-1** ✅ (#122): storage: a sealed ACME account, migration `0016`, and failed order records.
    - **5.4c-2** ✅ (#123): the `instant-acme` client and order flow (HTTP-01, then TLS-ALPN-01), tested with a fake CA inside the `rakitrad` test process (a fake HTTP client, without network or JWS signatures; checked: the answer is published before the CA looks, and the order and number of validations). Real signatures and the TLS-ALPN-01 digest are only tested against Pebble in 5.4e.
    - **5.4c-3** ✅ (#124): ACME flags and sending challenges to the proxy (`ChallengeRelay`, resent every 30 seconds). The new binary limit is raised in 5.4d, when the scheduler is wired in and the size is measured.
  - **5.4d** ✅: the renewal scheduler, backoff, status in the API and CLI.
  - **5.4d-1** ✅: an order log in the database (migration `0017`) for the 200 orders per 3 hours limit.
  - **5.4d-2** ✅ (#125): the scheduler in `rakitrad` (candidates, order limit, backoff, saving certificates, notifying the proxy); the `rakitrad` binary limit raised to 12 MiB.
  - **5.4d-3** ✅ (#126, #127): the `certificate` object in the API, the `rakitra domain` display, and `rakitra domain renew`.
  - **5.4e** ✅: the `acme` scenario in `just system`: Pebble downloaded on the host with a pinned hash and sent to the VM (without a ready made image, see the [ADR 0006 amendment](../adr/0006-system-test-vm.md#amendment-2026-12-20)). HTTP-01 and, through a second CA whose HTTP-01 port is closed, TLS-ALPN-01 are tested against real Pebble. (#128)
- [x] **5.5** 🔒 📦 Static files served directly from the proxy (precompressed gzip/brotli, no path traversal), error pages. The design is in [ADR 0020](../adr/0020-static-sites.md). Static deploys do not work before this step, so the `rakitrad` and helper sides are included.
  - **5.5a** ✅ (#129): 📝 ADR 0020: copies in `/srv/rakitra/sites`, helper requests, the `sites` table, the `site` upstream, and serving rules.
  - **5.5b** ✅ (#130): 📦 the `site` upstream in IPC and the route table, and the serving core in the proxy (`openat2`, paths, index, MIME) with a path fuzz target.
  - **5.5c** ✅ (#131): 📦 `.br`/`.gz` files, ETag/304, Cache-Control, and the site's own `404.html`.
  - **5.5d**: 📦 split in three:
    - **5.5d-1** ✅ (#132): the `publish_site` and `remove_site` helper requests (a symlink resistant copy), new failure codes, and fuzz seeds.
    - **5.5d-2a** ✅ (#133): `[static] dir` in `rakitra-build`, migration `0018` (`site_releases`, `sites`), and `site_built`, `go_live_site`, and `served_domains` in `rakitra-db`.
    - ✅ **5.5d-2b** (#134): static deploys in `rakitrad` (`publish_site`, go live), and the route table from `sites`.
    - ✅ **5.5d-3**: rollback and retention were already part of 5.5d-2b; the `prune_sites` helper request (IPC protocol 11) and startup recovery that removes orphaned site files, including those of deleted apps (only on the next start).
  - **5.5e** ✅: a `just system` scenario: deploy a site, fetch it through the proxy, test traversal, compression, and 404.
- [x] **5.6** ✅ Zero downtime deploy: a new instance on a new port, health check, the upstream swapped atomically, drain, stop the old one. Instant rollback to the previous release. The design is in [ADR 0021](../adr/0021-zero-downtime-deploy.md).
  - **5.6a** ✅: 📝 ADR 0021 and the ADR 0013 amendment (`[healthcheck]`). (#137)
  - **5.6b** ✅: `[healthcheck]` in `rakitra-build` and its storage per release. (#138)
  - **5.6c** ✅: `rakitrad`: health check, the `switching` state, waiting for the proxy, drain, recovery, and `current` when an app becomes static. (#139)
  - **5.6d** ✅: a `just system` scenario: continuous requests during a deploy without a single failure.
- [x] **5.7** ✅ 🔒 Panel modes: public (the panel domain reaches `rakitrad`, MFA required for owners and admins) and private (refused at the proxy, access through an SSH tunnel). `rakitra panel mode` with reauthentication, a private path check, a 5 minute automatic revert, and an emergency path through the local socket. Includes the CLI HTTPS transport to the public panel (moved from 4.2, [ADR 0016](../adr/0016-cli.md#transport)). The design is in [ADR 0022](../adr/0022-panel-mode.md).
  - **5.7a** ✅: 📝 ADR 0022.
  - **5.7b** ✅: `panel.sock` in `rakitrad`, the client IP from the proxy, and login rules through the public domain.
  - **5.7c** ✅: the `panel` upstream in IPC and the proxy, `rakitra panel domain`.
  - **5.7d** ✅: `rakitra panel mode|status|confirm`, automatic revert, and the emergency path.
  - **5.7e** ✅: CLI over HTTPS.
  - **5.7f** ✅: a `just system` scenario.

## M6 · Installer and `rakitra setup` (Debian/Ubuntu)

- [x] **6.1** ✅ Packaging: systemd units for `rakitrad`, `rakitra-helper` (`TimeoutStopSec=` above 150 seconds, [ADR 0010](../adr/0010-native-runtime-systemd.md#amendment-31)), `rakitra-proxy` (hardened), `tmpfiles.d` for `/run/rakitra`, and system user creation. The release workflow also builds `rakitra-proxy` and `rakitra`.
  - The result is in [`packaging/`](../../packaging/): `systemd/*.service` (hardening per daemon; `rakitra-proxy` only has `CAP_NET_BIND_SERVICE`), `sysusers.d` and `tmpfiles.d` (users, groups, and directories with the modes the daemons check), and `install-files.sh`, which puts the binaries in place, creates the master key once, fills the UIDs into the units, then enables the three services. `install.sh` (6.2) calls it after verification. The release archive now contains `rakitrad`, `rakitra-helper`, `rakitra-proxy`, `rakitra`, and `packaging/`.
  - Hosts with systemd older than 250 (Ubuntu 22.04) have no `systemd-creds`: the key is stored root only and loaded with `LoadCredential=` ([ADR 0008 amendment](../adr/0008-secret-encryption.md#amendment-61-hosts-without-systemd-creds)).
  - The UIDs of `rakitrad` and `rakitra-proxy` are written into the units at install time (the daemons take UIDs, not names). Check: `just packaging` (in the CI `policy` job). A real installation in a VM is tested in 10.2.
- [x] **6.2** ✅ 🔒 `install.sh` (POSIX sh, passes shellcheck): distribution and architecture detection, release download, cosign and SHA-256 verification before installing, fail closed when verification is not possible.
  - [`installer/install.sh`](../../installer/install.sh): `--version`, `--no-start`; only Debian 12/13 and Ubuntu 22.04/24.04 on x86_64 and aarch64 (other distributions are refused with a message). The order: check the host, download the archive, `SHA256SUMS`, and bundle, verify the signature (cosign v3.1.6 downloaded with a pinned SHA-256), match the archive hash, check the paths inside the archive, only then run `packaging/install-files.sh`. Serving through `get.rakitra.app` follows in Phase 5; until then the script is taken from the repository.
  - Offline checks in [`installer/check.sh`](../../installer/check.sh) (`just packaging`): a good release installs; a wrong signature, a mismatched hash, an archive with escaping paths, an unsupported distribution or version, and a missing cosign are all refused before a single file is placed. `join` is refused until M7.
- [x] **6.3** ✅ 🔒 📝 Helper allowlist for hardening: an `inet rakitra` nftables table (default deny, 80/443, and app ports 20000 to 29999 from loopback only in every profile, [ADR 0010](../adr/0010-native-runtime-systemd.md#amendment-31)), SSH hardening, sysctl, a swap file, automatic security updates. ADR: how to change the firewall without cutting the SSH session in use (confirmation and automatic revert), [ADR 0024](../adr/0024-host-hardening.md). The `apply_firewall`, `confirm_firewall`, and `harden` requests; IPC protocol 13; the `rakitra-firewall.service` unit.
- [x] **6.4** ✅ 🔒 📝 `rakitra setup`: a wizard with strict, standard, and custom profiles, the first admin with TOTP, the panel domain, and the panel mode. It can be run again without breaking anything (idempotent) and can run non-interactively.
  - [ADR 0025](../adr/0025-setup-wizard.md): the wizard works through root only `rakitrad` routes (`/v1/host/*`), `PUT /v1/panel/domain` joins the root emergency path, TOTP through a private sign in that is closed right away. Standard prints the `panel mode public` step instead of switching by itself. Without a terminal: `--confirm-firewall` is required and TOTP is skipped. Tested in a VM in 10.2.

## M7 · Multi-server

- [x] **7.1** ✅ 🔒 📝 📦 The Rakitra internal CA, short lived single use join tokens, `rakitra server add/remove`, a keypair created on the worker (CSR), and certificate revocation that takes effect immediately.
  - [ADR 0026](../adr/0026-internal-ca-and-join.md): a 10 year CA with its key sealed by the master key, a single use 15 minute `rjt1_` token (only its hash is stored), a 1 year `clientAuth` certificate, revocation by deleting the row. The `rakitra-pki` crate, migration 0021, `POST /v1/servers`, `DELETE /v1/servers/{id}`, `POST /v1/agent/join`, `rakitra server add/list/remove`. No certificate renewal yet; the CA key is not resealed on master key rotation yet.
- [x] **7.2** ✅ 🔒 📝 Agent connection: from the worker to the main server over mTLS on 443, a versioned persistent channel separate from the panel routes (it keeps working when the panel is private), reconnect with backoff.
  - [ADR 0027](../adr/0027-agent-channel.md): the worker brings ALPN `rakitra-agent/1` to 443, the proxy forwards its raw bytes to `agent.sock`, and mTLS ends in rakitrad (the certificate is matched against the database row and rechecked every 5 seconds). The `rakitra-link` crate (messages, `Backoff`, `connect`); the worker side is run by 7.3.
- [x] **7.3** ✅ 📝 `rakitrad --role agent`: without SQLite and the web UI, desired state stored as a versioned file, apps and the proxy keep running while the main server is down. A RAM budget gate for the agent role.
  - [ADR 0028](../adr/0028-agent-role.md): the state directory `/var/lib/rakitra-agent`, the channel reconnected with backoff, desired state `<version>.json` written atomically and falling back to the previous version when corrupt. `rakitra-budget agent` (15 MiB or less) uses a fake main server. Desired state messages, the systemd unit, and `join` follow in 7.5.
- [x] **7.4** ✅ 🔒 📝 Secrets reencrypted to the public key of the target worker; a worker receives only the secrets of its own apps.
  - [ADR 0029](../adr/0029-worker-secrets.md): the worker creates a separate X25519 key and sends its public part at `join`; the main server seals every env var (ephemeral ECDH, HKDF, XChaCha20-Poly1305, bound to worker, app, and name) only for apps on that worker. Migration 0022; `aws-lc-rs` as a direct dependency. Channel messages and the `join` client follow in 7.5.
- [x] **7.5** Deploy to a worker end to end (`--server`), status, logs, and metrics sent back to the main server, and the `join` installer.
  - [ADR 0030](../adr/0030-remote-execution.md): the deploy engine stays on the main server; its work (builds, units, files) is done by the worker's helper on the main server's orders.
  - [x] **7.5a** 🔒 📝 `Call`/`Reply` on the channel: the main server commands the worker's helper; firewall and hardening are not included.
  - [x] **7.5b** 🔒 📝 Disk work on the worker through the channel (`work`/`worked`, [ADR 0031](../adr/0031-worker-disk-work.md)): copying fetches, builds, and sources into releases, the `current` link, delete, list, and the env file from sealed secrets. Chunked uploads follow in 7.5c.
  - [x] **7.5c** The deploy engine picks a target (`--server`), split up ([ADR 0032](../adr/0032-deploy-target.md)); health checks and proxy routes on the worker:
    - [x] **7.5c-1** 🔒 📝 The plan is made where the source lives: `plan_source` used by the local engine and the agent on a worker; `plan` and `probe` on the channel (protocol 4).
    - [x] **7.5c-2** 🔒 📝 The deploy engine picks a target per app server: the helper through `Fleet::ask`, disk through `Fleet::work`, without changing local apps.
    - [x] **7.5c-3** 🔒 📝 Source uploads streamed to the worker in chunks.
    - [x] **7.5c-4** 🔒 📝 Proxy routes and certificates on the worker, one proxy per server ([ADR 0034](../adr/0034-worker-proxy.md)): tables and certificates limited per server, a `proxy`/`proxied` relay on the channel (protocol 6), a sender per worker, ACME challenges to every worker.
  - [x] **7.5d** 🔒 📝 Status and logs of apps on a worker read through the channel ([ADR 0035](../adr/0035-worker-status-logs.md), protocol 7). Metrics wait for the metrics feature on the main server.
  - [x] **7.5e** The `join` installer, the agent unit, the join client on the worker (creating keys), and certificate renewal, split up:
    - [x] **7.5e-1** 🔒 📝 The join client on the worker: `rakitra join` ([ADR 0036](../adr/0036-worker-join-client.md)).
    - [x] **7.5e-2** 📦 The agent systemd unit, status directory, `install.sh join` ([ADR 0037](../adr/0037-agent-unit-installer.md)).
    - [x] **7.5e-3** 🔒 📝 Worker certificate renewal through the channel ([ADR 0038](../adr/0038-worker-certificate-renewal.md)).

## M8 · Alpine/OpenRC + `rakitra-run`

- [x] **8.1** ✅ 🔒 📝 📦 `rakitra-run`: user switch, `no_new_privs`, dropping capabilities, cgroup v2, mount namespace (read only root, private `/tmp`), Landlock, seccomp. ADR: the crates for Landlock, seccomp, and namespaces (`unsafe` stays only in dependencies).
  ([ADR 0039](../adr/0039-rakitra-run.md)), split up:
  - [x] **8.1a** 📝 The `rakitra-run` skeleton: the spec file (`UnitSpec`) read safely, a pure lockdown plan, `--check`.
  - [x] **8.1b** 🔒 Cgroup v2 (limits written to a test directory), the `rk-<app>` account from `/etc/passwd`, the env file, `no_new_privs`, dropping the bounding set and capabilities, then checking again.
  - [x] **8.1c** 🔒 Mount namespace (read only root, private `/tmp` and `/dev`) and Landlock (file rules and TCP bind, ABI 4, fail closed).
  - [x] **8.1d** 🔒 Seccomp (allowlist, `clone` without namespace flags, `clone3` to `ENOSYS`), `exec` with a clean environment, the `run_inputs` fuzz target. RAM budget: the launcher only lives until `exec`, so RSS measurement joins the 8.3 system suite.
- [x] **8.2** ✅ The OpenRC `ServiceManager` implementation (`supervise-daemon`) and helper allowlist for OpenRC scripts. ([ADR 0040](../adr/0040-openrc-service-manager.md)), split up:
  - [x] **8.2a** 🔒 Refactor `unit.rs` into a `ServiceManager` trait (systemd unchanged), init detection when the helper starts.
  - [x] **8.2b** 🔒 `openrc-run` scripts and specs, a `rc-service`/`rc-update` allowlist, cgroup removal, `--allow-degraded` through a file.
  - [x] **8.2c** 🔒 Status without root and logging to a file (cursor, rotation) on OpenRC.
  - [x] **8.2d** 🔒 Builds on OpenRC: the `rakitra-run --job` job mode, `cgroup.kill` after every step.
- [x] **8.3** 🔒 The same isolation test suite run on systemd and OpenRC (the `isolation` scenario in `tools/vm`, written; run at the end of the phase); features that are not equivalent are recorded in [09-platform-support](../09-platform-support.md#features-that-differ-on-openrc). The web UI moved to Phase 2, so showing them in the UI follows there; the CLI and API already send `restarts` 0 and an empty `priority`.
- [x] **8.4** ✅ 📝 [ADR 0041](../adr/0041-alpine-installer.md) The installer, setup, and automatic security updates for Alpine (`apk`): OpenRC scripts in `packaging/openrc/`, the Alpine branch in `install.sh` and `install-files.sh`, the master key as a file owned by `rakitrad`, and `hardening.rs` for OpenRC (firewall rollback through `start-stop-daemon`, `rc-service sshd reload`, a daily `apk upgrade` through `crond`). Setup sets `rc_cgroup_mode="unified"`: OpenRC mounts a hybrid cgroup by default, while `rakitra-run` needs cgroup v2 at `/sys/fs/cgroup` (a finding of the M0 system tests).
- [x] **8.5** ✅ System tests on Alpine: main server and worker. The `alpine` scenario in `tools/vm` (written; run at the end of the phase) runs the real `install-files.sh` on the OpenRC image: the main services come up and survive the cgroup v2 reboot, with the right directories, keys, and capabilities, then the worker role. **Not covered yet**: `deploy`, `acme`, and `panel` on OpenRC (all three start the daemons through `systemd-run`); porting them to OpenRC scripts is recorded as follow up work in 10.4.

## M9 · DNS-01

- [x] **9.1** 📦 The `rakitra-dns` crate: a `DnsProvider` trait, the ACME DNS-01 flow (including wildcards), propagation checks, encrypted credentials.
- [x] **9.2** 🔒 Universal fallbacks: RFC 2136 (TSIG) and acme-dns. Tested with an UPDATE server inside the test process; there is no VM scenario with a real BIND or Knot yet (debt for 10.4, see [ADR 0042](../adr/0042-dns-01.md)).
- [x] **9.3** Providers: Cloudflare, AWS Route 53, DigitalOcean, Hetzner, Google Cloud DNS, Vultr, Linode/Akamai, deSEC. Contract tests with HTTP recordings written by hand from the API documentation; sandbox accounts are not available (10.4 debt, see [ADR 0042](../adr/0042-dns-01.md)).
- [x] **9.4** `rakitra dns add/list/remove`; credentials are validated through `zones()` before being saved (a token scope that is too narrow only shows up on the first order, see [ADR 0042](../adr/0042-dns-01.md)).

## M10 · Final testing, documentation and release `v0.2.0`

**Owner decision (2026-12-24):** M10 starts with thorough testing before documentation and release. The focus is code and security review with no tolerance (security findings, including 🟢, get fixed), server resilience tests, and benchmarks against competitors. Everything runs on the owner's computer (14 cores, 30 GB RAM, KVM, Docker) with a simulation as close to real conditions as possible: 1 vCPU / 512 MB KVM VMs, a virtual network, and multi-server. Results are stored in the repository for comparison: `docs/benchmark/` and `docs/security/`.

Order: A, B, C, D, E, F, G. Fixes from B and C are finished before E and F, so the comparison numbers are taken from the final code.

### A · Preparation
- [x] **10.0a** Merge M9 into `develop` (done through #179).
- [x] **10.0b** ✅ Lab: one KVM VM per distribution, an isolated virtual network, load tools outside the target VM, cores pinned with `taskset`. Scripts and tool versions are recorded so the results can be reproduced.
- [x] **10.0c** ✅ OOM protection for gates: `systemd-inhibit` and `MemoryMax`, output to the scratchpad.

### B · Code gates (10.4)
- [x] **10.4a** (2026-12-25; round 1: 64 of 2,555 tests failed, since fixed) `cargo test` for the whole workspace and the local gates are green: fmt, clippy, coverage (stable and shipped, exclusions in `coverage-exclusions.toml`), doc, build, packaging, budgets, fuzz builds, `cargo deny`, `cargo audit`, links, design tokens. `just check` was not run as a whole because it contains mutation testing (skipped on the owner's instruction). The `commits` and `changelog` gates can only go green at squash merge (they need `Signed-off-by` and a PR number). The web lint does not apply (there is no `package.json` yet).
- [x] **10.4b** `just long` (29 fuzz targets for 1 hour each without findings, proptest 100 k green), `just fuzz-all`, `just h2spec` (147/147). `just mutants-all` skipped on the owner's instruction (2026-12-25): mutation testing only runs when the owner asks.
- [x] **10.4c** (2026-12-25, done by review subagents over every module; findings in [m10-findings](../security/m10-findings.md)) Self review of the whole Phase 1 diff (the `code-review-guide` skill).
- [x] **10.4d** (2026-12-25) `/code-review high` over the whole diff (2 important findings fixed in `c828800`); the second round over the fix diff was done by review subagents, not by the `/code-review medium` command.
- [x] **10.4e** (finished 2026-12-25, no findings; seccomp/Landlock and part of the proxy not yet read line by line, covered by 10.6) `/security-review` for sensitive code: auth, crypto, IPC, `rakitra-helper`, `rakitra-proxy`, ACME/DNS-01, multi-server mTLS.
- [x] **10.4f** (2026-12-25) Fix 🔴 and 🟡 findings, and 🟢 findings that concern security.

### C · Active security (10.6)
- [x] **10.6a** (2026-12-25) Dependency and supply chain audit: `cargo deny check` and `cargo audit` are clean. The pnpm audit does not apply: the repository has no `package.json` or npm dependencies yet (the web panel has not been built). See the [findings](../security/m10-findings.md).
- [x] **10.6b** Isolation verification in a VM: privilege boundaries, capabilities, seccomp/Landlock, per app setgid, key file permissions. (2026-12-25, Debian 12 VM, `tools/pentest/vm_isolation.sh`; see the [findings](../security/m10-findings.md))
- [x] **10.6c** Proxy and API pentest: `testssl.sh` ([ADR 0018](../adr/0018-proxy-tls.md#consequences)), Autobahn (WebSocket), request smuggling, slowloris, oversized headers and bodies, parser fuzzing. Results in [m10-findings](../security/m10-findings.md), run against a local debug build.
- [x] **10.6d** (2026-12-25) Panel API pentest: login brute force, TOTP bypass, session fixation, CSRF, IDOR (authorization matrix), injection, path traversal; no findings. There is no web UI yet. Results in [m10-findings](../security/m10-findings.md).
- [x] **10.6e** Multi-server attacks: fake or expired join tokens, revoked or forged mTLS certificates, a malicious worker, replay, network partition. (2026-12-25, `tools/lab/multi.sh`, see the [findings](../security/m10-findings.md#multi-server-on-vms-106e-101c))
- [x] **10.6f** Secret leaks in logs, crash dumps, `/proc`, and backups. (2026-12-25, core dumps, `/proc`, journal, database; see the [findings](../security/m10-findings.md))
- [x] **10.6g** Memory safety: zero `unsafe`, Miri or sanitizers where possible; the results are the basis of an honest security claim. AddressSanitizer (Rust and C) found no memory errors; Miri was not run ([m10-findings](../security/m10-findings.md#addresssanitizer-106g)).
- [x] **10.6h** A security report in `docs/security/`: findings, fixes, remaining risks. (2026-12-25, [Phase 1 report](../security/phase-1-report.md))

### D · System and acceptance tests (10.1, 10.2)
- [ ] **10.1** A system test matrix per tier 1 distribution (Debian 12/13, Ubuntu 22.04/24.04, Alpine 3.20+) in CI for PRs into `main` and for releases, x86_64 and aarch64 ([gitflow](../dev/gitflow.md#release)). Includes pinning aarch64 images in `rakitra-vm`. On this computer aarch64 is only possible through QEMU TCG emulation and is recorded as emulation, not real hardware.
- [x] **10.1b** (2026-12-25, passed on debian-12, debian-13, ubuntu-22.04, ubuntu-24.04, alpine-3.25; `deploy`, `acme`, `panel` skipped on OpenRC, see 10.2b) `just system-all` in the local lab. The `alpine` scenario found and fixed three installer defects.
- [x] **10.1c** Multi-server scenario: 1 main server and 2 workers on separate VMs, with network disturbance (latency, packet loss, disconnects). (2026-12-25, `tools/lab/multi.sh`, see the [findings](../security/m10-findings.md#multi-server-on-vms-106e-101c))
- [x] **10.2** (2026-12-26, [results](../benchmark/rakitra-vm.md#acceptance-test-102)) Acceptance test on a 1 vCPU / 512 MB VM: a Node app on the main server and a worker and a static site on the main server on Debian and Ubuntu, a static site on the main server on Alpine; the RAM budgets of every component are met. Coverage was narrowed by owner decision (2026-12-26): Node on Alpine and static sites on workers are Phase 2 debt.
- [ ] **10.2b** Debt: a real BIND/Knot scenario for RFC 2136 ([ADR 0042](../adr/0042-dns-01.md)); porting `deploy`/`acme`/`panel` to OpenRC (8.5).

### E · Resilience and resources (10.7)
Each profile is measured on a 1 vCPU / 512 MB VM, three times. Recorded: CPU, RSS per process, swap, file descriptors, p50/p95/p99 latency, error rate, recovery time.
- [x] **10.7a** (2026-12-26) Idle (hours): RAM and CPU baseline, leaks, wakeups per second. The measured window is 1 hour in a VM ([rakitra-vm](../benchmark/rakitra-vm.md)).
- [x] **10.7b** (2026-12-26) Minimal load: about 100 rps, 10 connections. ([rakitra-vm](../benchmark/rakitra-vm.md))
- [x] **10.7c** (2026-12-26) Medium load: thousands of rps, hundreds of connections, a mix of static and proxying to an app. The simultaneous mix is measured in the soak ([rakitra-vm](../benchmark/rakitra-vm.md)).
- [x] **10.7d** (2026-12-26) Extreme load: saturation to the breaking point, 10k+ connections, 1 GiB bodies, slowloris. No OOM kills or crashes. The single address profile was run only once ([rakitra-vm](../benchmark/rakitra-vm.md)).
- [ ] **10.7e** A 12 hour soak at medium load: leaks and fragmentation. Partial: 90 minutes, with no sign of leaks ([rakitra-vm](../benchmark/rakitra-vm.md)).
- [x] **10.7f** (2026-12-26) Chaos: `kill -9` of each component, full disk, out of RAM, restart during a deploy, reboot. ([rakitra-vm](../benchmark/rakitra-vm.md))
- [x] **10.7g** (2026-12-26) Deploy load: repeated builds, rollback while under load, zero downtime measured with 0 failed requests. A small Go build; Node not yet ([rakitra-vm](../benchmark/rakitra-vm.md)).

### F · Comparative benchmarks (10.8)
- [x] **10.8a** (2026-12-26, Dokploy and Coolify; Coolify cannot be used at 512 MiB, so all three were also measured on a 2 vCPU / 2 GiB VM; [comparison](../benchmark/comparison.md)) Install competitors (Dokploy and Coolify; the final list is set by the owner) on a VM with the same specification, and repeat 10.7a to d exactly.
- [x] **10.8b** (2026-12-26, [how to repeat](../benchmark/comparison.md#how-to-repeat)) A reproducible method: scripts, versions, kernel, commands. Lab limits (one machine sharing CPU between the VM and load tools) are recorded as they are.
- [x] **10.8c** (2026-12-26, [comparison](../benchmark/comparison.md)) Raw results and a summary in `docs/benchmark/`, with a comparison table.

### G · Documentation and release
- [x] **10.3** User documentation in `docs/guides/`: [installation](../guides/installation.md), [first deploy](../guides/first-deploy.md), [troubleshooting](../guides/troubleshooting.md). Commands were matched against the CLI help; the full flow on a new server is proven in 10.2.
- [x] **10.5** Release `v0.2.0` following [gitflow](../dev/gitflow.md#release) (owner approval needed for `release/*` and the tag). (2026-12-26, #184; CI green on the release pull request including aarch64. Mutation testing was time boxed to 8 shards of 30 minutes and only reported: 1,632 of 8,556 mutants reached, 1,331 caught, 7 missed, 9 timed out, 285 unviable.)

## Owner decisions

All recommendations below were approved by the owner on 2026-12-10. Decisions that change the architecture are still recorded as ADRs in the step that uses them.

| # | Topic | Decision |
|---|---|---|
| K1 | System test environment (systemd, OpenRC, nftables, root) | QEMU VMs from official cloud images. Containers are not enough because they share the kernel and init with the host |
| K2 | The 512 MB acceptance test | A 1 vCPU / 512 MB QEMU VM for the routine gate, plus one real VPS of the owner before a release |
| K3 | Hosting `get.rakitra.app` before the Phase 5 site exists | `install.sh` and its signature are published in GitHub Releases; `get.rakitra.app` only needs to redirect there |
| K4 | DNS provider sandbox accounts for contract tests | The main tests use HTTP recordings and local RFC 2136 and acme-dns. Sandbox accounts (tokens stored as GitHub secrets, never in the repository) only for providers the owner has |
| K5 | New Phase 1 dependencies | Proposed per 📦 step through an ADR or PR, not all at once. Expected: `rustls`, `tokio-rustls`, `instant-acme`, `rcgen`, `argon2`, `totp-rs`, `chacha20poly1305`, `secrecy`, `zeroize`, `rust-embed`, `landlock`, `seccompiler`, and `zbus` or none at all |
| K6 | Git on the server | The operating system's `git` binary, run without a shell, with fixed arguments and timeouts. Not `gix`, which adds many dependencies and binary size |
| K7 | Intermediate releases | `v0.2.0-alpha.N` after M6 (installer: a single Debian or Ubuntu server can already be installed and used), so it can be tried on a VPS earlier |
