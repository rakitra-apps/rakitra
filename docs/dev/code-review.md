# Code review

Every change, however small, passes three layers: **automated gates, self review, then the owner's approval**. Code in sensitive areas gets one more layer: independent review.

## Order of work

The full gates and reviews are the most expensive steps. Since 2026-12-23 (owner decision) they are **not run per task or per pull request**, but once at the **end of a phase**, to keep development fast and cheap.

1. **While working** (every task and pull request within a phase): write tests together with the code, but **do not run them**. Only `cargo fmt` and `cargo check -p <crate>` (compilation) for changed packages. No tests, `just check`, `just quick`, `just fuzz-all`, `cargo mutants`, coverage or review per task. Merging into `develop` does not wait for the full gates.
2. **End of the phase**, before the release: run everything once on `develop` (or the release branch): all tests, a self review of the whole phase diff, an independent review of all sensitive code, then `just check`, `just long`, `just mutants-all`, `just system-all` and `just h2spec`. All 🔴 and 🟡 findings are fixed together in one round.
3. **Re-review** covers only the diff of those fixes, at most two rounds. If the second round still finds a 🔴, work stops and is reported to the owner.
4. **If a gate fails**: fix it, repeat only the failed gate (for example `just coverage` or `just mutants`) until it passes, then `just check` once more on the last commit.
5. **The owner may ask for gates earlier** for a particular task (for example risky sensitive code). Without that request, do not run them.

Accepted consequence: bugs and regressions may wait until the end of the phase, and their fixes pile up in one round. Tests written with the code are still required and must be meaningful; only running them is deferred, so a wrong or failing test is found at the end of the phase.

## 1. Automated gates (CI)

A release and a pull request into `main` cannot be merged if any of these fails. For pull requests into `develop` these gates are deferred to the end of the phase and run locally with `just check`; GitHub CI runs them only for pull requests into `main` ([why](gitflow.md#ci-only-for-main)).

| Gate | Command or tool |
|---|---|
| Format | `cargo fmt --check`, `prettier --check` |
| Lint | `cargo clippy --workspace --all-targets --all-features` (warnings fail), `eslint`, `svelte-check`, `stylelint`, `shellcheck` |
| Build | all binaries for x86_64 and aarch64 musl, static and runnable (`just build <arch>`) |
| Test | every relevant layer in [testing](testing.md#test-layers), also on aarch64 |
| Coverage | at least 95% (per crate and total) |
| Mutation | no surviving mutant in changed code |
| Dependencies | `cargo deny check`, `cargo audit`, pnpm audit |
| Resource budget | RSS and binary size within limits |
| HTTP/2 | `just h2spec` for pull requests touching `rakitra-proxy`: h2spec strict mode against the release binary. Outside `just check` because it downloads h2spec (version and SHA-256 are pinned) |
| System tests | `just system <image>` for pull requests touching `rakitra-helper`, the runtime, the proxy, the installer or `rakitra-run`, on the affected distributions ([system tests](testing.md#system-tests)). Outside `just check` because it needs KVM and distribution images |
| Changelog | `CHANGELOG.md` follows the [policy](changelog.md), with an entry if users need to know |
| Documentation | `cargo doc` without warnings, links in `docs/` valid |
| Commit | Conventional Commits, `Signed-off-by` present; the title of a pull request into `develop` including ` (#N)` passes the subject rules (`cargo xtask title`) |

The web lint tools apply once the web UI exists.

CI ([`.github/workflows/ci.yml`](../../.github/workflows/ci.yml)) runs these gates with the same `just` recipes as locally, so the two cannot differ. Mutation testing in a pull request covers only changed code; the whole workspace is tested before every release (`just mutants-all`). In CI, musl builds and tests run on x86_64 and aarch64 runners (GitHub's real ARM), so the binaries of both architectures are run, not only compiled. Resource budgets are measured on the x86_64 musl build.

Locally, all gates run with `just check` ([justfile](../../justfile)), once at the end of a phase ([order of work](#order-of-work)). Each gate can also be run alone, for example `just coverage` or `just mutants`. Checks not available as ready made tools (per crate coverage, commit format, changelog content, documentation links) are in the `xtask` crate and run with `cargo xtask <command>`.

Required tools: [`just`](https://github.com/casey/just), `cargo-llvm-cov`, `cargo-mutants`, `cargo-deny`, `cargo-audit` and `cargo-fuzz` (`cargo install --locked <name>`), plus `musl-gcc` (package `musl-tools`) and the `x86_64-unknown-linux-musl` target (`rustup target add`) for builds and budget tests. System tests also need QEMU, `qemu-img`, the OpenSSH client, `curl` and access to `/dev/kvm` ([tools/vm](../../tools/vm/README.md)). The Rust toolchain is pinned in `rust-toolchain.toml` and `fuzz/rust-toolchain.toml` and installed automatically by `rustup`.

## 2. Self review

Before asking for approval, the author reviews their own diff thoroughly and writes the result in the pull request description:

- A summary of the change and why
- The test case matrix ([testing](testing.md#catalogue-of-odd-cases))
- Self review findings with severity label and status (fixed, or why not)
- Security impact, resource impact (RAM and binary size before and after), breaking changes
- Documents in `docs/` updated with it

### Checklist

**Correctness**

- [ ] Behaviour matches the documents in `docs/` (or the documents are updated, or an ADR is written)
- [ ] Every error path is handled and tested
- [ ] Multi-step operations are safe if interrupted halfway
- [ ] No race conditions, locks held across `.await` or unbounded channels

**Security**

- [ ] Outside input is parsed into validated types at the system boundary
- [ ] No shell, dynamic SQL or paths from input without normalisation
- [ ] Secrets cannot reach logs, errors or API responses
- [ ] Authorization is checked in the service layer, and the authorization matrix is updated
- [ ] The privilege boundary holds: only `rakitra-helper` is root, and it accepts only operations on its allowlist

**Tests**

- [ ] Positive, negative, boundary and relevant odd case tests
- [ ] A test fails without this change (for bug fixes: a regression test)
- [ ] No tautological tests, `#[ignore]`, `sleep` or retries

**Quality**

- [ ] Follows the [coding standards](coding-standards.md)
- [ ] No duplication of code that already exists
- [ ] Clear names, small functions, no dead code
- [ ] New dependencies are justified

**Completeness**

- [ ] `CHANGELOG.md` updated
- [ ] `docs/` updated if behaviour, configuration or architecture changed
- [ ] The feature is available in CLI, TUI and web UI (or recorded in the roadmap)

## 3. Independent review (sensitive code)

Required for pull requests touching `rakitra-helper`, `rakitra-run`, `rakitra-auth`, `rakitra-crypto`, `rakitra-ipc`, the parser and TLS in `rakitra-proxy`, `rakitra-wg`, multi-server join and mTLS, the installer, database migrations, firewall rules or the sandbox.

The review is done with a clean context (a reviewer who did not write the code, or a fresh automated review), so it is not biased. Findings are added to the pull request and every 🔴 is fixed before continuing. When the review is repeated, and how widely, follows the [order of work](#order-of-work).

## 4. Owner approval

The owner reads the pull request summary, review findings and gate results, then decides:

- ✅ **Approve**: merge following [gitflow](gitflow.md)
- 🔄 **Request changes**: back to the previous step
- ❌ **Reject**: the branch is closed and the reason recorded

## Severity

| Label | Meaning | Action |
|---|---|---|
| 🔴 `[blocking]` | Bug, security hole, missing test, failed gate, broken standard | Must be fixed before merge |
| 🟡 `[important]` | A significant design or quality problem | Fixed, or the owner accepts postponing it with a recorded issue |
| 🟢 `[nit]` | Style, small naming | Optional |
| 💡 `[suggestion]` | An alternative worth considering | Optional |

Every finding names the file and line, the problem, a concrete failure scenario and the fix.

## Pull request size

- Ideally at most 400 changed lines (excluding tests, snapshots, lockfiles and generated code).
- Larger pull requests are split, unless the owner agrees (for example a mechanical migration).
