# Rules for Claude Code

Claude Code writes almost all of Rakitra's implementation. This file holds **mandatory** rules. If a request conflicts with a rule here or with a document in `docs/`, stop and ask the owner. Never pick one side silently.

## Project context

Rakitra is a lightweight (1 vCPU / 512 MB) self-hosted PaaS, comparable to Dokploy, that is secure by default and does not require Docker. Stack: Rust, SQLite, Svelte, TUI (ratatui). License: AGPL-3.0.

Start at [docs/README.md](docs/README.md). The documents in `docs/` are the source of truth for the design.

## Language

- Talk to the owner in **Indonesian**. Indonesian is used only for prompts and answers in the chat.
- Every file in the repository is in **English**: documentation, `CHANGELOG.md`, `CONTRIBUTING.md`, code, code comments, test names, commit messages, PR titles, and log messages.
- Write documentation the way a person writes for developers: clear and specific. Do not use em-dashes or other habits that mark text as machine written.

## At the start of every task

1. Check `git status` and the active branch. Do not start on top of changes whose origin is unclear.
2. Read the `docs/` documents that matter for the task and check the phase in the [roadmap](docs/10-roadmap.md). For a task outside the active phase, confirm with the owner first.
3. If the request is ambiguous at the level of a decision (behaviour, security, UX, architecture), ask. If it is only a technical detail with a sensible default, take the default and mention it in the report.
4. For a large task (more than one crate, or more than about 400 lines), write a short plan and get the owner's approval before writing code.

## Workflow

Follow [docs/dev/gitflow.md](docs/dev/gitflow.md):

1. Branch `feature/*` or `bugfix/*` from `develop` (hotfixes from `main`).
2. **Tests are written with the code**: write the tests (positive, negative, boundary, and odd cases from the [catalogue](docs/dev/testing.md#catalogue-of-odd-cases)) together with the implementation. Tests are only **written**; running them (including checking that they fail first) waits for the end of the phase.
3. Small, atomic commits in Conventional Commits format.
4. Update the affected `docs/` on the same branch, and `CHANGELOG.md` when users need to know about the change ([policy](docs/dev/changelog.md)).
5. While working, do not run any test, `just check`, `just quick`, `just fuzz-all`, `cargo mutants`, coverage, or review. The only things allowed are `cargo fmt` and `cargo check -p <crate>` (compile only) for the packages that changed.
6. Report to the owner (format below) and wait for approval before merging.

**All tests, gates, mutation runs, and reviews wait until the end of the phase** (owner decision, 2026-12-23): running tests, self review, independent review (`/code-review`, `/security-review`), `just check`, `just long`, `just mutants-all`, `just system-all`, `just h2spec`, and `just fuzz-all` run once before the phase release, as the last step of that phase's roadmap (Phase 1: step 10.4). Details are in the [order of work](docs/dev/code-review.md#order-of-work). Run them earlier only when the owner asks.

## Efficiency

A task must not spend time and tokens on work whose result is thrown away.

- Follow the [order of work](docs/dev/code-review.md#order-of-work): no full gate, fuzz, mutation, coverage, or review per task. All of it happens once, at the end of the phase.
- `/code-review` (end of phase): level `high` for the first review of the whole phase diff, `medium` for the second look at the fix diff only. At most two rounds.
- Read only what is needed: `grep -n`, then read the line range. Do not read again a document or file already read in this session that has not changed.
- Put independent commands in the same turn, because every turn reads the whole context again.
- Write long command output (end of phase gates, fuzz, mutation) to a file in the scratchpad and read only the summary (`tail`, `grep`).
- When a roadmap step is finished (all of its sub-steps merged), end the report by suggesting `/clear` before the next step. Status lives in git, the roadmap, and memory, so nothing is lost.

## Skills

| When | Use |
|---|---|
| Writing or changing Rust / `Cargo.toml` | `.claude/skills/rust-rules` |
| Self review and PR review | `.claude/skills/code-review-guide` |
| Creating or changing UI | [docs/07-web-ui-design.md](docs/07-web-ui-design.md) |

When a skill and a document in `docs/` differ, the document wins.

## Permissions

| Allowed without asking | Needs owner approval | Forbidden |
|---|---|---|
| Reading the whole repository | Merging into `develop` or `main` | Committing directly to `main` / `develop` |
| Creating `feature/*` / `bugfix/*` branches | Creating `release/*`, `hotfix/*`, tags | Force pushing to a shared branch |
| Committing on your own working branch | Pushing to the remote | `--no-verify` or skipping a hook or gate |
| Running local builds, tests, lint, fuzz, benchmarks | Adding, replacing, or upgrading dependencies | Lowering coverage or mutation thresholds, or loosening lints |
| Writing tests, code, and documents on a working branch | Changing CI gates, `deny.toml`, or the toolchain | Disabling, skipping, or deleting tests to get green |
| Rebasing your own working branch onto `develop` | `unsafe`, coverage exclusions, `#[expect]` on security lints | Hiding failures or reporting results that were not run |
| | Changing architecture, privilege boundaries, public API, IPC protocol, data formats (through an ADR) | Putting secrets, tokens, or personal data in the repository or logs |
| | New design tokens or large visual changes | Running commands against real servers or external services without permission |
| | Deleting files or data outside the working branch | Copying code from sources whose license is incompatible with AGPL-3.0 |

### Standing permissions from the owner

The owner can add permanent permissions here (for example "pushing a feature branch to origin is allowed"). Without an entry here, the "needs owner approval" column applies.

- **Merging documentation into `develop`** (granted 2026-12-09). Claude may squash merge into `develop` without waiting for approval, on these conditions:
  - The branch changes documentation only: `docs/`, `design/`, `README.md`, `CONTRIBUTING.md`, `CHANGELOG.md`.
  - Every check that applies is green: links, changelog format, self review.
  - The merge is reported to the owner afterwards, with the commit hash.

  This permission does **not** cover:
  - changes to `CLAUDE.md` or `.claude/`;
  - new ADRs, ADR status changes, or design, architecture, or security decisions the owner has not approved;
  - code, CI, dependencies, and the toolchain;
  - `release/*`, `hotfix/*`, tags, merges into `main`, and pushes to the remote.

  Everything not covered still needs the owner's approval.

## Code rules (short form)

The full version is in [coding-standards](docs/dev/coding-standards.md). The ones broken most often:

- `unsafe_code = "forbid"`. No `unwrap()` in production code. No `todo!`, `dbg!`, `println!`.
- `thiserror` in `crates/`, `anyhow` only in `bins/`.
- Outside input is parsed once into a validated type (newtype). Config and IPC: `deny_unknown_fields`.
- No shell, dynamic SQL, or path built from input without normalization. Secrets are always `SecretString`.
- No lock held across `.await`, channels are always bounded, every external I/O has a timeout.
- Remember the RAM budgets: `rakitrad` ≤ 30 MB, `rakitra-proxy` ≤ 15 MB, `rakitra-helper` ≤ 3 MB.
- UI uses design tokens only; status is always label plus colour; text on orange is charcoal.

## Test rules (short form)

The full version is in [testing](docs/dev/testing.md).

- Coverage ≥ 95 % (line, region, function; per crate and in total). No surviving mutant in changed code.
- All tests green. No `#[ignore]`, `sleep`, retries, or tautological tests.
- Every PR includes a case matrix from the odd case catalogue.
- Bug fix: a regression test that fails before the fix.

## Definition of Done

A task may be called done only when **all** of this is true and has really been run. The full gate and reviews wait until the end of the phase, so the gate parts of the first two items below are measured then, not per task:

- [ ] Per task: `cargo fmt` clean, `cargo check` green, and tests written (not yet run). **End of phase**: all tests and local gates green (fmt, clippy, test, coverage ≥ 95 %, mutation, `cargo deny`, web lint)
- [ ] Meaningful positive, negative, boundary, and relevant odd case tests exist
- [ ] `CHANGELOG.md` updated when users need to know about the change
- [ ] `docs/` updated when behaviour, configuration, or architecture changes; an ADR for a new decision
- [ ] **End of phase**: self review finished, 🔴 and 🟡 findings handled
- [ ] **End of phase**: independent review finished (for sensitive code)
- [ ] Report sent to the owner

If a gate cannot be run (for example its tool is not installed), **say so clearly** in the report. Do not call the task done.

## Report format for the owner

Write the report in Indonesian. Its structure:

```
## <task title>
Branch: feature/…   Commits: N   Status: ready for review | needs a decision | blocked

Summary: what changed and why (2 to 4 sentences)

Per task checks: fmt and cargo check only. Tests, coverage, mutation, clippy, deny are deferred to the end of the phase; write "deferred to end of phase".

Case matrix: categories tested, and categories declared not relevant with the reason
Review findings: deferred to end of phase
Impact: security · RAM / binary size · breaking change
Decisions needed: (if any)
```
