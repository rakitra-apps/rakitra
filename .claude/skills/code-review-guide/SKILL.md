---
name: code-review-guide
description: |
  Rakitra's code review guide for Rust, Svelte 5 / SvelteKit and TypeScript,
  plus security, architecture, performance and common-bug checklists. Use when
  reviewing a branch or pull request in this repository, doing the mandatory
  self-review before opening a PR, or auditing security-sensitive code
  (auth, crypto, IPC, rakitra-helper, rakitra-proxy).
license: MIT
metadata:
  upstream: https://github.com/awesome-skills/code-review-skill
  upstream_commit: "4850184"
  selection: >
    Kept only the guides for languages Rakitra uses (Rust, Svelte, TypeScript)
    and the cross-cutting guides. Removed other languages, the HTML pages and the
    PR analyzer script. Chinese text in the reference files was translated to
    English; code examples are unchanged.
---

# Code Review Guide (Rakitra selection)

The process, gates and severity rules for this repository are defined in `docs/dev/code-review.md`. That document wins over anything here. This skill supplies the checklists and the language guides.

## Review flow

1. **Context.** Read the PR description, the linked issue/ADR and the relevant `docs/` pages. Check the diff size: above 400 changed lines (excluding tests, snapshots, lockfiles and generated code), ask to split.
2. **Gates.** Confirm CI is green: fmt, clippy, tests, coverage ≥ 95 %, mutation testing, `cargo deny`, changelog check. CHANGELOG has an entry when users need to know about the change (docs/dev/changelog.md). Never review around a red gate.
3. **High level.** Does the design fit `docs/01-architecture.md`? Privilege boundaries kept (`rakitrad` unprivileged, only `rakitra-helper` is root)? See [Architecture Review Guide](reference/architecture-review-guide.md) and [Performance Review Guide](reference/performance-review-guide.md).
4. **Line by line.** Logic and edge cases, security, error handling, resource use, naming, reuse. For Rust, also apply the `rust-rules` skill and cite rule ids.
5. **Tests.** Every behaviour change has positive, negative and edge-case tests that would fail without the change (see `docs/dev/testing.md`).
6. **Verdict.** Summarise, list findings by severity, decide.

## Severity labels

- 🔴 `[blocking]`: must be fixed before merge (bugs, security, missing tests, broken gates, rule violations in `docs/dev/coding-standards.md`)
- 🟡 `[important]`: should be fixed; discuss with the owner if you disagree
- 🟢 `[nit]`: optional
- 💡 `[suggestion]`, 📚 `[learning]`, 🎉 `[praise]`: non-blocking notes

Every finding states: file and line, what is wrong, a concrete failure scenario, and the fix.

## Guides

| Area | Reference |
|---|---|
| Rust | [reference/rust.md](reference/rust.md) |
| Svelte / SvelteKit | [reference/svelte.md](reference/svelte.md) |
| TypeScript | [reference/typescript.md](reference/typescript.md) |
| Security (OWASP) | [reference/security-review-guide.md](reference/security-review-guide.md) |
| Architecture | [reference/architecture-review-guide.md](reference/architecture-review-guide.md) |
| Performance | [reference/performance-review-guide.md](reference/performance-review-guide.md) |
| Universal quality | [reference/code-quality-universal.md](reference/code-quality-universal.md) |
| Common bugs | [reference/common-bugs-checklist.md](reference/common-bugs-checklist.md) |
| Review practice | [reference/code-review-best-practices.md](reference/code-review-best-practices.md) |
| SQL injection | [reference/cross-cutting/sql-injection-prevention.md](reference/cross-cutting/sql-injection-prevention.md) |
| XSS | [reference/cross-cutting/xss-prevention.md](reference/cross-cutting/xss-prevention.md) |
| N+1 queries | [reference/cross-cutting/n-plus-one-queries.md](reference/cross-cutting/n-plus-one-queries.md) |
| Error handling | [reference/cross-cutting/error-handling-principles.md](reference/cross-cutting/error-handling-principles.md) |
| Async & concurrency | [reference/cross-cutting/async-concurrency-patterns.md](reference/cross-cutting/async-concurrency-patterns.md) |

Templates: [assets/review-checklist.md](assets/review-checklist.md), [assets/pr-review-template.md](assets/pr-review-template.md).
