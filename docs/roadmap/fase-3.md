# Phase 3: work plan and checklist

The detailed steps for [Phase 3 of the roadmap](../10-roadmap.md#phase-3-full-authentication-and-databases). Moved out of [Phase 2](fase-2.md) on 2026-12-27. Released as `v0.4.0` on 2026-12-30. Markers and status are those of the [Phase 2 plan](fase-2.md#how-to-read-this). The owner approved this plan on 2026-12-29.

## M1 · Full authentication

- [x] **1.1** ✅ 🔒 📝 RBAC ([ADR 0058](../adr/0058-rbac.md)): the roles `owner`, `admin`, `developer` and `viewer`, scoped per project or environment, through the existing check points ([authorization](../04-security.md#authorization)). Includes the migration, member management in the CLI, and the new columns of the [authorization matrix](../api/authorization.md).
  - [x] **1.1a** ✅ Migration (`users.role`, `grants`) and the types in `rakitra-db`.
  - [x] **1.1b** ✅ 🔒 Scoped permits in `rakitrad::access`, every service, and the authorization matrix.
  - [x] **1.1c** ✅ 🔒 API for grants, `rakitra member`, and the documents.
- [x] **1.2** ✅ 🔒 📝 API tokens: scoped per project, read or write, with an expiry, stored as hashes. API and CLI.
- [x] **1.3** ✅ 🔒 📝 📦 Passkeys (`webauthn-rs`), as the primary or the second factor. The server side is built here; the browser side arrives with the web pages of 1.5.
- [x] **1.4** ✅ 🔒 📝 A second factor (TOTP or passkey) is required for `owner` and `admin` while the panel is public ([panel modes](../04-security.md#panel-modes-public-and-private), [ADR 0061](../adr/0061-required-second-factor.md)).
- [x] **1.5** ✅ 🔒 Web UI and terminal UI: users and access, API tokens, passkeys.

## M2 · Managed databases and backups

- [x] **2.1** ✅ 🔒 📝 Design ([ADR 0062](../adr/0062-managed-databases.md), [ADR 0063](../adr/0063-backups.md)): engines, containers or native packages, credentials, network access, limits, and backups.
- [x] **2.2** ✅ 🔒 PostgreSQL, native and in a container, attached to an app through an encrypted env var.
- [x] **2.3** ✅ 🔒 MariaDB or MySQL, and Valkey or Redis.
- [x] **2.4** ✅ 🔒 MongoDB (containers only).
- [x] **2.5** ✅ 🔒 📝 📦 Scheduled database backups to S3 compatible storage, encrypted before upload, with retention.
- [x] **2.6** ✅ 🔒 Restore, tested by restoring into an empty database: PostgreSQL (container and native), MariaDB, Valkey and MongoDB, on a Debian VM with a local S3 server.
- [x] **2.7** ✅ 🔒 📝 Scheduled backup of Rakitra's own database ([backup](../08-data.md#backup)) and export of the audit log ([ADR 0007](../adr/0007-audit-retention.md)).
- [x] **2.8** ✅ 🔒 Databases and backups in the web UI and terminal UI. The terminal UI lists, deletes, backs up and restores; creating, attaching, schedules and storage are in the web UI and CLI.
