# 08 · Data (SQLite)

How `rakitrad` stores data: database setup, migrations, tables, and backup. The code is in the `rakitra-db` crate.

## Configuration

SQLite is accessed through `rakitra-db`, which uses `rusqlite` with a bundled SQLite, so the SQLite version is locked by `Cargo.lock` ([ADR 0003](adr/0003-rusqlite.md)).

- The database is `<data>/rakitra.db`. The data directory is created with mode `0700` and files with `0600` from the start, with no moment in which a file is open to other users. WAL and SHM files inherit mode `0600`.
- The data directory path must be absolute, UTF-8 and the real path: it may not pass through a symlink anywhere or contain `..`. The parent is checked before the directory is created, so nothing is created through a symlink. The directory, `rakitra.db` and `rakitra.lock` must belong to the process user, must not be accessible to other users and must be an ordinary directory or file (not a symlink, FIFO or socket). Files are checked with `lstat` before opening, and new files are created with `O_EXCL`, so symlinks are never followed. If any condition fails, the database is not opened and the error names the problem. SQLite also opens with `SQLITE_OPEN_NOFOLLOW` and never creates files itself. The bundled SQLite reads names starting with `file:` as URIs whatever the flags; since all paths are absolute, such names never occur.
- One process per data directory: `rakitra.lock` is locked exclusively (`flock`) until `Database::close` finishes or the last handle is dropped. A second process gets a `Locked` error instead of sharing files.
- Writer: WAL mode, `synchronous=NORMAL`, `foreign_keys=ON`, `secure_delete=ON`, `recursive_triggers=ON`, `busy_timeout` 5 seconds. `secure_delete` overwrites deleted pages in the main file. Old data can still remain in the WAL file until a checkpoint, and in pre-migration backups.
- All connections: `SQLITE_DBCONFIG_DEFENSIVE` (schema and file header cannot be changed through SQL), double-quoted strings rejected (`"x"` is always a column name, so a typo fails at once) and `trusted_schema=OFF`. Reader connections are opened read-only with `query_only=ON`.
- One writer thread receives work over a bounded channel (64 entries). When it is full, callers wait, so memory does not grow without bound. Work runs in order. A write already queued runs even if its caller stops waiting.
- Reads use 4 read-only connections. A semaphore with 4 permits limits running reads, so further reads wait without consuming blocking threads.
- `Database::close` waits for running reads and closes all readers, runs the writes still queued, closes the writer and only then releases `rakitra.lock`. After close, through any clone, reads fail with `Closed` and writes with `WriterStopped`. `rakitrad` calls it on shutdown. Opening a database blocks (file I/O and the pre-migration copy).
- `Database::check` reads the schema version through a read-only connection and compares it with this build's `SCHEMA_VERSION`. This proves the database is still readable and has not been changed by someone else. A different version gives `SchemaChanged`. `GET /v1/health` uses this check ([ADR 0004](adr/0004-local-api.md)).
- Release builds use `panic = "abort"`: a panic in a query stops the process. The behaviour "writer stopped" (`WriterStopped`) and "reader failed" (`ReaderFailed`) after a panic only happens in builds that unwind, such as tests.
- All SQL consists of constants in `crates/rakitra-db/src/sql.rs` with `?N` parameters. Values are passed only by parameter binding, and no SQL is assembled from input strings. A test prepares every constant against the migrated schema, in place of compile-time query checking.
- Errors never contain stored values, only paths, rule names and limits, so they are safe to log.
- The database exists only on the **main** server. Workers keep their desired state in a versioned file, not SQLite.

## Migrations

- Versioned migrations are in `crates/rakitra-db/migrations/` and embedded in the binary. The schema version is stored in `PRAGMA user_version`.
- Migrations are forward-only. Each runs in one transaction together with the `user_version` increase, so a failed migration leaves no change.
- A database from a newer build (a version higher than known) is rejected without changes.
- Before migrating a database that has data, `rakitra-db` makes an automatic backup `<data>/rakitra-v<old version>-<unix ms>.db` (`VACUUM INTO`, mode `0600`). If the backup fails, the migration does not run.
- After a **successful** migration, 3 pre-migration backups are kept: the new one plus the 2 newest others (by the milliseconds in the file name, then by version). The rest are deleted ([ADR 0007](adr/0007-audit-retention.md)). The new backup is never deleted, even if old ones carry a later time because the server clock once ran ahead. If a migration fails, nothing is deleted. Only files named exactly `rakitra-v<number>-<number>.db` that are ordinary files owned by the process user with private mode count (checked with `lstat`, symlinks not followed). Files with such names that do not qualify are left and reported. A failed deletion does not stop the database from opening; all of these are available through `Database::backup_problems`, and `rakitrad` logs each as a warning at startup.
- Tests lock the checksum of every released migration.
- Every migration has a test: schema before, migrate, old data is still valid and readable.
- A released migration **must never be changed**. Corrections are new migrations.

## Core tables (sketch)

| Group | Tables |
|---|---|
| Identity | `users`, `credentials` (password, totp, recovery), `passkeys`, `sessions`, `api_tokens`, `devices`, `vpn_peers` |
| Workload | `projects`, `environments`, `apps`, `deployments`, `releases`, `databases` |
| Network | `domains`, `certificates` (encrypted private key), `dns_providers` |
| Configuration | `env_vars` (encrypted), `git_sources`, `git_tokens` (encrypted), `git_webhooks` (encrypted), `webhook_deliveries`, `settings` (not for secrets: stored as plain text) |
| Infrastructure | `servers`, `backups` |
| Trail | `audit_log` (append-only) |

Tables such as `devices`, `vpn_peers` and `backups` belong to later phases and do not exist yet.

IDs are UUIDv7 (time ordered) wrapped in Rust newtypes (`AppId`, `UserId`, …) so they cannot be mixed up. The ID types are in `rakitra-core`. There is only one text form: 36 lowercase hexadecimal characters with hyphens (`0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e9f`). Uppercase, braces, the `urn:uuid:` prefix, missing hyphens, versions other than 7 and variants other than RFC 9562 are rejected when parsing, so an ID never has two spellings.

All tables are `STRICT`, and length limits are also checked by `CHECK` constraints in bytes (`length(CAST(x AS BLOB))`), the same as the checks in Rust. Tests confirm that both agree, including for multi-byte text.

### Settings and audit log (migration 0001)

- `settings`: key 1 to 128 bytes (`a-z`, `0-9`, `.`, `_`, `-`, starting with a lowercase letter), value at most 64 KiB, and `updated_at` in Unix milliseconds.
- `audit_log`: `seq` (order, `AUTOINCREMENT` so numbers are never reused and paging cursors stay valid), `id` (UUIDv7), `at`, `actor`, `action`, `target` (optional) and `source`. Each text is 1 to 256 bytes without control characters (Cc), line or paragraph separators (U+2028, U+2029) or format characters (Cf, including text direction characters and invisible characters such as U+200B and U+FEFF). The exceptions are ZWJ and ZWNJ (U+200D, U+200C), needed by emoji and some scripts. So one entry cannot forge extra lines, reverse visible text order (*Trojan Source*) or hide invisible characters (`own\u200Ber` looks like `owner`) when shown or exported.
- A trigger rejects every `UPDATE` on `audit_log`. Since migration `0003` ([ADR 0007](adr/0007-audit-retention.md)), an entry may be deleted only if it is at least 90 days old by the database clock **and** is the oldest one left. So history is only cut from the start, never punched in the middle. An `INSERT` with an existing `seq` or `id` is rejected, so `INSERT OR REPLACE` cannot remove an old entry and put a forged one at the same number. Schema statements (`DROP TABLE`, `DROP TRIGGER`, `ALTER TABLE`) are not prevented by triggers; only migrations run them. These triggers protect against bugs and wrong queries, not against a process with direct access to the database file.

### Audit log retention (migration 0003)

- `Database::purge_audit(retention)` deletes entries older than `AuditRetention` (90 to 3,650 days, default 365), oldest first, and stops at the first entry that is still too young. A clock that once went backwards only delays deletion and makes no holes. Age is measured with the database clock, the same expression as the 90 day floor in the trigger, so the two cannot disagree through rounding.
- Each batch holds at most 5,000 entries and is one transaction together with an `audit.purge` entry (actor `rakitrad`, source `retention`, target such as `1234 events, seq 1-1234`). The target carries none of the deleted contents. If that entry cannot be written, the deletion is rolled back. Other writes can run between batches. One call runs at most 1,000 batches (5 million entries); the rest wait for the next call. If nothing needs deleting, nothing is written.
- `rakitrad` runs retention as soon as the API socket is ready, then every 24 hours while running. A start that fails before that purges nothing. The number of deleted entries is logged. A failure is logged as a warning and does not stop `rakitrad`. Batches finished before a failure stay deleted (each with its `audit.purge` entry), and the rest wait for the next run. When `rakitrad` stops, a batch already handed to the writer still completes before the database closes.
- The 90 day floor, the cut-from-the-start rule and the ban on `UPDATE` and `REPLACE` are in triggers, so they apply to any query. The `audit.purge` entry is written by `purge_audit`, not enforced by the database: another `DELETE` that meets both rules, for example from a bug, would still run without a trace. So no other code deletes from `audit_log`, and the test that prepares every SQL constant makes a new `DELETE` visible in review. The actual age limit is set with `rakitrad --audit-retention-days <days>` (90 to 3,650, default 365) in the root-owned service unit, not in the database, so it cannot be changed through the API. A value out of range makes `rakitrad` refuse to start.
- Retention depends on the system clock: a clock that jumps far ahead makes entries count as old sooner. Conversely, one entry written while the clock was far ahead (say year 2099) holds back all deletion behind it until that time, and the log grows. After each retention run, `rakitrad` warns if the oldest entry is dated more than 1 day in the future. Only the oldest entry is checked, because only it holds back deletion. So a future-dated entry in the middle of the log is reported only after everything before it has been deleted, at the latest after one retention period. Deleted entries still exist in pre-migration backups until rotated, and in the WAL file until a checkpoint.

### Workload (migration 0002)

| Table | Columns | Rules |
|---|---|---|
| `servers` | `id`, `name`, `role`, `created_at` | `name` unique. `role` is `main` or `worker`, with at most one `main` (partial unique index). |
| `projects` | `id`, `name`, `created_at` | `name` unique across the installation. |
| `environments` | `id`, `project_id`, `name`, `created_at` | `name` unique per project. |
| `apps` | `id`, `environment_id`, `server_id`, `name`, `memory_bytes`, `cpu_percent`, `created_at`, `runtime`, `image`, `container_port` | `name` unique across the installation, because the app runs as Linux user `rk-<app>` on any server. Memory and CPU limits may be `NULL` (no limit of its own). `runtime` is `native`, `podman` or `docker` and never changes; `image` and `container_port` are set for a container app and `NULL` for a native one (migration `0025`, [amendment 1.2](adr/0045-container-runtime.md#amendment-12)). |
| `domains` | `id`, `app_id` (NULL for the panel domain, [ADR 0023](adr/0023-panel-domain-row.md)), `host`, `wildcard`, `created_at`, `redirect_to` | `host` is the canonical hostname. For a wildcard, `host` is the hostname under `*.` and `wildcard` is 1. The pair `(host, wildcard)` is unique, so one host belongs to only one app. An exact hostname and a wildcard above it may both exist; the exact one wins in routing. `redirect_to` is the target domain id, or NULL ([domain redirect](#domain-redirect-migration-0015)). |

- Every `CHECK` states the same rule as the types in `rakitra-core` ([name and value rules](06-interfaces.md#name-and-value-rules)): canonical UUIDv7 ids, names, hostnames, memory and CPU limits. So the database still rejects wrong values even if the Rust code has a bug. Tests try the same values against both, including with property tests, and confirm the answers match. They run on the hardened writer connection, proving the `CHECK`s run with `trusted_schema=OFF`.
- `length(x) = length(CAST(x AS BLOB))` in a `CHECK` means ASCII without NUL: `length()` counts characters up to the first NUL, while the blob length counts every byte.
- Deletion is always `RESTRICT`: a project with environments, an environment with apps, a server that runs apps and an app with domains (or, since migration `0004`, env vars) cannot be deleted. Nothing is deleted in a cascade.
- On first start, `rakitrad` registers the server it runs on as the `main` server, before opening the socket, if there is no `main` server yet. The registration is recorded in the audit log as `server.add` by `rakitrad` from `start`. Without that row, apps would have no server to run on.
- App ports are stored per instance since migration `0007`.
- The other tables are created together with their code, each with its own migration ([Phase 1 plan](roadmap/fase-1.md#m1--domain-data-and-crypto)).

### Workload repository

`rakitra-db` provides create, read, list and delete for the five tables above.

- Every change is stored in **one transaction** together with its `audit_log` entry. If the audit entry cannot be written, the change is rolled back, so no change goes untraced.
- Every change needs an `Actor`: who acts and through what (`socket`, `ssh`, an IP address). Its text rules are the same as for `audit_log`.
- Recorded actions: `server.add`, `server.remove`, `project.create`, `project.delete`, `environment.create`, `environment.delete`, `app.create`, `app.delete`, `domain.add`, `domain.remove`. The target is `name (id)`, except for domains, where it is the host and the owning app (`*.example.com (web)`), because a host can be 253 characters while a target is limited to 256 bytes. A host too long to fit beside the app name (over about 224 characters) is cut from the left and prefixed with `…`; the app name and the right end of the host, which shows its zone, are always recorded.
- Checks that give errors their meaning run inside the same transaction: missing parent (`NotFound`), name or host taken (`Duplicate`), or row still in use (`InUse`, for example "project still has environments"). There is only one writer, so nothing can change between check and write. `UNIQUE` and foreign keys in the schema remain the last safeguard.
- The `main` server cannot be removed. A `worker` server can be removed only if no app runs on it.
- Every row read is decoded back into `rakitra-core` types. A row that fails, for example because the database file was changed outside Rakitra, is reported as `Corrupt` and not passed on. A domain host must also already be in canonical form, so two rows cannot name the same host.
- Lists (`servers`, `projects`, `environments`, `apps`, `domains`) are ordered by name or host (an exact hostname before the wildcard above it) and are not paged yet. A child list and the check of its parent are read in one snapshot, so a parent that was just deleted is reported as `NotFound`, not as an empty list. The number of rows per installation is expected to be small; paging will be added with the API that needs it.

### Env vars (migrations 0004 and 0013)

Env var values are sealed by `rakitra-crypto` ([ADR 0008](adr/0008-secret-encryption.md)) before they reach the writer, and opened after they leave the reader. So SQLite never holds plaintext, and `rakitra-db` holds no key: each operation takes the caller's `Keyring`.

| Column | Rules |
|---|---|
| `app_id`, `name` | Primary key. `name` follows `EnvVarName`: ASCII letters, digits and `_`, not starting with a digit, 1 to 128 characters, not `PORT` or `RAKITRA_*`. |
| `key_id` | 1 to 4,294,967,295, equal to the key id in the header of `value`. |
| `value` | Sealed value version 1: 45 to 65,581 bytes, starting with `0x01`. |
| `created_at`, `updated_at` | Unix milliseconds. Key rotation does not change `updated_at`. |

- At most 256 env vars per app (`MAX_ENV_VARS_PER_APP`). Checked in Rust (`Full`) and by a trigger. Replacing the value of an existing variable is still allowed when the app is full.
- All env vars of an app together are at most 1 MiB (`MAX_ENV_BYTES_PER_APP`), counted as `name length + value length + 2` per var (`env_bytes`), so the env file always fits in 2 MiB ([ADR 0015](adr/0015-env-file-and-app-logs.md#env-file)). The value length is the sealed length minus 45 bytes, without opening the value. Checked in Rust (`TooLarge`) and by the triggers of migration `0013` on `INSERT` and `UPDATE`. A new name on an app that already has 256 env vars gets `Full` first, even if its value also exceeds this limit. Rows that exceeded the limit before that migration stay; their values may shrink but not grow.
- A row never moves to another app or name (trigger), because its value is bound to both through AAD.
- An app that still has env vars cannot be deleted (`InUse`, and `RESTRICT` in the schema).
- Operations: `set_env_var` (create or replace), `env_var` (open one value), `env_vars` (list by name, without values), `env_values` (all opened values by name in one snapshot, for the deploy env file; fails if even one does not open, and gives `TooLarge` without opening anything if the total exceeds 1 MiB), `delete_env_var`, `env_key_counts` (rows per key), `env_keys_that_fail` (opens up to 3 rows per key, to find a key whose id is right but whose contents are wrong; a key is considered wrong only if none opens) and `rekey_env`.
- `env.set` and `env.delete` are audited with target `NAME (app)`, without the value. `reveal_env_var` opens a value to show a person (`GET /v1/apps/{id}/env/{name}`) and records `env.reveal` with the same target. Checking the actor's sudo mode, reading, opening and writing the audit entry happen in one transaction. That is why the `Keyring` is shared with the writer through `Arc`, and a value that fails to open aborts the transaction. `env_var` opens a value without audit, for `rakitrad`'s own use, for example when injecting env into an app.
- `rekey_env` re-seals with the active key every row still using another key. A batch holds at most 100 rows or about 1 MiB of values, whichever comes first, so large values do not eat into `rakitrad`'s RAM budget. The next batch starts after the last row of the previous one, by `(app_id, name)`, so each batch reads only its own rows. Value lengths are read from the SQLite record header, and contents only for selected rows. Each batch is one transaction with an `env.rekey` entry (for example `100 env vars to key 2`, without names or values).
  - Rows changed or deleted during rotation are not overwritten with old values: a row is written only if its nonce is still the one that was opened. A batch that therefore changed nothing writes no audit entry.
  - One call runs at most 1,000 batches. If rows remain, the result is `complete: false`. An old key may be discarded only once `env_key_counts` no longer names it.
  - Values that cannot be opened (key missing or wrong, or data changed) are skipped and counted in `unopened`. They keep their old key, and other rows are still re-sealed. Rotation stops with an error only if re-sealing or writing fails, and finished batches stay saved.
  - `rakitrad` runs `rekey_env` and then `rekey_totp` once at every start, in the background after the socket is ready, only if some env var or TOTP secret uses a key other than the active one. The audit entries have actor `rakitrad` and source `rotation`. Installing a new key is described in [04-security](04-security.md#loading-the-master-key).
- A row changed outside Rakitra is reported as `Corrupt` (name, key id, or a key id that does not match the header) or `Crypto` (value moved between rows or altered).

### Accounts (migration 0005)

`users` holds accounts. `credentials` holds their credentials in the form written by `rakitra-auth` and `rakitra-crypto`, so no credential is stored as plain text ([04-security](04-security.md#authentication-web-ui-and-api)).

| Table | Columns | Rules |
|---|---|---|
| `users` | `id`, `username` | UUIDv7. Username follows the name rules, 1 to 32 characters, unique. |
| `users` | `role` | `owner` or `member`. What a member may do is in `grants` (migration 0032, [ADR 0058](adr/0058-rbac.md)). |
| `grants` | `user_id`, `project_id`, `environment_id`, `role`, `created_at` | `role` is `viewer`, `developer` or `admin`; `environment_id` is NULL for the whole project. One grant per user and scope. Rows go with their user, project or environment. |
| `api_tokens` | `id`, `user_id`, `project_id`, `name`, `access`, `token_hash`, `created_at`, `expires_at`, `last_used_at` | Migration 0033 ([ADR 0059](adr/0059-api-tokens.md)). `access` is `read` or `write`; `token_hash` is a labelled SHA-256, 32 bytes, unique. `name` is unique per user, at most 32 tokens each. `last_used_at` is kept to the minute. Rows go with their user or project. |
| `credentials` | `user_id`, `kind`, `slot` | Primary key. `kind` is `password`, `totp` or `recovery`. Slot 0 for password and TOTP, 0 to 9 for recovery codes. |
| `credentials` | `value` | Password: version 1 hash, exactly 49 bytes. TOTP: sealed secret format version 1, exactly 65 bytes. Recovery: SHA-256, 32 bytes. |
| `credentials` | `key_id` | TOTP only, equal to the key id in the sealed header, as for `env_vars`. |
| `credentials` | `last_step` | Last accepted TOTP step. Empty before the first code. |
| `passkeys` | `user_id`, `name`, `relying_party`, `credential_id`, `data` | Migration 0034, [ADR 0060](adr/0060-passkeys.md). Public key and signature counter only, no secret. The name is unique per user, the credential id across all users. Deleted with its user. |
| `credentials` | `serial` | TOTP only: a random number regenerated whenever the secret is set, unchanged when rotation re-seals. |

- The shape of each credential kind is enforced by `CHECK`. A row never moves to another user, kind or slot (trigger), because the TOTP secret is bound to the user through AAD.
- Deletion is `RESTRICT`: `delete_user` removes credentials and then the user in one transaction. The last owner cannot be deleted (`InUse`), because without an owner nobody could log in.
- A recovery code cannot occupy two slots (`UNIQUE` index, and `set_recovery_codes` rejects it with `Invalid`), because it could be used twice.
- Operations: `create_user` (with its password), `user`, `user_by_name`, `users`, `delete_user`, `password_hash`, `set_password`, `set_totp`, `remove_totp`, `totp`, `set_recovery_codes` (exactly 10) and `recovery_codes`. Every change is audited (`user.create`, `user.delete`, `user.password`, `user.totp.set`, `user.totp.remove`, `user.recovery.set`) with target `username (id)`, without credentials.
- `sign_in_record` reads a user and password hash in one query for login. `sign_in_with` consumes the login proof (password only, TOTP step or recovery code) and records `user.sign_in` in one transaction.
- Single use is enforced in SQL:
  - `use_totp_step` changes a row only if the step is newer than `last_step` and the secret's `serial` is still the one `totp` read. So a code from a secret replaced midway is not accepted, while a rotation midway does not make a correct code fail. Steps above 63 bits are rejected, not stored;
  - `set_totp` can store the step of the enrolment confirmation code as already used;
  - `use_recovery_code` deletes a row only if slot and hash still match, then records `user.recovery.use`. A user that does not exist gets `false`, the same as the TOTP path.

  Of two logins with the same code, exactly one gets `true`.
- Key rotation covers TOTP secrets. `totp_key_counts`, `totp_keys_that_fail` and `rekey_totp` work like their env var versions: batches of 100 rows with a cursor, audit entry `user.totp.rekey`, and rows that do not open are skipped. `rakitrad` checks and rotates both at startup.

### Sessions (migration 0006)

`sessions` holds login sessions on the server ([04-security](04-security.md#sessions)). One row per session, and revoking a session means deleting its row.

| Column | Rules |
|---|---|
| `id` | UUIDv7 (`SessionId`), to show and revoke sessions. Not secret. |
| `user_id` | Session owner, `RESTRICT`. |
| `token_hash` | Labelled SHA-256 of the session token, exactly 32 bytes, unique. The token itself is never stored. |
| `created_at`, `last_seen_at`, `expires_at` | Unix milliseconds. A session is valid while now is before `expires_at` (absolute limit) and the last use is within the idle limit. |
| `sudo_until` | End of the sudo window, or empty. If present, after the session start and no later than `expires_at`. |
| `source` | Where the login came from, 1 to 256 bytes, as in the audit log. |
| `user_agent` | The client's `User-Agent`, printable ASCII only, 1 to 256 bytes, or empty. Other characters become `?`. |

- Idle and absolute limits are set by `rakitrad` and passed on every call (`SessionTime`). A session past its limit is never returned, even if `purge_sessions` has not yet removed its row.
- `last_seen_at` is written at most once a minute (`TOUCH_EVERY_MS`), so reading with a session does not write on every request. It never goes backwards.
- At most 16 sessions per user (trigger, and a test confirms the number equals `MAX_SESSIONS_PER_USER`). A new login first removes the user's expired sessions. If 16 remain, the least recently used one is removed too, in the login transaction.
- A session row never changes its id, user, token, start, absolute limit, source or `User-Agent` (trigger). Only the last use (forward) and the sudo window may change. Re-authentication replaces the token by deleting the old row and writing a new one, not by changing it.
- Operations:
  - `sign_in_with` takes the login proof, records `user.sign_in` and opens a session in one transaction. If the time does not fit, nothing is written and the proof is not consumed.
  - `reauth_with` takes a login proof for a session that is still valid and belongs to the proven user (another user's session is treated as not existing), records `user.reauth` and opens the sudo window, at most until the session ends. An open window is never shortened. A window end that is not after now is rejected before the proof is used. In the same transaction the session is replaced by one with a new id and token (the caller passes the new token hash). Start, absolute limit, source and `User-Agent` stay. The old token stops working at once, and the new session is returned.
  - `session` (by token hash), `sessions` (a user's valid sessions, most recently used first), `revoke_session` (`session.revoke`), `revoke_sessions` (all but one, `session.revoke_all`), `sign_out` (`user.sign_out`) and `purge_sessions` (removes expired sessions, without audit).
- `set_password`, `set_totp`, `remove_totp` and `set_recovery_codes` revoke all the user's sessions except the one named, and `delete_user` removes all of them, each in the same transaction. So a stolen session does not survive the replacement of the credential that opened it.
- Audit entries use the database clock, like other entries. Times passed by the caller are used only for session columns.

### Deployments, releases and instances (migration 0007)

The design is in [ADR 0011](adr/0011-deployments-and-releases.md).

| Table | Columns | Rules |
|---|---|---|
| `releases` | `id`, `app_id`, `program_kind`, `program`, `created_at`, `live_at` | `program_kind` is `release` or `toolchain`. `program` is a relative path without empty components, `.`, `..` or NUL, at most 1,024 bytes. `live_at` is when the release was last live. |
| `release_args` | `release_id`, `position`, `arg` | Start command arguments, ordered from position 0, at most 64. Each 1 to 4,096 bytes without NUL. |
| `release_health` | `release_id`, `path` | The HTTP health check path of a release ([ADR 0021](adr/0021-zero-downtime-deploy.md)). A release without a row is checked with a TCP connection. Deleted with its release. |
| `deployments` | `id`, `app_id`, `release_id`, `kind`, `state`, `failure`, `actor`, `created_at`, `finished_at` | `kind`: `rollback`, `upload`, `git`. `state`: `queued`, `building`, `starting`, `switching`, `live`, `failed`. Only a `failed` deployment has `failure`, and only a finished one has `finished_at`. `release_id` becomes `NULL` when retention removes the release. |
| `instances` | `port`, `app_id`, `release_id`, `role`, `created_at` | `port` (20000 to 29999) is the key, so one port belongs to one instance. `role` is `live` or `next`, at most one of each per app. |

- One deployment in progress (`building`, `starting`, `switching`) per app is enforced by a partial unique index. At most 10 `queued` deployments per app are enforced by a trigger. Both also apply to queries outside Rust.
- The remaining `ReleasePath` and `CommandArg` rules (Unicode control characters, length per component) cannot be written simply in SQL. Rust checks them when writing and again when reading: a row that fails is reported as `DbError::Corrupt`.
- The queue is taken oldest first. A rollback goes straight to `starting` and may only target a release of that app that was live before. Other kinds name no release. They go to `building`, then `starting` when the build stores its release (`release_built`): the release and its link to the deployment are in one transaction, so no release is stored without a deployment that will run it.
- A new instance gets the lowest free port, chosen in the transaction that creates the instance.
- Going live is one transaction together with the `deployment.live` audit entry. The `next` instance (which must run the deployment's release) becomes `live`, the old `live` instance leaves the table, and the release's `live_at` is set to now, also for rollbacks. Releases that were live are deleted with their arguments, except the 5 most recently live besides those used by instances. Releases referenced by an unfinished deployment are not deleted either.
- A failure is recorded as `deployment.fail`. The `next` instance leaves the table, and a release made for that deployment and never live is deleted too. A rollback's release is not deleted, because it has been live.
- An app with an unfinished deployment cannot be deleted. When an app is deleted, its instances, deployments, releases and arguments are deleted in the same transaction, explicitly and not by cascade. The audit log keeps the trail.

### Cleanup of deleted apps (migration 0008)

- `app_cleanups` (`name`, `deleted_at`, and `server_id` since migration 0024, [ADR 0043](adr/0043-app-cleanup-server.md)) holds the names of apps deleted from the database whose units, data, user and directories on the server the deploy engine has not yet removed. The row is written in the transaction that deletes the app and removed (`app.cleanup`) once everything is gone.
- While a name is in the table, `create_app` rejects it as already taken.
- `cleanup_ports` (`port`, `name`) holds the instance ports of that app. These ports are not given to new instances until cleanup finishes, because an old unit may still be using them.

### Uploads being received (migration 0009)

- `receiving_uploads` (`deployment_id`) holds queued uploads whose archive has not been fully received ([amendment 3.5a](adr/0011-deployments-and-releases.md#amendment-35a)). The deploy engine does not take such a deployment from the queue.
- A trigger accepts only `queued` `upload` deployments and rejects state changes of a deployment still recorded here. The row is removed when the source is complete, in the transaction that fails the upload, or when `rakitrad` starts (all that remain are failed as `interrupted`).

### Git sources (migration 0010)

- `git_sources` (`app_id`, `url`, `branch`, `created_at`, `updated_at`) holds the repository fetched by an app's `git` deployments ([amendment 3.5c](adr/0011-deployments-and-releases.md#amendment-35c)). One app has at most one source.
- The URL is always `https://` without user, password, query or fragment, so it never carries a token. Private repository tokens are stored separately and sealed (migration 0011 below).
- The row is deleted with its app. A `git` deployment can only be queued while the row exists.

### Git tokens (migration 0011)

- `git_tokens` (`app_id`, `username`, `sealed`, `key_id`, `created_at`, `updated_at`) holds HTTPS tokens for private repositories ([amendment 3.5d](adr/0011-deployments-and-releases.md#amendment-35d)). One Git source has at most one token. `app_id` references `git_sources` with `RESTRICT`.
- Tokens are stored only sealed with the key `rakitra git-token v1`, with the app id in the AAD ([ADR 0008, amendment 3.5d](adr/0008-secret-encryption.md#amendment-35d)). A token moved to another app's row cannot be opened. A CHECK holds its shape: 46 to 1,069 bytes, starting with `0x01`, `key_id` equal to the header. `username` is not secret and is stored as it is, following the `GitUsername` rules.
- Operations:
  - `set_git_token` creates or replaces a token. For an app without a Git source the result is `NotFound` (`git source`). The caller names the URL the token is given for. If the stored source already points to another origin, the result is `GitOriginChanged`, and if the stored URL can no longer be read, `Corrupt`. In both cases nothing is written.
  - `delete_git_token` removes a token, or `NotFound` (`git token`).
  - `git_source` reports `token_username` (`None` without a token), never reading the token.
  - `git_fetch` reads source and token in one snapshot, then opens the token for fetching. A token that does not open gives `Crypto`.
- The audit log records `git_source.token_set` and `git_source.token_delete` with target `app (id)`, without the token.
- A `set_git_source` that changes the URL origin (hostname or port, with port 443 equal to no port) deletes the token in the same transaction and records `git_source.token_delete` before `git_source.set`. A stored URL that can no longer be read counts as another origin. Deleting the Git source or its app deletes the token too, without a separate audit entry.
- Key rotation covers Git tokens. `git_token_key_counts`, `git_token_keys_that_fail` and `rekey_git_tokens` work like the TOTP versions: batches of 100 rows with a cursor, audit entry `git_source.token.rekey` (for example `2 Git tokens to key 2`), rows that do not open skipped. Rotation does not change `updated_at`.

### Git webhooks (migration 0012)

- `git_webhooks` (`app_id`, `sealed`, `key_id`, `created_at`) holds an app's GitHub or GitLab webhook secret ([ADR 0014](adr/0014-webhooks.md)). One Git source has at most one webhook. `app_id` references `git_sources` with `RESTRICT`.
- The secret is stored only sealed with the key `rakitra webhook v1`, with the app id in the AAD ([ADR 0008, amendment 3.6a](adr/0008-secret-encryption.md#amendment-36a)). A CHECK holds its shape: exactly 77 bytes, starting with `0x01`, `key_id` equal to the header.
- `webhook_deliveries` (`app_id`, `provider`, `delivery`, `received_at`, `WITHOUT ROWID`) records ids of deliveries already received, with primary key (`app_id`, `provider`, `delivery`). `provider` is `github` or `gitlab`; `delivery` is 1 to 64 ASCII alphanumerics and `-`.
- Operations:
  - `set_git_webhook` creates or replaces the secret (audit `git_source.webhook_set`). Without a Git source, `NotFound` (`git source`).
  - `delete_git_webhook` removes it (audit `git_source.webhook_delete`), or `NotFound` (`git webhook`).
  - `git_source` reports `has_webhook` without reading the secret.
  - `git_webhook` reads the branch and opens the secret in one snapshot. An app without a webhook gives `None`; a secret that does not open gives `Crypto`.
  - `record_webhook_push` records a push in one transaction: a known id changes nothing; if the app's last queued deployment is a Git deployment, the push is merged into it (audit `deployment.coalesce`); otherwise a new Git deployment is queued (audit `deployment.create`). A full queue gives `Full` without recording the id. An actor in sudo mode is rejected (`Invalid`).
  - `purge_webhook_deliveries` removes ids older than 7 days, 5,000 rows per batch. `rakitrad` calls it in every retention round (at start and every 24 hours).
- A `set_git_source` that changes the URL (another repository, even on the same server) deletes the webhook in the same transaction and records `git_source.webhook_delete` (after `git_source.token_delete` if there is a token) before `git_source.set`. Deleting the Git source or app deletes the webhook and delivery ids too, without separate audit entries.
- Key rotation covers webhook secrets: `git_webhook_key_counts`, `git_webhook_keys_that_fail` and `rekey_git_webhooks` work like the Git token versions, with audit entry `git_source.webhook.rekey` (for example `2 webhook secrets to key 2`).

### DNS providers (migration 0023)

- `dns_providers` (`id`, `name`, `kind`, `config`, `sealed`, `key_id`, `created_at`) holds DNS-01 providers ([ADR 0042](adr/0042-dns-01.md)). `name` is unique (slug ≤ 63), `kind` a slug ≤ 32, `config` a JSON object ≤ 2,048 bytes without secrets. At most 32 providers.
- Credentials are stored only sealed ([ADR 0008, amendment 9.1](adr/0008-secret-encryption.md#amendment-91-dns-provider-credentials)); a CHECK holds the shape (46 to 4,141 bytes, `key_id` equal to the header).
- Operations: `add_dns_provider` (audit `dns_provider.add`; a duplicate name gives `Duplicate`, a full table `Full`), `dns_providers` (without credentials), `open_dns_providers`, `remove_dns_provider` (audit `dns_provider.remove`) and rotation (`dns_provider.rekey`).

### Server secrets and configs (migration 0030)

- `server_items` (`id`, `server_id`, `kind`, `name`, `sealed`, `key_id`, `updated_at`) holds Rakitra's own secrets and configs ([ADR 0052](adr/0052-server-secrets-and-configs.md)). `id` is `<server>/<kind>/<name>` and is in the AAD of the sealed value, so a value moved to another row does not open. At most 128 of each kind per server; removing the server removes them.
- Operations: `set_server_item` (audit `server.secret.set` or `server.config.set`), `server_items` (without values), `server_item`, `remove_server_item` (audit `.remove`) and rotation (`server_item.rekey`).

### Containers that use them (migration 0031)

- `server_container_items` (`server_id`, `engine`, `container`, `container_id`, `pod`, `kind`, `name`, `restarts`, `stopped`) records which container reads which secrets and configs, with names only. The files are in memory, so this is what puts them back after a reboot. Removing the server removes the rows.
- Operations: `record_container_items` (replaces the rows of one container), `container_items`, `forget_container_items` and `set_container_stopped`. They are bookkeeping and not audited. `remove_server_item` answers `InUse` while a row names the item.

### Managed databases (migration 0035)

- `databases` holds each database of an environment: name (unique in the installation), engine, runtime, loopback port (31000 to 31999 for a container, none for a native one), image digest, memory limit, whether it has started, and its sealed password ([ADR 0062](adr/0062-managed-databases.md)).
- `database_apps` holds which app reads which database through which env var. A database with rows here cannot be deleted; deleting an app removes its rows.
- Attaching writes the connection, the env var and the row in one transaction.

### Certificates (migration 0014)

- `certificates` (`domain_id`, `certificate_id`, `chain`, `sealed`, `key_id`, `not_before`, `not_after`, `created_at`) holds each domain's TLS certificate ([ADR 0018](adr/0018-proxy-tls.md)). One domain has at most one certificate. A replacement takes the same row with a new `certificate_id`. It is filled by the ACME client (5.4).
- `chain` is a PEM chain of 1 to 65,536 bytes and is not secret. `not_before` and `not_after` are its validity. The database does not check the PEM contents; the proxy checks them before using a certificate.
- The private key is stored only sealed with the key `rakitra certificate-key v1`, with the domain id in the AAD ([ADR 0008, amendment 5.3d](adr/0008-secret-encryption.md#amendment-53d)). A CHECK holds its shape: 46 to 16,429 bytes, starting with `0x01`, `key_id` equal to the header.
- Operations:
  - `set_certificate` creates or replaces a domain's certificate (audit `certificate.set`, with host and app as target). A missing domain gives `NotFound`. Whoever calls it must also notify the sender to the proxy, as for domain changes. It also ends the domain's failed attempt (the `certificate_attempts` row) in the same transaction.
  - `certificates` lists the host and id of each certificate, including expired ones, without reading private keys.
  - `certificate_key` reads the chain and opens the private key of one certificate. A replaced or removed certificate gives `None`; a private key that does not open gives `Crypto`.
- Deleting a domain deletes its certificate in the same transaction, without a separate audit entry.
- Key rotation covers certificate private keys: `certificate_key_counts`, `certificate_keys_that_fail` and `rekey_certificates` work like the Git token versions, with audit entry `certificate.rekey`.

### ACME (migration 0016)

- `acme_accounts` (`directory`, `sealed`, `key_id`, `created_at`) holds one ACME account per CA directory URL ([ADR 0019](adr/0019-acme.md)). `directory` is a printable ASCII `https://` URL of at most 200 bytes (also the audit target). The account credentials (the ACME client JSON, including the account key) are stored only sealed with the key `rakitra acme-account v1`, with the directory URL in the AAD; credentials moved to another directory do not open. A CHECK holds the shape as for `certificates`.
- `certificate_attempts` (`domain_id`, `failures`, `next_attempt`, `last_error`, `updated_at`) keeps what is left of failed orders: consecutive failures, when the next attempt may start (stored as it is; the scheduler enforces the bounds, ADR 0019) and the last message (at most 512 bytes, cut at a character boundary). The row disappears with its domain.
- Operations:
  - `set_acme_account` replaces the account of a directory (audit `acme.account.set`, directory as target); `acme_account` opens it, `Crypto` if it does not open. `rakitrad` creates a new account if the old one does not open, so accounts are not rotated and key usage reports do not count them: a key dropped while an account is still sealed with it makes `rakitrad` register a new account at the CA (contact and external account binding are lost; no other data is affected).
  - `record_certificate_failure`, `certificate_attempt` and `clear_certificate_attempt` are the client's own bookkeeping, without audit entries.
  - `acme_candidates` lists exact hostnames (no wildcards) that need an order: without a certificate or with one ending inside the renewal window, and whose next attempt time has passed. Those without a certificate come first, then those closest to expiry.

### Static sites (migration 0018)

The design is in [ADR 0020](adr/0020-static-sites.md).

- `site_releases` (`release_id`, `dir`) marks releases that are a folder for the proxy. `release_id` references `releases` with `ON DELETE CASCADE`. `dir` is the served source folder (NULL: the source root), with the same path `CHECK` as `releases.program`. The `releases` row holds program `index.html` without arguments.
- `sites` (`app_id`, `release_id`, `switched_at`) takes the place of the `live` instance for static apps. A `RESTRICT` foreign key to `site_releases` prevents deleting a release being served. An app has either a `sites` row or a `live` instance, never both: `go_live` removes the `sites` row, and `go_live_site` removes the `live` instance.
- `site_built` stores a static release and moves the deployment from `building` to `starting`. `go_live_site` from `starting` swaps the `live` instance for `sites`, marks the deployment `live` and runs retention in one transaction. Its result names the replaced instance and the pruned releases.
- `served_domains` includes `site` (the release served by the domain's app) beside `live`. `app_site` and `site_dir` read both.
- Deleting an app removes its `sites` row first.

### ACME order log (migration 0017)

- `acme_orders` (`started_at`) records when each ACME order started, for the limit of 200 new orders per 3 hours across `rakitrad` ([ADR 0019](adr/0019-acme.md)). No key and no audit entry: it is the server's own bookkeeping.
- `record_acme_order` records a new order and, in the same transaction, forgets those older than the given window, so the table does not grow. `acme_orders_since` counts orders started at or after a time.

### Domain redirect (migration 0015)

- `domains.redirect_to` points to the domain visitors are sent to ([ADR 0018](adr/0018-proxy-tls.md#redirects)). NULL means the domain is served by its app; all domains that existed before this migration are NULL.
- `add_redirect` adds a domain with its target. The source may be a wildcard. The target must be an exact hostname already owned by the same app, without its own `redirect_to`; otherwise `Invalid`, without an audit entry. Check and write happen in the same transaction.
- The target is set only when the domain is added. To change it, delete the domain and add it again.
- A foreign key `ON DELETE RESTRICT` prevents deleting a domain that is still a target: `remove_domain` gives `InUse`. A CHECK rejects a domain pointing to itself.

## Backup

Managed databases are backed up to S3 compatible storage ([ADR 0063](adr/0063-backups.md)). Migration 0036 holds `backup_target` (the one storage, its secret sealed), `backup_schedules` (by database id, or `rakitra`) and `backups`. A backup's row outlives its database. The 20 newest records of failed backups are kept per database.

- `Database::backup` accepts only absolute UTF-8 paths, creates the new destination file with mode `0600` (an existing file is never overwritten) and removes it if copying fails. Other writes wait while it copies.
- A managed database is restored with `rakitra backup restore` ([ADR 0063](adr/0063-backups.md)). PostgreSQL keeps its old content when the restore fails; MariaDB, MongoDB and Valkey may be left partly restored, so run it again.
- Rakitra's own database is backed up on request or on a schedule (`rakitra backup run --rakitra`), as a `VACUUM INTO` copy, encrypted, under `_rakitra/` in the storage.
- Restore is tested in CI: back up, delete, restore, identical contents.
- `audit_log` cannot be changed through the API; deletion happens only through the retention policy, which is recorded in the log itself.

### Restoring Rakitra's own database

It is restored by hand, with `rakitrad` stopped. You need the backup file and a copy of the master key that sealed it.

1. Download the object `<prefix>/_rakitra/<id>.rkbk` with the storage's own tool.
2. As root, put the key copy in a directory of its own as `master-1.key` (the number is the key's id), directory mode `0700`, file mode `0400`.
3. Open the backup: `rakitrad open-backup --key-dir /root/rakitra-keys <id>.rkbk rakitra.db`. The output file must not exist yet.
4. `systemctl stop rakitrad`, then move `rakitra.db`, `rakitra.db-wal` and `rakitra.db-shm` out of `/var/lib/rakitra`.
5. `install -o rakitrad -g rakitrad -m 0600 rakitra.db /var/lib/rakitra/rakitra.db`, then `systemctl start rakitrad`.
6. Delete the unencrypted copy and the key directory.

Apps, domains and settings come back as they were when the backup was made. The data of managed databases is not in this file; restore it from their own backups.

