# 0013 · The `rakitra.toml` schema and the binary type

- **Status**: Accepted
- **Date**: 2026-12-13
- **Proposed by**: project maintainers
- **Approved by**: owner, 2026-12-13 (step 3.4d: `rakitra.toml` with a parse only `toml` dependency, and the binary type; schema details chosen by the maintainers on the owner's mandate "pick the best")
- **Updates**: [ADR 0012](0012-builds-and-toolchains.md) (detection step 1), [06-interfaces](../06-interfaces.md#config-as-code-optional), [02-runtime](../02-runtime.md) (builder)

## Context

[ADR 0012](0012-builds-and-toolchains.md) says that `rakitra.toml` at the source root, if present, decides the project type and its commands, but postponed the schema and parser ([amendment 3.4a](0012-builds-and-toolchains.md#amendment-34a)). The **binary** type (a prebuilt program that is uploaded, without build) does not exist yet either. The sketch in [06-interfaces](../06-interfaces.md#config-as-code-optional) contains many keys (`runtime`, `port`, `[resources]`, `[healthcheck]`, `[[domains]]`) whose features only arrive in other milestones.

Constraints:

- This file comes from an untrusted source (upload or Git repository). The parser must refuse unknown keys, limit size and depth, and error messages may not repeat the file content.
- A build stays a list of typed steps composed by the helper ([amendment 3.4b](0012-builds-and-toolchains.md#amendment-34b)). `rakitra.toml` may not become a path to free build commands without a new decision.
- `rakitrad` binary budget of 6 MiB.

## Options considered

### A. Parser

1. **Crate `toml` with only the `std`, `serde`, `parse` features** (no `display`, no `preserve_order`). A standard TOML 1.1 parser with the built in recursion limit active. Cons: a new dependency (`toml`, `toml_parser`, `toml_datetime`, `serde_spanned`, `winnow`).
2. **A homegrown parser** for a subset of TOML. No dependency, but TOML has many forms (inline tables, dotted keys, literal strings), and a half finished parser is a source of security bugs.

### B. Shape of the schema

1. **Only keys whose features exist**, with `deny_unknown_fields`. Keys from the sketch whose features do not exist yet are refused until their milestone adds them through an amendment.
2. **Accept the whole sketch, ignore unsupported keys.** Users would think `port` or `[resources]` applies when it does not.

### C. Build commands

1. **Stay with typed steps**: `rakitra.toml` only chooses the type, Node version, whether `npm run build` runs, and the Go package.
2. **Free build commands** (for example `build = "make release"`). Needs a new helper request; postponed.

### D. How the binary type gets into a release

1. **The source is copied straight into the release** by `rakitrad` with the same copy rules as build output (entry owner equals the source directory owner, symlinks only inside, no device/FIFO/socket, size and count limits). No toolchain and no `run_build`.
2. **Through `run_build` with zero steps.** Changes the helper protocol just to copy.

## Decision

**A1, B1, C1, D1.**

### Schema (Phase 1)

```toml
[app]
build = "auto"                        # auto (default) | node | go | binary | static
start = "node dist/server.js"         # or an array: ["bin/server", "--mode", "prod"]

[node]                                # node type only
version = "22"                        # a range like engines.node
run_build = true                      # npm run build; default: if there is a build script

[go]                                  # go type only
package = "cmd/api"                   # package main; default: detected as in ADR 0012
```

- **All tables and keys are optional**, and all tables use `deny_unknown_fields`. An empty file is the same as no file. Unknown keys, including keys from the sketch whose features do not exist yet, are refused with their line and column.
- **`build`** chooses the type. `auto` runs the ADR 0012 detection (`go.mod`, `package.json`, `index.html`). The `node` and `go` types still need their marker files (`package.json` plus `package-lock.json`, or `go.mod`), because their builds use them. A `[node]` or `[go]` table for another type is refused.
- **`start`** replaces the detected start command. The string form is split on spaces, and quote or backslash characters are refused with a suggestion to use an array. The array form is used as is. In total 1 to 65 words: the program plus at most 64 arguments, the limit of the `releases` table, and at most 8 KiB for all words, so the command still fits in one 64 KiB helper frame after JSON escaping. A `start` script in `package.json` that passes the same limits runs through `npm start`. No shell: `$VAR`, `~` and globs are not expanded.
  - Program `node` or `npm` means the program from the Node toolchain, and is only allowed for the `node` type. A release program with that name goes into a directory, for example `bin/node`.
  - Other programs are relative paths inside the release (`ReleasePath`: no leading `/`, no `.` or `..`), for example `.rakitra/app` or `bin/server`.
  - The `static` type has no process, so `start` is refused.
- **`[node] version`** that does not match a pinned version is refused with a message naming the available versions, unlike `engines.node`, which falls back to the newest. The value in `rakitra.toml` is written specifically for Rakitra, so a mistake must be visible. For the same reason an empty value or an empty alternative between `||` (which npm reads as "any version") is refused.
- **`[go] package`** uses the same package name rules as the helper request (plain names: letters, digits, `._-`, separated by `/`). Every name starts with a letter or digit and does not contain `..`, so patterns such as `./...` or `cmd/api...` do not pass. The helper enforces the same rules on the build request.

### Binary type

- **Only through `rakitra.toml`** (`build = "binary"`), because there is no reliable marker file for a prebuilt program. `start` is required.
- **The program** must be a regular file (not a symlink) in the source with the executable bit. This is checked at detection, so a wrong path is visible before the deploy starts.
- **No build and no toolchain**: the source is copied straight into `releases/<id>` (D1), then the start command is recorded like the other types.

### File limits

- At most 64 KiB, read as a regular file without following symlinks, like other marker files.
- Error messages name the file, line, column and the rule broken, never the refused value.
- Fuzz target `build_config` parses arbitrary content.

## Consequences

- **New dependency**: `toml` (features `std`, `serde`, `parse`) with `toml_parser`, `toml_datetime`, `serde_spanned` and `winnow`. The `rakitrad` binary size is checked with `just budget`.
- **Other keys from the sketch** (`runtime`, `port`, `[resources]`, `[healthcheck]`, `[[domains]]`) are added through amendments to this ADR in the milestone of their feature.
- **Free build commands** need a new ADR.
- **Documents**: 06-interfaces (schema), 02-runtime (builder), ADR 0012 (amendment 3.4a about `rakitra.toml`), testing (new fuzz target).

## Amendment 5.6

Approved by the owner 2026-12-21 together with [ADR 0021](0021-zero-downtime-deploy.md).

```toml
[healthcheck]                         # only for types with a process
path = "/health"                      # GET must be 2xx or 3xx; without this table: it is enough that the port connects
```

- `path` starts with `/`, is at most 256 bytes, and only contains letters, digits and `/ . _ - ~`. Query, fragment and percent encoding are refused, so the value cannot inject anything into the request line.
- A `[healthcheck]` table without `path` is the same as no table. For the `static` type the table is refused, because there is no process to check.
- Other keys in this table are refused (`deny_unknown_fields`).
