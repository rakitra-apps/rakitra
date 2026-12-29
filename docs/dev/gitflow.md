# Gitflow

All work, including documentation changes, uses Gitflow. Collaborators (external contributors and anyone working through the owner's account) may not commit directly to `main` or `develop`. The owner is exempt, to stay free to work from a local CLI; see [Branch protection](#branch-protection).

## Branches

| Branch | Created from | Merged into | Contents |
|---|---|---|---|
| `main` | none | none | Released code. Every commit on `main` has a `vX.Y.Z` tag |
| `develop` | `main` (once, at the start) | none | Integration. Must pass all gates (`just check`) at the end of a phase |
| `feature/<id>-<slug>` | `develop` | `develop` | New features, refactoring, documentation, CI, dependencies |
| `bugfix/<id>-<slug>` | `develop` | `develop` | Fixes for unreleased or non-urgent bugs |
| `release/X.Y.Z` | `develop` | `main` **and** `develop` | Release preparation: version bump, changelog, small fixes |
| `hotfix/X.Y.Z` | `main` | `main` **and** `develop` | Urgent fixes for a released version (including security vulnerabilities) |

**Naming**

- Lowercase, kebab-case, at most 50 characters.
- `<id>` is the issue number if there is one; without an issue, leave it out (`feature/acme-dns01-cloudflare`).
- Examples: `feature/12-ipc-protocol`, `bugfix/31-proxy-ws-timeout`, `release/0.2.0`, `hotfix/0.2.1`.

**One branch, one purpose.** Do not combine unrelated features in one branch. If you find another problem along the way, open an issue or make a separate branch.

## Commits

**Conventional Commits 1.0**, in English:

```
<type>(<scope>): <summary, lowercase, no trailing period, at most 72 characters>

<body: why this change is made and what it affects>

<footer>
```

- **type**: `feat`, `fix`, `docs`, `test`, `refactor`, `perf`, `build`, `ci`, `chore`, `revert`
- **scope**: the component touched: `proxy`, `helper`, `rakitrad`, `agent`, `cli`, `tui`, `vpn`, `run`, `core`, `auth`, `db`, `ipc`, `runtime`, `build`, `dns`, `wg`, `crypto`, `web`, `site`, `installer`, `design`, `docs`, `ci`, `deps`
- **Breaking change**: add `!` after the scope and a footer `BREAKING CHANGE: <explanation and migration steps>`
- **Security fix**: `fix(<scope>)` with a footer `Security: <summary, GHSA/CVE if any>`
- **Required footer**: `Signed-off-by: <name and email of the author>` (DCO).

**Commit rules**

- Atomic: one commit is one logical change.
- Every commit must build and pass the tests, so `git bisect` can be used.
- A commit may not contain secrets, large binaries or build output.
- The body explains **why**, not what the diff already shows.

**Exceptions.** The history of `main` and `develop` is never rewritten. Commits that break the rules and have already been merged are listed one by one, with full id and reason, in the `EXEMPT` list in `xtask/src/commits.rs`. `cargo xtask commits` still shows them with their reason but does not fail on them. Adding an entry needs the owner's approval. They are `c2f6682` (#7), whose subject is 77 characters long because of the ` (#7)` suffix from the squash merge, and 16 commits merged before the gate first ran on them, accepted for release 0.2.0 (owner decision, 2026-12-26). Release 0.3.0 adds 36 Phase 2 commits, found by the release check after they had reached `develop` (owner decision, 2026-12-29).

## Feature and bugfix flow

```bash
git switch develop && git pull --ff-only
git switch -c feature/12-ipc-protocol

# do the work: write tests with the code (see docs/dev/testing.md)
# make small commits in the format above

git fetch origin && git rebase origin/develop   # keep the branch up to date
# the full gates are deferred to the end of the phase (see docs/dev/code-review.md)
# open a pull request against develop
```

- Feature branches are updated by **rebasing**, not by merging `develop` into them.
- Force push only your own branch, always with `--force-with-lease`.
- GitHub CI does not run for pull requests into `develop` ([why](#ci-only-for-main)). Since 2026-12-23 a pull request into `develop` does not wait for `just check`, an independent review or `just fuzz-all`: all of them run once at the end of the phase, before the release ([order of work](code-review.md#order-of-work)). Per pull request, `cargo fmt` and `cargo check` for the changed packages are enough; tests are written but not run, and neither is mutation testing.
- Merging into `develop` uses a **squash merge**. The pull request title must be a Conventional Commit, because it becomes the commit message on `develop`. Together with the ` (#N)` suffix GitHub adds, it may not exceed 72 characters. Check before merging with `cargo xtask title "<title> (#N)"`.
- After the merge, the feature branch is deleted.

## Release

1. From a green `develop`: `git switch -c release/X.Y.Z`.
2. Bump the version in `Cargo.toml` (workspace), and in `package.json` once the web UI and site exist.
3. In `CHANGELOG.md`, move the contents of `[Unreleased]` to `[X.Y.Z] - YYYY-MM-DD` and update the comparison links.
4. Run the full test matrix locally: `just check`, `just long` (1 hour of fuzzing per target, all at once, then proptest with 100,000 cases) and `just mutants-all` (mutation testing of the whole workspace). Then `just system-all` (system tests in VMs for every tier 1 distribution, [system tests](testing.md#system-tests)); tier 2 follows once its images are pinned (recorded in the [roadmap](../10-roadmap.md)). The release pull request into `main` then runs all gates in CI, including tests and builds on aarch64. The same long runs can also be run on GitHub if needed: `gh workflow run ci.yml --ref release/X.Y.Z -f long=true`.
5. On the release branch only the version bump, the changelog and small bug fixes are allowed. No new features.
6. The owner approves, merges into `main` with `--no-ff` and creates a signed, annotated tag `vX.Y.Z` on that merge commit (`git tag -s vX.Y.Z -m "Rakitra vX.Y.Z"`), then pushes the tag.
7. Merge `main` back into `develop` with `--no-ff` through a pull request from `main`. Its changelog is checked locally like a release pull request, because it carries the version section the release added: `cargo xtask changelog origin/develop --release`.
8. CI (`.github/workflows/release.yml`) builds, signs and publishes the release artifacts: it checks that the tag matches the workspace version and is on `main`, builds `rakitrad`, `rakitra-helper`, `rakitra-proxy` and `rakitra` as static musl binaries for x86_64 and aarch64 together with `packaging/` (`.tar.gz` archives that are byte identical for the same commit), writes `SHA256SUMS`, signs it with keyless cosign, verifies that signature, then creates the GitHub release with that version's section of `CHANGELOG.md`. How users verify a release is described in [security](../04-security.md#supply-chain). A pull request that changes `release.yml` runs all of these steps except publishing.

## Hotfix

1. From `main`: `git switch -c hotfix/X.Y.Z` (the patch version goes up).
2. Fix it with a regression test that fails before the fix.
3. Record it in `CHANGELOG.md` (category `Fixed` or `Security`).
4. The owner approves, merges into `main` with `--no-ff` and tags, then merges into `develop` with `--no-ff`.
5. For a security vulnerability: work in a private repository or security advisory until the release, then announce it.

## Versions

- **SemVer** with one version for the whole workspace (all binaries share the same version).
- Before `1.0.0`: a minor bump (`0.x.0`) for features and breaking changes, a patch bump (`0.x.y`) for fixes.
- The IPC protocol version and database schema version are recorded separately and raised on every format change.

## Branch protection

The repository's default branch is `main`.

**For collaborators:**

- No direct commits or pushes to `main` or `develop`.
- `develop` accepts only pull requests from work branches (`feature/*`, `bugfix/*`), never from `main`.
- `main` accepts only merges from `develop`, done by the owner at release time.
- `release/*`, `hotfix/*` and tags are created by the owner.

**The owner** is not bound by these rules and may commit, merge, make releases and hotfixes and tag directly from a local CLI. The [Release](#release) and [Hotfix](#hotfix) flows are run by the owner.

**On GitHub**, rulesets only set guards that never block the owner:

- `main` and `develop`: no force push, no branch deletion;
- `v*` tags can only be created by the owner or the release CI.

The rulesets do not require pull request approval. Work done through the owner's account cannot be approved on GitHub by the same account, so a required approval would only force an admin bypass on every merge (owner decision, 2026-12-10). Instead:

- the owner approves each merge explicitly (in chat or in review);
- after approval, a pull request into `develop` is merged with `gh pr merge --squash`; `just check` is no longer required per pull request (deferred to the end of the phase). A pull request into `main` is merged only when all its CI status checks are green.

### CI only for `main`

GitHub CI ([`ci.yml`](../../.github/workflows/ci.yml)) runs only for pull requests into `main` (releases and hotfixes) and when started by hand. There is no CI for pull requests or pushes to `develop`, and no nightly or weekly schedule for these gates. The same gates run locally with `just check`, and the long runs (`just long`, `just mutants-all`) before every release (owner decision, 2026-12-10, to avoid waiting for CI on every pull request).

The consequences:

- aarch64 tests and builds first run on the pull request into `main`, because the local machine is x86_64. Problems specific to aarch64 only show at release time.
- Local musl builds and budget tests need `musl-gcc` (package `musl-tools`).
- There is no independent proof on GitHub for pull requests into `develop`; the proof is the local gate output quoted in the report.
- Do not run pull requests from outside contributors on a local machine without looking first, because building and testing them runs their code. Read the diff first, or run it in a disposable VM or container.

The branch source rules ("`main` only from `develop`", "`develop` never from `main`") are also enforced by the owner's approval, because GitHub rulesets cannot restrict them.
