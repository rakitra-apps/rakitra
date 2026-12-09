//! Project vocabulary shared by the checks: the commit types and the scopes
//! that commits and changelog entries may use (docs/dev/gitflow.md#commit).

/// Commit types allowed by docs/dev/gitflow.md.
pub(crate) const TYPES: &[&str] = &[
    "feat", "fix", "docs", "test", "refactor", "perf", "build", "ci", "chore", "revert",
];

/// Commit scopes allowed by docs/dev/gitflow.md.
pub(crate) const SCOPES: &[&str] = &[
    "proxy",
    "helper",
    "rakitrad",
    "agent",
    "cli",
    "tui",
    "vpn",
    "run",
    "core",
    "auth",
    "db",
    "ipc",
    "runtime",
    "build",
    "dns",
    "wg",
    "crypto",
    "web",
    "site",
    "installer",
    "design",
    "docs",
    "ci",
    "deps",
];

/// Changelog categories allowed by docs/dev/changelog.md.
pub(crate) const CATEGORIES: &[&str] = &[
    "Added",
    "Changed",
    "Deprecated",
    "Removed",
    "Fixed",
    "Security",
    "Internal",
];
