# 0003 · SQLite access through `rusqlite`, not `sqlx`

- **Status**: Accepted
- **Date**: 2026-12-10
- **Proposed by**: project maintainers
- **Approved by**: owner, 2026-12-10

## Context

[08-data](../08-data.md) originally chose `sqlx` for SQLite, for two reasons: queries checked at compile time (`sqlx::query!`) and migrations through `sqlx migrate`. When `rakitra-db` was started in Phase 0, `sqlx` 0.9.1 with the SQLite feature turned out to bring these problems:

- **Many dependencies.** It pulls in about 105 crates, among them `url`, `idna` and the whole `icu` family for Unicode normalisation. None of that is needed for local SQLite. Each extra crate widens the supply chain attack surface and adds to the size of `rakitrad`, whose RAM budget is at most 25 MB.
- **Conflict with `deny.toml`.** It brings `syn` 3 (through `displaydoc`, `synstructure`, `yoke-derive` and others) and two versions of `hashbrown`, while `serde_derive` still uses `syn` 2. `deny.toml` rejects duplicate versions, so `sqlx` could only be used with many version pins or policy exceptions.
- **An extra tool for checked queries.** `query!` needs `DATABASE_URL` at build time, or offline metadata created with `sqlx-cli` and committed to the repository.

Both options below ship SQLite (C code) through `libsqlite3-sys`. There is no pure Rust SQLite implementation mature enough yet.

## Options considered

1. **`sqlx`, with duplicate version exceptions.**
   - Pros: queries checked at compile time, async API.
   - Cons: about 105 crates, exceptions in `deny.toml`, `sqlx-cli` in CI, a bigger binary.
2. **`rusqlite` (feature `bundled`).**
   - Pros: only 10 crates including SQLite, no duplicate versions, a small synchronous API that fits the single writer design.
   - Cons: no compile time query checks and no built in migrator.

## Decision

Option 2: **`rusqlite`** with bundled SQLite, so its version is locked by `Cargo.lock` instead of depending on the distribution.

`rakitra-db` covers its two shortcomings as follows.

**Instead of compile time query checks:**
- All SQL statements are constants in one module.
- A test *prepares* every constant against the migrated schema, so a wrong table or column name fails in tests.
- Values only enter through parameter binding. SQL is never assembled from input.

**Instead of `sqlx migrate`:**
- A small forward only migrator. The SQL files in `crates/rakitra-db/migrations/` are embedded in the binary.
- The schema version is kept in `PRAGMA user_version`.
- Each migration runs in one transaction.
- The content of released migrations is locked by a checksum test.

**The async API for `rakitrad` remains:**
- One writer thread receives work through a bounded tokio channel.
- Reads use a pool of read only connections in `spawn_blocking`.

## Consequences

- [08-data](../08-data.md) is updated: `sqlx::query!` and `sqlx migrate` are replaced by the rules above. [coding-standards](../dev/coding-standards.md) mentions parameterised queries through `rusqlite`.
- Building `rakitrad` needs a C compiler for the bundled SQLite. This also applies to musl builds, handled when the musl build job for `rakitrad` is created.
- SQLite updates come through `libsqlite3-sys` updates, watched by `cargo audit`. SQLite advisories (CVEs) must also be followed, because not all of them appear as RustSec advisories.
