# Local gates: the same checks CI runs (docs/dev/code-review.md#1-gate-otomatis-ci).
# `just check` before every merge into develop: CI runs only for pull
# requests into main.

set shell := ["bash", "-euo", "pipefail", "-c"]

# Every warning is an error, locally and in CI.
export CARGO_BUILD_WARNINGS := "deny"
export RUSTDOCFLAGS := "-D warnings"

# Branch that pull requests target; diffs and commit ranges start here.
base := "develop"

# The x86_64 musl builds `rakitra-vm smoke` runs in the VM.
musl := "target/x86_64-unknown-linux-musl"
system_bins := "--rakitrad " + musl + "/release/rakitrad --helper " + musl + "/release-helper/rakitra-helper --proxy " + musl + "/release/rakitra-proxy --cli " + musl + "/release/rakitra --app " + musl + "/release/rakitra-vm-app --run " + musl + "/release/rakitra-run --packaging packaging"

# Run every gate.
check: web fmt clippy test doc coverage shipped-coverage mutants build packaging budget fuzz-build deny audit commits changelog links tokens

# Fast loop while working, not a gate: formatting, then lints and tests for
# the packages named, or else those changed since `base` (committed,
# uncommitted and new files). A change to the workspace manifest, Cargo.lock
# or the toolchain covers the whole workspace. Packages that only depend on a
# changed one are left to `just check`, which still runs once, on the last
# commit, before a merge (docs/dev/code-review.md#urutan-kerja).
[positional-arguments]
quick *packages:
    #!/usr/bin/env bash
    set -euo pipefail
    cargo fmt --all --check
    packages=("$@")
    if [ "${#packages[@]}" -eq 0 ]; then
        base="$(git merge-base {{base}} HEAD)"
        changed="$( { git diff --name-only "$base"; git ls-files --others --exclude-standard; } | sort -u)"
        if grep -qxE 'Cargo\.toml|Cargo\.lock|rust-toolchain\.toml|\.cargo/.*' <<<"$changed"; then
            packages=(--workspace)
        else
            dirs="$(grep -oE '^(bins|crates|tools)/[^/]+/|^xtask/' <<<"$changed" | sort -u || true)"
            for dir in $dirs; do
                if [ -f "$dir/Cargo.toml" ]; then
                    packages+=(-p "$(sed -n 's/^name = "\(.*\)"$/\1/p' "$dir/Cargo.toml" | head -n 1)")
                fi
            done
        fi
    else
        named=()
        for package in "${packages[@]}"; do named+=(-p "$package"); done
        packages=("${named[@]}")
    fi
    if [ "${#packages[@]}" -eq 0 ]; then
        echo "quick: no Rust package changed since {{base}}"
        exit 0
    fi
    echo "quick: ${packages[*]}"
    cargo clippy "${packages[@]}" --all-targets --all-features --locked
    cargo test "${packages[@]}" --all-features --locked

# The web UI's dependencies, exactly as locked.
web-install:
    cd web && pnpm install --frozen-lockfile

# The web UI, which rakitrad embeds (ADR 0054). Without it the binary has
# the API and no page.
web-build: web-install
    cd web && pnpm build

# The web UI's gates: format, lint and style rules, the types of the API, then
# unit tests and the browser tests with axe (once: `pnpm exec playwright
# install chromium`).
web: web-install
    cd web && pnpm lint && pnpm check && pnpm test && pnpm e2e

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

# Line, region, function and branch coverage >= 95 % per crate and in
# total, of the code that ships: test modules are left out (coverage(off)
# under cfg(coverage_nightly)). Only nightly counts branches and honours
# coverage(off): this uses the one fuzz/ pins, which needs its llvm-tools
# component (rustup component add llvm-tools --toolchain <it>).
shipped-coverage:
    cargo +"$(sed -n 's/^channel = "\(.*\)"$/\1/p' fuzz/rust-toolchain.toml)" llvm-cov --workspace --all-features --locked --branch --json --output-path target/llvm-cov-shipped.json
    cargo xtask coverage target/llvm-cov-shipped.json

# No surviving mutant in code changed since `base`. Warnings are allowed here:
# a mutant that only triggers a warning must be tested, not skipped as unviable.
mutants:
    mkdir -p target
    git diff "$(git merge-base {{base}} HEAD)" -- '*.rs' > target/mutants.diff
    CARGO_BUILD_WARNINGS=warn cargo mutants --workspace --all-features --in-diff target/mutants.diff

# The files that install the release (packaging/) and the installer that
# verifies and lays them out (installer/), each tried under a scratch root.
packaging:
    sh packaging/check.sh
    sh installer/check.sh

# The binaries that ship, as release builds for `arch`'s static musl target
# (docs/09-platform-support.md): each must ask for no program interpreter
# (no dynamic loader, so no glibc) and must run. Needs the target
# (rustup target add <arch>-unknown-linux-musl) and musl-gcc (musl-tools).
build arch=`uname -m`: web-build
    cargo build --locked --release -p rakitrad --target {{arch}}-unknown-linux-musl
    cargo build --locked --profile release-helper -p rakitra-helper --target {{arch}}-unknown-linux-musl
    cargo build --locked --release -p rakitra-proxy --target {{arch}}-unknown-linux-musl
    cargo build --locked --release -p rakitra --target {{arch}}-unknown-linux-musl
    cargo build --locked --release -p rakitra-run --target {{arch}}-unknown-linux-musl
    for bin in target/{{arch}}-unknown-linux-musl/release/rakitrad target/{{arch}}-unknown-linux-musl/release-helper/rakitra-helper target/{{arch}}-unknown-linux-musl/release/rakitra-proxy target/{{arch}}-unknown-linux-musl/release/rakitra target/{{arch}}-unknown-linux-musl/release/rakitra-run; do \
        if readelf --program-headers --wide "$bin" | grep -q INTERP; then \
            echo "$bin is not static: it needs a program interpreter"; exit 1; \
        fi; \
        "$bin" --version; \
    done

# RAM and size budgets (docs/02-runtime.md), measured on the static musl
# release builds that ship. Needs the target (rustup target add
# x86_64-unknown-linux-musl) and, for rakitrad's bundled SQLite and the
# proxy's aws-lc, a musl C compiler (Debian/Ubuntu: apt install musl-tools).
budget: web-build
    cargo build --locked --profile release-helper -p rakitra-helper --target x86_64-unknown-linux-musl
    cargo run --locked -p rakitra-budget -- helper target/x86_64-unknown-linux-musl/release-helper/rakitra-helper
    cargo build --locked --release -p rakitrad --target x86_64-unknown-linux-musl
    cargo run --locked -p rakitra-budget -- rakitrad target/x86_64-unknown-linux-musl/release/rakitrad
    cargo build --locked --release -p rakitra-proxy --target x86_64-unknown-linux-musl
    cargo run --locked -p rakitra-budget -- proxy target/x86_64-unknown-linux-musl/release/rakitra-proxy
    cargo build --locked --release -p rakitra --target x86_64-unknown-linux-musl
    cargo run --locked -p rakitra-budget -- bridge target/x86_64-unknown-linux-musl/release/rakitra
    cargo run --locked -p rakitra-budget -- agent target/x86_64-unknown-linux-musl/release/rakitrad

# For pull requests that touch rakitra-proxy. Outside `just check`, because
# the first run downloads h2spec to target/h2spec/; every run checks its hash
# before unpacking it. Needs what `budget` needs, curl and unshare.
# h2spec in strict mode, over TLS, on the static musl release build (ADR 0018).
h2spec:
    #!/usr/bin/env bash
    set -euo pipefail
    version=2.6.0
    sha256=157ee0de702e01ad40e752dbf074b366027e550c8e7504f9450da2809e279318
    dir=target/h2spec
    archive="$dir/h2spec-$version.tar.gz"
    mkdir -p "$dir"
    if ! [ -f "$archive" ]; then
        curl --fail --silent --show-error --location --proto '=https' --max-time 300 \
            --output "$archive.part" \
            "https://github.com/summerwind/h2spec/releases/download/v$version/h2spec_linux_amd64.tar.gz"
        mv "$archive.part" "$archive"
    fi
    if ! echo "$sha256  $archive" | sha256sum --check --status; then
        echo "$archive is not the pinned h2spec $version; delete it to download it again" >&2
        exit 1
    fi
    tar --extract --gzip --file "$archive" --directory "$dir" h2spec
    cargo build --locked --release -p rakitra-proxy --target x86_64-unknown-linux-musl
    cargo run --locked -p rakitra-budget -- h2spec --checker "$dir/h2spec" target/x86_64-unknown-linux-musl/release/rakitra-proxy

# The binaries the system tests run in the VM: those that ship, and the
# test app the deploy scenario deploys, also static.
system-build: (build "x86_64")
    cargo build --locked --release -p rakitra-vm --bin rakitra-vm-app --target x86_64-unknown-linux-musl
    if readelf --program-headers --wide target/x86_64-unknown-linux-musl/release/rakitra-vm-app | grep -q INTERP; then \
        echo "rakitra-vm-app is not static: it needs a program interpreter"; exit 1; \
    fi

# System tests (ADR 0006): boots `image`'s pinned cloud image in QEMU (1 vCPU,
# 512 MiB, KVM) and runs the smoke scenario on the x86_64 release builds,
# then, on systemd images, the deploy scenario: an app deployed with the CLI
# answers through rakitra-proxy, and the acme scenario: rakitrad gets
# certificates from Pebble (downloaded on the host, pinned by SHA-512).
# Before merging a pull request that touches rakitra-helper, the runtime, the
# proxy, the installer or rakitra-run, for the distros it affects. Downloads
# and verifies the image on first use; logs go to target/vm/logs/<image>/.
# Needs QEMU, qemu-img, OpenSSH, curl and /dev/kvm (tools/vm/README.md).
system image: system-build
    cargo run --locked --quiet -p rakitra-vm -- smoke {{image}} {{system_bins}}

# System tests on every tier 1 image (before a release), stopping at the
# first that fails.
system-all: system-build
    images="$(cargo run --locked --quiet -p rakitra-vm -- list | cut -d' ' -f1)"; \
    for image in $images; do \
        cargo run --locked --quiet -p rakitra-vm -- smoke "$image" {{system_bins}}; \
    done

# Mutation testing over the whole workspace (before a release).
mutants-all:
    CARGO_BUILD_WARNINGS=warn cargo mutants --workspace --all-features

# Every fuzz target builds (docs/dev/testing.md#fuzzing). fuzz/ pins its
# own nightly; debug assertions stay on, as rakitrad's fuzzing feature needs.
# The target is the host's: cargo-fuzz otherwise builds for whatever it was
# itself built for, and a musl cargo-fuzz cannot use the address sanitizer.
fuzz-build:
    cd fuzz && cargo fuzz build --debug-assertions --target "$(rustc -vV | sed -n 's/^host: //p')"

# One fuzz target for `seconds`. New inputs go to a corpus under target/, so
# the seeds in fuzz/corpus stay the ones chosen on purpose.
# libFuzzer reads anything that is not a number as 0, which means no limit.
fuzz target $seconds="300":
    @[[ "$seconds" =~ ^[1-9][0-9]*$ ]] || { echo "seconds must be a whole number above 0, not '$seconds'" >&2; exit 2; }
    mkdir -p target/fuzz-corpus/{{target}}
    cd fuzz && cargo fuzz run --debug-assertions --target "$(rustc -vV | sed -n 's/^host: //p')" {{target}} ../target/fuzz-corpus/{{target}} corpus/{{target}} -- -max_total_time="$seconds"

# A pull request that touches what a target parses, fuzz/ or Cargo.lock runs
# this with the default 5 minutes. A failing target's output is kept in
# target/fuzz-logs/.
# Every fuzz target at once, for `seconds` each.
fuzz-all $seconds="300":
    #!/usr/bin/env bash
    set -euo pipefail
    if ! [[ "$seconds" =~ ^[1-9][0-9]*$ ]]; then
        echo "seconds must be a whole number above 0, not '$seconds'" >&2
        exit 2
    fi
    {{just_executable()}} fuzz-build
    mkdir -p target/fuzz-logs
    targets=$(cd fuzz && cargo fuzz list)
    pids=()
    for target in $targets; do
        {{just_executable()}} fuzz "$target" "$seconds" > "target/fuzz-logs/$target.log" 2>&1 &
        pids+=("$!")
    done
    failed=0
    i=0
    for target in $targets; do
        if ! wait "${pids[$i]}"; then
            echo "fuzz $target failed: target/fuzz-logs/$target.log"
            failed=1
        fi
        i=$((i + 1))
    done
    if [ "$failed" -ne 0 ]; then exit 1; fi
    echo "fuzz: every target ran $seconds s without a finding"

# Before a release (docs/dev/gitflow.md#rilis), with `just mutants-all`.
# Long runs: an hour of fuzzing per target, then 100 000 proptest cases.
long $seconds="3600":
    {{just_executable()}} fuzz-all "$seconds"
    PROPTEST_CASES=100000 cargo test --workspace --all-features --locked

# Licences, advisories, bans, sources, for the workspace and fuzz/. And
# rakitra-testkit stays a dev-dependency: nothing may need it to build.
deny:
    cargo deny --locked check
    cargo deny --locked --config deny.toml --manifest-path fuzz/Cargo.toml check
    @if cargo tree --locked --workspace -e normal,build -i rakitra-testkit | grep -q '──'; then \
        echo "rakitra-testkit must be a dev-dependency only:"; \
        cargo tree --locked --workspace -e normal,build -i rakitra-testkit; \
        exit 1; \
    fi

# Known vulnerabilities in Cargo.lock and fuzz/Cargo.lock.
audit:
    cargo audit --deny warnings
    cargo audit --deny warnings --file fuzz/Cargo.lock

# Conventional Commits and DCO sign-off on every commit since `base`.
commits:
    cargo xtask commits {{base}}

# CHANGELOG.md in the documented shape, released sections untouched.
changelog:
    cargo xtask changelog {{base}}

# Relative links and #anchors in Markdown resolve.
links:
    cargo xtask links

# Design tokens pass their checks (WCAG contrast included) and the files made
# from them are current; `cargo xtask tokens` rewrites those files.
tokens:
    cargo xtask tokens --check
