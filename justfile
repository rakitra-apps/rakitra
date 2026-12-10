# Local gates: the same checks CI runs (docs/dev/code-review.md#1-gate-otomatis-ci).
# `just check` before every pull request.

set shell := ["bash", "-euo", "pipefail", "-c"]

# Every warning is an error, locally and in CI.
export CARGO_BUILD_WARNINGS := "deny"
export RUSTDOCFLAGS := "-D warnings"

# Branch that pull requests target; diffs and commit ranges start here.
base := "develop"

# Run every gate.
check: fmt clippy test doc coverage mutants budget deny audit commits changelog links

# Formatting.
fmt:
    cargo fmt --all --check

# Lints, all targets and features.
clippy:
    cargo clippy --workspace --all-targets --all-features --locked

# All tests.
test:
    cargo test --workspace --all-features --locked

# API docs build without warnings.
doc:
    cargo doc --workspace --no-deps --all-features --locked

# Line, region and function coverage >= 95 % per crate and in total.
coverage:
    cargo llvm-cov --workspace --all-features --locked --json --output-path target/llvm-cov.json
    cargo xtask coverage target/llvm-cov.json

# No surviving mutant in code changed since `base`. Warnings are allowed here:
# a mutant that only triggers a warning must be tested, not skipped as unviable.
mutants:
    mkdir -p target
    git diff "$(git merge-base {{base}} HEAD)" -- '*.rs' > target/mutants.diff
    CARGO_BUILD_WARNINGS=warn cargo mutants --workspace --in-diff target/mutants.diff

# RAM and size budgets (docs/02-runtime.md), measured on the static musl
# release builds that ship. Needs the target (rustup target add
# x86_64-unknown-linux-musl) and, for rakitrad's bundled SQLite, a musl C
# compiler (Debian/Ubuntu: apt install musl-tools).
budget:
    cargo build --locked --profile release-helper -p rakitra-helper --target x86_64-unknown-linux-musl
    cargo run --locked -p rakitra-budget -- helper target/x86_64-unknown-linux-musl/release-helper/rakitra-helper
    cargo build --locked --release -p rakitrad --target x86_64-unknown-linux-musl
    cargo run --locked -p rakitra-budget -- rakitrad target/x86_64-unknown-linux-musl/release/rakitrad

# Mutation testing over the whole workspace (weekly in CI).
mutants-all:
    CARGO_BUILD_WARNINGS=warn cargo mutants --workspace

# Licences, advisories, bans, sources.
deny:
    cargo deny --locked check

# Known vulnerabilities in Cargo.lock.
audit:
    cargo audit --deny warnings

# Conventional Commits and DCO sign-off on every commit since `base`.
commits:
    cargo xtask commits {{base}}

# CHANGELOG.md in the documented shape, released sections untouched.
changelog:
    cargo xtask changelog {{base}}

# Relative links and #anchors in Markdown resolve.
links:
    cargo xtask links
