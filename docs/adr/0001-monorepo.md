# 0001 · A single repository (monorepo), without submodules

- **Status**: Accepted
- **Date**: 2026-12-09
- **Proposed by**: project maintainers
- **Approved by**: owner

## Context

Rakitra consists of several binaries (`rakitrad`, `rakitra-helper`, `rakitra-proxy`, `rakitra-run`, `rakitra`, `rakitra-vpn`), shared crates, the web UI, the website, the installer and documentation. The choice was between one repository, or a central repository that contains the others as git submodules.

The constraints:
- All binaries share one version and one `CHANGELOG.md`.
- The IPC protocol between binaries must always stay in sync and be tested together.
- The workflow uses Gitflow, with review and owner approval for every merge.
- Most of the implementation is done with an AI coding assistant, which works most reliably when all the context is in one place.

## Options considered

1. **Monorepo**: one Cargo workspace plus `web/`, `site/` and `docs/` in one repository.
   - Pros: a change across components is one branch, one pull request and one review; a single version and changelog; CI, coverage and end to end tests across binaries in one pipeline.
   - Cons: a bigger repository; CI has to run jobs based on changed paths to stay fast.
2. **Central repository plus submodules**: each component in its own repository.
   - Pros: access can be separated per component.
   - Cons: every change across components needs several pull requests merged in order plus a "bump submodule" commit; each submodule needs its own Gitflow branches; risk of stale pointers, detached HEAD and clones without `--recursive`; a single version is hard to keep.

## Decision

**Monorepo, without submodules.**

Separate repositories only exist for things with a genuinely different life cycle, and they stand on their own (not as submodules):
- `homebrew-rakitra`: the Homebrew tap for the CLI on macOS (Homebrew requires its own repository)
- `rakitra-templates`: the one click application catalogue (Phase 4), updated without waiting for a Rakitra release
- A private fork for fixing vulnerabilities before they are announced (GitHub Security Advisory)

## Consequences

- The repository layout follows [01-architecture](../01-architecture.md#repository-layout).
- CI uses path filters so a pull request that only touches `web/` does not run VM tests, and the other way round. Required gates (changelog, lint, relevant tests, coverage) still run.
- Git submodules may not be added without a new ADR that supersedes this one.
