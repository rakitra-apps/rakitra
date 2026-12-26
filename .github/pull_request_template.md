## Summary

<!-- What changes and why. Link the issue or ADR. -->

Closes #

## Type of change

- [ ] feat
- [ ] fix
- [ ] security
- [ ] refactor / perf
- [ ] docs / design
- [ ] test / ci / build / deps
- [ ] **BREAKING CHANGE** (include migration steps)

## Test case matrix

<!-- Categories from the edge case catalogue in docs/dev/testing.md: tested, or not relevant with a reason. -->

| Category | Status | Notes |
|---|---|---|
| Positive | | |
| Negative (every error variant) | | |
| Boundary | | |
| ... | | |

## Gate results

- test: X passed / 0 failed
- coverage: line X % · region X % · function X %
- mutation: X caught / 0 survived, or "not run" with the reason
- clippy / fmt / deny / web lint: passing

## Self-review

<!-- Findings labelled 🔴 🟡 🟢 💡 and their status. -->

## Independent review

<!-- Required for sensitive code, see docs/dev/code-review.md. -->

- [ ] Not needed
- [ ] Done, findings:

## Impact

- Security:
- RAM and binary size (before → after):
- Compatibility (API, IPC, database schema, `rakitra.toml`):

## Checklist

- [ ] `CHANGELOG.md` is updated if users need to know about the change
- [ ] `docs/` is updated, and an ADR is written if needed
- [ ] Commits follow Conventional Commits and carry `Signed-off-by`
- [ ] The feature is available in every interface that exists, or the gap is recorded in the roadmap
