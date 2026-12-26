# Changelog policy

`CHANGELOG.md` is written for **Rakitra users**, not developers. It contains only important changes and things users need to know: new features, behaviour changes, fixes for bugs that were released, and security problems.

Changes users cannot notice are not recorded: refactoring, tests, CI, tooling, dependencies and developer documentation. All of that is already in the git history and pull requests.

## Format

The file follows [Keep a Changelog 1.1.0](https://keepachangelog.com/en/1.1.0/) and [SemVer](https://semver.org/), grouped by release version:

```markdown
## [Unreleased]

### Added
- …

## [0.1.0] - 2026-12-20

### Added
- …
```

Headings and entries are written in English.

| Category | For |
|---|---|
| `Added` | New features or abilities |
| `Changed` | Changes to existing behaviour |
| `Deprecated` | Features that will be removed in a future version |
| `Removed` | Removed features |
| `Fixed` | Fixes for bugs present in a released version |
| `Security` | Security fixes or hardening |

Empty categories are left out.

## Entry shape

One line, one sentence from the user's point of view, ending with the pull request number:

```markdown
- <what changed and how it affects the user>. (#<PR>)
```

Examples:

```markdown
### Added
- Wildcard certificates through Cloudflare DNS-01, without opening port 80. (#42)

### Changed
- **BREAKING** `rakitra env list` hides values; use `--reveal` to see them. (#57)

### Security
- Failed logins answer the same way for existing and unknown users, so accounts cannot be guessed. Affects v0.2.0 to v0.2.3. (GHSA-xxxx-xxxx-xxxx, #61)
```

## Content rules

1. **Short and clear without reading code.** Say what changed for the user, not how the code changed. Not allowed: "fix bug", "update code", "misc", "refactor".
2. **Only released bugs are fixed.** A bug in a feature that was never released does not go under `Fixed`.
3. **Breaking changes** start with `**BREAKING**` and name the migration step.
4. **Security** entries name the affected versions and the advisory ID if there is one.
5. **References**: the pull request number (`#8`). Several are separated by commas (`#5, #8`). Changes merged before pull requests existed use a short commit hash (`deea72f`).
6. An entry is written in the same pull request as its change, under `## [Unreleased]`. Whether a pull request needs an entry is decided in review.

## At release time

On the `release/X.Y.Z` branch, move the contents of `[Unreleased]` to `## [X.Y.Z] - YYYY-MM-DD`, then update the comparison links at the bottom of the file. Release notes (GitHub Release, website) are taken from this section, not rewritten.

## Enforcement

`cargo xtask changelog <base>` (or `just changelog`) checks the format locally and in CI. CI rejects a changelog that:

- does not start with `## [Unreleased]`, or has a version heading other than `## [X.Y.Z] - YYYY-MM-DD`;
- uses a category outside the list above, or a duplicate or empty category within one version;
- has an entry outside a category, an entry longer than one line, an entry without a reference, or loose text between entries;
- changes or removes a released version section (except typo fixes approved by the owner).

`release/*` branches run it with `--release`, which allows the contents of `[Unreleased]` to move into a new version section.
