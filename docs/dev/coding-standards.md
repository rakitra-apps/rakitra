# Coding standards

These rules are **mandatory**. Lints and CI enforce as many of them as possible; the rest are checked in code review. Exceptions only through an ADR approved by the owner.

## General principles

1. **Correct, safe, then small, then fast.** The order cannot be swapped.
2. **Simple and concrete.** Do not build an abstraction before there is a second real case. Traits already set in `docs/` (`RuntimeDriver`, `ServiceManager`, `DnsProvider`, …) are exceptions because the need is clear.
3. **Parse, don't validate.** Outside input (HTTP, IPC, config files, env, CLI arguments, third party API responses) is parsed once at the system boundary into validated types. Code inside only accepts validated types.
4. **Fail clearly.** An error says what failed, its context and, when possible, how to fix it. No silent failures.
5. **No dead code, TODO without an issue or commented out code.** `todo!()`, `unimplemented!()` and `dbg!()` are not allowed on merged branches.
6. **Size**: functions ideally at most 50 lines, files at most 400 lines (excluding tests). Anything larger needs a reason in review.

## Rust

### Toolchain and workspace

- Edition 2024, `resolver = "3"`. The toolchain is pinned in `rust-toolchain.toml`; `rust-version` (MSRV) is declared in the workspace (at least 1.100, so that dependency cooldown is available).
- Dependencies are declared once in `[workspace.dependencies]`; member crates use `dep.workspace = true`.
- `Cargo.lock` is committed; CI always uses `--locked`.
- Release profile: `lto = "fat"`, `codegen-units = 1`, `panic = "abort"` for server binaries, `strip = true` and `overflow-checks = true`, so an overflowing integer stops the process instead of wrapping silently. `opt-level` (`3`, `"s"` or `"z"`) is chosen per binary from an RSS and latency benchmark. A binary that differs from `3` has its own profile (`release-<name>`, inheriting `release`), and the decision is recorded in this table:

  | Binary | Profile | `opt-level` | Reason (static musl build, x86_64) |
  |---|---|---|---|
  | `rakitra-helper` | `release-helper` | `"z"` | Serves rare requests only, so speed does not matter. Compared with `3`: binary 1,058 to 874 KB, idle RSS 1,140 to 904 kB (with `overflow-checks`). Measured 2026-12-10. |
  | `rakitrad` | `release` | `3` | CI musl x86_64 build 2026-12-10: binary 3,385 KiB, idle RSS 3,740 KiB, peak 3,980 KiB. After login (2.5a, 2026-12-12): binary 4,258 KiB. `"s"` gave 2,881 KiB, but Argon2id was about 20% slower (per package `opt-level` overrides do not apply under `lto = "fat"`), so it stays `3` and the binary budget rose to 5 MiB (owner decision). After the deploy engine and `rakitra-runtime` (3.3b, 2026-12-12): binary 5,422 KiB, `"s"` 3,686 KiB; the owner again chose `3` and the budget rose to 6 MiB. After uploads (3.5a, 2026-12-14): binary 6,222 KiB because gzip and tar came in; budget raised to 7 MiB (owner decision). After the ACME client (5.4d, 2026-12-20): binary 11,576 KiB because of `instant-acme`, the platform certificate verifier and `rcgen`; budget raised to 12 MiB (owner decision). End of Phase 1 (2026-12-25): binary 14,401 KiB after workers and DNS-01; `"s"` gave 9,317 KiB. Following the owner's earlier choices it stays `3` and the budget rose to 15 MiB (decided by delegation from the owner). The RSS budget is 25 MiB. |
  | `rakitra-proxy` | not set | not set | To be decided with a latency benchmark. |

### Workspace lints

The minimal configuration in the root `Cargo.toml`:

```toml
[workspace.lints.rust]
unsafe_code = "forbid"
missing_docs = "warn"
unreachable_pub = "warn"
unused_must_use = "deny"
unexpected_cfgs = "deny"

[workspace.lints.clippy]
correctness = { level = "deny", priority = -1 }
suspicious  = { level = "warn", priority = -1 }
style       = { level = "warn", priority = -1 }
complexity  = { level = "warn", priority = -1 }
perf        = { level = "warn", priority = -1 }
pedantic    = { level = "warn", priority = -1 }
# noisy pedantic lints are disabled one by one with a reason, not as a group
unwrap_used = "deny"
expect_used = "warn"            # only for invariants, with a message explaining them
panic = "deny"
todo = "deny"
unimplemented = "deny"
dbg_macro = "deny"
print_stdout = "deny"           # CLI binaries use a dedicated output module
print_stderr = "deny"
indexing_slicing = "deny"       # use .get() or iterators
arithmetic_side_effects = "warn" # deny in parser, auth, crypto, ipc and proxy crates
as_conversions = "warn"         # use From or TryFrom
mem_forget = "deny"
exit = "deny"                   # only main() may choose the exit code
large_futures = "warn"
await_holding_lock = "deny"
```

- CI runs with `CARGO_BUILD_WARNINGS=deny`, so every warning fails.
- Disabling a lint for one item uses `#[expect(lint, reason = "...")]`, **not** `#[allow]`. `#[allow]` without a reason is rejected in review.
- In test modules (`#[cfg(test)]`), `unwrap_used`, `expect_used`, `panic` and `indexing_slicing` may be relaxed through `clippy.toml` (`allow-unwrap-in-tests = true`, and so on).

### Error handling

- Crates in `crates/`: typed errors with `thiserror`, one error enum per domain, specific variants. The error source is kept (`#[source]`).
- Binaries in `bins/`: `anyhow` is allowed in the outermost layer, with `.context()` on every `?` that crosses an I/O boundary.
- Not allowed: `unwrap()` in production code, `expect()` for errors that can happen (I/O, network, input), discarding an error with `let _ =` without a comment giving the reason, `panic!` on user input.
- Error messages are lowercase, without a trailing period, and contain no secrets.
- Errors sent to API clients do not leak internal details (paths, SQL, stacks). Full detail is only in the server log, with the same request ID.

### Types

- IDs are newtypes (`AppId`, `UserId`, `ServerId`), never raw `String` or `Uuid` in internal APIs.
- Values with rules (domain, port, app name, memory size, duration) are newtypes that can only be built through a validating constructor (`TryFrom` or `FromStr`).
- Mutually exclusive states are enums, not several `bool`s.
- `match` on your own enums must be exhaustive, without `_ =>`.
- Structs for config, IPC and API requests: `#[serde(deny_unknown_fields)]` and validation through `#[serde(try_from = "...")]`.
- Arithmetic that can overflow uses `checked_*` or `saturating_*` explicitly.

### Async and concurrency

- Tokio runtime. For small servers: `current_thread`, or multi-thread with few workers, chosen per binary from a benchmark.
- A lock (`Mutex` or `RwLock`) may not be held across `.await`.
- All channels are **bounded**. Unbounded queues are not allowed.
- Every spawned task has an owner (`JoinSet` or `TaskTracker`) and stops through a `CancellationToken` at shutdown.
- CPU heavy work and blocking I/O use `spawn_blocking`.
- Every network and external I/O operation has a **timeout**.
- Futures in `select!` must be cancel safe; otherwise it is documented and handled.

### Security in code

- Secrets are wrapped in `secrecy::SecretString` or `SecretBox`; they are never `Debug`ged, logged or put in error messages.
- Token and hash comparisons are constant time (`ctutils` from RustCrypto).
- No homegrown cryptography. Only RustCrypto, `aws-lc-rs`, `rustls` and crates approved by the owner (through an ADR or step plan). Approved so far:
  - for secrets ([ADR 0008](../adr/0008-secret-encryption.md)): `chacha20poly1305`, `hkdf`, `sha2`, `zeroize`, `secrecy` and `getrandom`, used in `rakitra-crypto`;
  - for login (step 2.1, approved by the owner 2026-12-11): `argon2` (with `blake2` and `base64ct` which it pulls in; `blake2` is listed directly only to enable the `zeroize` feature), `hmac`, `sha1`, `ctutils` and `unicode-normalization` (NFKC for passwords, with `tinyvec` which it pulls in), used in `rakitra-auth`, together with `sha2`, `zeroize`, `secrecy` and `getrandom` from the list above. TOTP is written on top of RustCrypto HMAC-SHA1 following RFC 4226 and 6238 and tested with the test vectors of both;
  - for TLS ([ADR 0018](../adr/0018-proxy-tls.md)): `rustls` with `aws-lc-rs`, `tokio-rustls` and `rustls-webpki` (already pulled in by `rustls`, listed directly to check names in certificates), used in `rakitra-proxy`. `rcgen` only for tests and `rakitra-budget`. `x509-parser` (approved by the owner 2026-12-20) reads the name and key of TLS-ALPN-01 challenge certificates in `rakitra-proxy`: the `acmeIdentifier` extension is *critical* (RFC 8737) and `rustls-webpki` rejects it. Do not replace it with `rustls-webpki` again.
- Random numbers for security come only from the OS CSPRNG (`getrandom` or `OsRng`).
- **No shell.** External processes run with `Command` and separate arguments, absolute paths and a cleaned environment. Interpolating strings into commands is not allowed.
- Paths from input must be normalised and checked to stay within the allowed directory (prevent `..`, symlinks, null bytes). Sensitive file operations use the `openat` and `O_NOFOLLOW` pattern to prevent TOCTOU races.
- Files with secrets are created with mode 0600 from the start (not created and then `chmod`ed).
- SQL only through constants in `rakitra-db/src/sql.rs` with `?N` parameters (`rusqlite`, [ADR 0003](../adr/0003-rusqlite.md)), and every constant is `prepare`d by a test against the migrated schema.
- `rakitra-helper` accepts only the defined request enum, validates every field again and has no network access.

### Logging and observability

- `tracing` with structured fields (`info!(app_id = %id, "deploy started")`), not values interpolated into the message.
- Libraries do not install a subscriber; only binaries do.
- Every request or operation has a span with a request ID.
- An error is logged once, where it is handled, with its source chain.
- Levels: `error` needs action, `warn` is a handled anomaly, `info` is an important lifecycle event, `debug` and `trace` are for diagnosis.

### Memory and performance

- The RAM budget in [02-runtime](../02-runtime.md#resource-budget) is a requirement, not a hope.
- Use `&str` and `&[T]` in parameters, avoid `clone()` to satisfy the borrow checker, allocate with capacity when the size is known.
- Optimise only from a profile or benchmark (`criterion`), and include the results in the pull request.

### Code documentation

- Every public item has a doc comment. The first sentence is at most 15 words, a summary.
- Functions that can fail have an `# Errors` section; those that can panic have `# Panics`.
- Comments explain **why**, not what. They are written in English.

### Structure

- `main.rs` is thin; logic is in `lib.rs` so it can be tested.
- Modules are organised by feature, not by kind (`deploy/`, not `models/` plus `services/`).
- Visibility as small as possible: `pub(crate)` by default.

## Svelte and TypeScript (web, site)

These apply once the web UI and site exist.

- Svelte 5 with runes (`$state`, `$derived`, `$effect`, `$props`). Old stores are not used in new code.
- TypeScript `strict: true`, `noUncheckedIndexedAccess: true`, `exactOptionalPropertyTypes: true`. `any` is not allowed; use `unknown` with narrowing.
- The API client is generated from OpenAPI. Request and response types are not written by hand.
- Data from the API is validated on the way in (schema from OpenAPI), not trusted blindly.
- `{@html}` is not allowed. The only exception is content sanitised by an approved function, with a comment giving the reason.
- No inline script or style that violates the CSP. No `eval` or `new Function`.
- Colour, spacing, typography and radius only through design tokens ([07-web-ui-design](../07-web-ui-design.md#design-token)).
- All UI text goes through the i18n catalogue.
- Tooling: `prettier`, `eslint` (with the svelte plugin and a11y rules), `svelte-check`, `stylelint`. All with zero warnings.
- Package manager: `pnpm` with a committed lockfile and `--frozen-lockfile` in CI. New packages follow the same 7 day cooldown (`minimumReleaseAge`).

## Shell (installer)

- POSIX `sh` (not bash), because it must run on Alpine.
- `set -eu`, all variables quoted, passes `shellcheck` without warnings.
- The installer only downloads, verifies signature and checksum, then hands over to the `rakitra` binary. No complex logic in shell.
- Tested on all tier 1 and 2 distributions.

## Dependencies

Every new dependency is attack surface and memory.

- A pull request that adds a dependency must explain why it is needed, the alternatives considered, its size (number of transitive dependencies), licence and maintenance status.
- `cargo deny` in CI:
  - **licenses**: only those compatible with AGPL-3.0: MIT, Apache-2.0, BSD-2-Clause, BSD-3-Clause, ISC, Zlib, Unicode-3.0, MPL-2.0, CC0-1.0 (OFL-1.1 for fonts). Other licences need an ADR. One exception: NCSA for `libfuzzer-sys` 0.4.13, which may only be used by `fuzz/` ([ADR 0005](../adr/0005-fuzzing-harness.md)).
  - **advisories**: deny vulnerabilities and unmaintained crates.
  - **bans**: reject duplicate versions of large crates; `openssl` is banned (use `rustls`).
  - **sources**: crates.io only; git dependencies are banned.
- A 7 day dependency cooldown (`.cargo/config.toml`: `global-min-publish-age = "7 days"`). Security fixes may explicitly skip the cooldown for one package.
- Default features of a crate are turned off when not needed (`default-features = false`).
- Dependency updates are done on their own branch (`feature/deps-<date>`), not mixed with other changes.
