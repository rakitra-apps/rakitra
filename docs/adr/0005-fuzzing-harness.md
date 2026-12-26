# 0005 · Fuzzing harness: the libFuzzer licence and the `rakitrad` entry point

- **Status**: Accepted
- **Date**: 2026-12-10
- **Proposed by**: project maintainers
- **Approved by**: owner, 2026-12-10. The `fuzzing` feature was approved in the testkit plan; handling the licence was delegated with the condition that there be "no possibility of a problem at all".

## Context

Phase 0 asks for a fuzzing harness ([roadmap](../10-roadmap.md#phase-0-foundations)), and [testing](../dev/testing.md#fuzzing) requires a fuzz target for every parser of untrusted input. Two things were still undecided:

1. **Licence.** `cargo-fuzz` uses `libfuzzer-sys`, which states its licence as `(MIT OR Apache-2.0) AND NCSA`. NCSA is not on the `deny.toml` allow list, and a licence outside the allow list needs an ADR ([coding-standards](../dev/coding-standards.md#dependencies)).
2. **Access to the API router.** The `api_request` target must use the same router, limits and deadlines as the API socket. All of that lives in `pub(crate)` modules of `rakitrad`.

## Options considered

**Licence**
1. **A specific exception for `libfuzzer-sys` 0.4.13, plus a ban for other crates.**
   - Pros: NCSA is allowed only for one crate at one version that has been checked. Other crates using NCSA are still rejected.
   - Cons: a `libfuzzer-sys` upgrade has to be checked again.
2. **NCSA on the global allow list.** Shorter, but any crate could use NCSA without review.
3. **`fuzz/` not checked by `cargo deny`.** Licences and advisories in `fuzz/Cargo.lock` would pass unseen.

**Access to the router**
1. **A `fuzzing` feature that opens `rakitrad::fuzzing` (hidden from documentation), off by default.** What gets fuzzed is the production path itself, through one function.
2. **Move the router into its own library crate.** A larger architecture change for a single test need.
3. **A copy of the router in `fuzz/`.** What would be fuzzed is not the code running in production.

## Decision

**Licence: option 1.**
- In `libfuzzer-sys` 0.4.13, all 55 bundled libFuzzer files have the header `SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception`. LLVM has relicensed its code, and the NCSA label in the metadata is a leftover from before that. Both licences are permissive and compatible with AGPL-3.0.
- `deny.toml` allows NCSA only for `libfuzzer-sys@0.4.13`. In addition, `libfuzzer-sys` is banned for every crate other than `rakitra-fuzz`, so it cannot get into a released binary.
- `just deny` and `just audit` also check `fuzz/`.

**Access to the router: option 1.**
- `rakitrad::fuzzing::answer` serves one connection through `UnixStream::pair()` with the production `connection()`: the same router, size limits, keep alive and deadlines. The only thing skipped is the peer uid check, because both ends belong to the same process.
- `lib.rs` refuses to compile with the `fuzzing` feature without debug assertions. A release build turns debug assertions off, so a release build with this feature fails. Fuzz builds use `cargo fuzz --debug-assertions`.

## Consequences

- Fuzz targets:
  - `ipc_envelope`, `ipc_frame`, `helper_request` (already present);
  - `core_id`, `db_setting_key`, `db_audit_event`, `api_answer`, `api_request` (new).
- CI (job `fuzz`): every pull request builds all targets. A target runs for 5 minutes when the pull request touches what it parses, `fuzz/` or `Cargo.lock`, and for 1 hour every night. GitHub schedules run on the default branch (`main`), so nightly runs only become active after the first release.
- `cargo mutants` runs with `--all-features`, so code behind the `fuzzing` feature is tested too.
- The first fuzzing finding: hyper closed a connection without an answer when the request and the client's EOF were read in one `read` (`half_close` off). API connections now use `half_close(true)`: a client that closes its write side after sending a request still gets an answer. The request (10 seconds) and connection (30 seconds) deadlines still apply.
- Updated documents: [testing](../dev/testing.md#fuzzing), [coding-standards](../dev/coding-standards.md#dependencies), [01-architecture](../01-architecture.md).
