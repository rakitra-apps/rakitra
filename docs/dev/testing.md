# Testing

## Mandatory rules

1. **All tests pass.** No merge with a failing, skipped or disabled test.
2. **Coverage of at least 95%** for lines, regions and functions, **per crate and total**. For web code: lines, branches, functions and statements at least 95%.
3. **Positive, negative and boundary.** Every behaviour has tests for success, failure (every error variant that can happen) and boundary values.
4. **Odd cases.** Every pull request includes a *case matrix* showing which categories in the [catalogue of odd cases](#catalogue-of-odd-cases) are relevant and tested.
5. **A test must be able to fail.** A test that stays green when the logic is broken is useless. Mutation testing is a gate.
6. **Test first.** For features and bugs: write the failing test, then implement. A bug fix must have a regression test that fails before the fix.
7. **Flaky means broken.** A test that sometimes fails is treated as a failure and its root cause fixed. `#[ignore]`, retries and `sleep` for waiting are not allowed.

High coverage without meaningful assertions does not count. A test that only repeats the implementation (tautological) is rejected in review.

When the tests are run (once per phase, not per pull request) is described in [order of work](code-review.md#order-of-work). Coverage and mutation targets are measured at that point.

## Test layers

"Every PR" means run locally (`just check`) before the phase is closed, and in CI for pull requests into `main` ([gitflow](gitflow.md#ci-only-for-main)).

| Layer | Tool | Location | When |
|---|---|---|---|
| Unit | `cargo test`, `#[tokio::test]` | `#[cfg(test)] mod tests` in each module | Every PR |
| Property based | `proptest` | in test modules or `tests/` | Every PR (256 cases), before a release (100,000 cases, `just long`) |
| Snapshot | `insta` | in test modules | Every PR |
| Crate integration | `cargo test` | `crates/*/tests/` | Every PR |
| Fuzzing | `cargo-fuzz` (libFuzzer) | `fuzz/` | PRs touching a parser: 5 minutes per target (`just fuzz-all`). Before a release: 1 hour per target (`just long`) |
| Mutation | `cargo-mutants` | n/a | Every PR (changed code). Before a release: the whole workspace (`just mutants-all`) |
| Concurrency | `loom`, `tokio::time::pause` | in test modules | Every PR |
| Network simulation | `turmoil` | `crates/*/tests/` | Every PR |
| Fault injection | `rakitra_core::failpoint` (feature `failpoints`, test builds only; [how to use](#fault-injection)) | `tests/failpoints.rs` per crate | Every PR |
| ACME | Pebble and `pebble-challtestsrv` | `tests/e2e/` | Every PR touching proxy or DNS |
| API | Authorization matrix; Schemathesis (property based from OpenAPI) postponed by the owner (2026-12-12) | `bins/rakitrad/src/api/matrix.rs`, table in `docs/api/authorization.md` | Every PR |
| Proxy | `h2spec` (`just h2spec`), request smuggling tests. Autobahn (WebSocket) and `testssl.sh` are run by hand once at the end of the phase, not as a gate ([ADR 0018](../adr/0018-proxy-tls.md#consequences)) | `bins/rakitra-proxy/`, h2spec harness in `tools/budget/` | Every PR touching the proxy |
| System, end to end | QEMU VM per distribution from official cloud images, 1 vCPU / 512 MB ([ADR 0006](../adr/0006-system-test-vm.md), [how to use](#system-tests)) | `tools/vm/` (`just system <image>`); not in `tests/`, so the harness coverage is measured too | PRs touching `rakitra-helper`, the runtime, proxy, installer or `rakitra-run`: the affected distributions. Before a release: all tier 1 (`just system-all`) |
| Resource budget | measure idle and loaded RSS and binary size on a static musl release build ([how to measure](../02-runtime.md#resource-budget)) | `tools/budget/` (`just budget`); not in `tests/`, because `cargo llvm-cov` does not measure coverage of paths under `tests/` | Every PR |
| Web unit and component | Vitest and Testing Library | `web/src/**/*.test.ts` | Every PR (once the web UI exists) |
| Web E2E | Playwright (light and dark, desktop and mobile) and axe | `web/tests/` | Every PR (once the web UI exists) |
| Visual | Playwright screenshots | `web/tests/visual/` | Every PR touching the UI |
| Installer | `shellcheck` and runs in VMs of every distribution | `installer/tests/` | Every PR touching the installer |

The web tests need Node and pnpm (the version `web/package.json` names, through `corepack enable`) and, for the browser tests, `pnpm exec playwright install chromium` in `web/`. `just web` runs the web gates; `just web-build` builds the pages `rakitrad` embeds. The Rust tests need neither.

### Coverage

- Rust has two gates, both at least 95% per crate and total:
  - `just shipped-coverage`: lines, regions, functions and **branches** of **shipped code only**. This is the main gate. Only nightly counts branches and honours `coverage(off)`, so this gate uses the nightly pinned in `fuzz/rust-toolchain.toml`.
  - `just coverage`: lines, regions and functions on the stable toolchain, with test code counted. This gate stays as an extra check.
- Test code is not counted in `just shipped-coverage`. Every `#[cfg(test)]` module in `src/` has `#[cfg_attr(coverage_nightly, coverage(off))]`, and its crate root has `#![cfg_attr(all(coverage_nightly, test), feature(coverage_attribute))]` (without `test` in crates that also use it on production code, for example `rakitra-pki`). Test code is full of one sided branches (the "if the test fails" branch) that add no assurance for shipped code. `coverage_nightly` is only set by `cargo llvm-cov` on nightly, so other builds are unaffected. New test modules must use the same attribute. It is also used on production functions that only wrap a library call whose failure a test cannot produce; the list is in `coverage-exclusions.toml`.
- Log arguments (`warn!`, `info!` and so on) are only evaluated when there is a subscriber. Tests that pass through a logging path use `rakitra_testkit::log::capture()` and check the log contents. In a test binary that uses `capture()`, every other test running code that logs calls `rakitra_testkit::log::init()` first, usually through a shared fixture (for example `start`). Without it, `tracing` can cache a log line as "not interesting" early in the process, and another test capturing logs loses that line (flaky).
- Web: Vitest coverage (v8) with a 95% threshold in `vitest.config.ts`.
- Coverage exclusions are only for code that really cannot be tested in a test process (for example a `main()` that only calls `run()`). The list, with reasons, is in `coverage-exclusions.toml`, and each addition needs the owner's approval.
- Thresholds may not be lowered to get a pull request through.

### Mutation testing

- `cargo mutants --in-diff` for changed code.
- **No mutant may survive** in changed code. A mutant that really is equivalent (indistinguishable in behaviour) is recorded in `.cargo/mutants.toml` with a reason.
- Security crates (`rakitra-auth`, `rakitra-crypto`, `rakitra-ipc`, `rakitra-helper`, the parser in `rakitra-proxy`, `rakitra-dns`): run over the whole crate before every release (`just mutants-all`), aiming for 100% of mutants caught.

### Fuzzing

A fuzz target is required for every parser of untrusted input:

- HTTP requests: Host header, path, other headers, chunked body (proxy)
- Routing table and proxy configuration
- IPC messages (every request and response enum)
- `rakitra.toml`, server config files, worker state files
- ACME responses and DNS provider API responses
- WireGuard configuration and messages, join tokens, client certificates
- Upload artifacts (archives): paths, sizes, symlinks
- Size and duration argument parsers (`512M`, `30s`)

The corpus is kept in the repository. Every crash found becomes an ordinary regression test before it is fixed.

The fuzz targets are in `fuzz/`, a separate workspace with a dated nightly in `fuzz/rust-toolchain.toml` ([ADR 0005](../adr/0005-fuzzing-harness.md)):

| Target | What it parses |
|---|---|
| `ipc_envelope`, `ipc_frame` | IPC payloads and frame streams |
| `helper_request` | requests to `rakitra-helper` (only the allowlist gets through) |
| `proxy_routes` | any bytes as a request to `rakitra-proxy` and as the route table the proxy keeps on disk: an accepted table has at most 10,000 routes with no duplicate host and path prefix, at most 16 upstreams per route without duplicates, a path prefix that reads back the same and matches itself, and is written back into the same table ([ADR 0017](../adr/0017-proxy-config.md)) |
| `proxy_site_path` | any bytes as the rest of a request target after a static site route: the place read is always relative and inside the release, without empty names, `.`, `..`, names starting with a dot (except `.well-known`), NUL, control characters or `\`, and at most 1,024 bytes ([ADR 0020](../adr/0020-static-sites.md)) |
| `proxy_certificates` | any bytes as a certificate message to `rakitra-proxy`: an accepted list has at most 10,000 entries without duplicate hosts, chain and private key within their length limits, the private key never appears in `Debug`, host names that become file names cannot escape the directory, and the message is written back the same ([ADR 0018](../adr/0018-proxy-tls.md)) |
| `proxy_request` | any bytes from a visitor to the `rakitra-proxy` HTTP server, with a fake app that reads requests strictly: every byte reaching the app belongs to a request the proxy wrote, with one framing and one host, and the app never waits for the rest of a request (504). hyper's debug assertions also check the order of responses |
| `helper_build` | any bytes as a build spec: every `systemd-run` line the helper composes runs as the app user in that app's build unit, without `$` or `%` other than the fixed CPU quota, and its program is only `rm`, `cp` or a program from the named toolchain ([ADR 0012](../adr/0012-builds-and-toolchains.md)) |
| `helper_fetch` | any bytes as a Git fetch spec: the `systemd-run` line the helper composes runs `git clone` as the app user in that app's build unit, without `$` or `%`, with an `https` URL and a branch never read as an option ([ADR 0011](../adr/0011-deployments-and-releases.md#amendment-35b)) |
| `helper_logs` | any bytes as `journalctl` output, cut at any point: the helper's answer fits in one frame, every message and the entry count stay within limits, and the cut point does not change the result ([ADR 0015](../adr/0015-env-file-and-app-logs.md)) |
| `run_inputs` | any bytes as env file, `mountinfo` and `/etc/passwd`: no panic, variable names not empty and without `=`, mount points always absolute, accounts never uid or gid 0 ([ADR 0039](../adr/0039-rakitra-run.md)) |
| `helper_container_unit` | any bytes as a container unit spec: the unit publishes on the host's loopback only, drops every capability not asked back, and contains only the helper's own lines ([ADR 0045](../adr/0045-container-runtime.md)) |
| `helper_unit` | any bytes as a unit spec: the unit the helper writes contains only its own lines, and `ExecStart=` reads back word for word as the requested program and arguments ([ADR 0010](../adr/0010-native-runtime-systemd.md)) |
| `core_id` | all domain IDs (`RequestId`, `AuditEventId`, `ServerId`, `ProjectId`, `EnvironmentId`, `AppId`, `DomainId`, `UserId`, `SessionId`, `ReleaseId`) |
| `core_domain` | domain values: names, hostnames, wildcards, app domains, ports, paths inside a release, start command arguments, env var names, memory, CPU, Git repository URL and branch names ([rules](../06-interfaces.md#name-and-value-rules)) |
| `db_setting_key`, `db_audit_event` | setting names and audit text |
| `api_answer` | API responses, as a client reads them |
| `api_request` | any bytes as one connection to the `rakitrad` API, with production router, limits and deadlines |
| `api_log_request` | any bytes as an app log request (query and `Last-Event-ID` header) and as a log entry: line count 1 to 200, cursors contain only what journald writes, and one entry stays one event with one data line ([ADR 0015](../adr/0015-env-file-and-app-logs.md)) |
| `webhook_delivery` | any bytes as a signed Git webhook delivery: never panics or exhausts the stack, a recognised push is JSON naming that branch, and `rakitrad` can store its ID |
| `auth_input` | any bytes as a stored password hash and TOTP secret, typed TOTP and recovery codes, and new passwords: accepted exactly when well formed, without panic |
| `build_archive` | any bytes as a `.tar.gz` archive (or a tar gzipped first): no entry is written outside the destination, every symlink created points inside, and no file carries a setuid, setgid or sticky bit ([ADR 0012](../adr/0012-builds-and-toolchains.md)) |
| `build_config` | any bytes as `rakitra.toml` in a source containing marker files of every type: detection never panics, a static site runs no process, a binary is not built and its start is a regular executable in the source, and start never has more than 64 arguments ([ADR 0013](../adr/0013-rakitra-toml.md)) |
| `cli_config` | any bytes as the CLI config file: an accepted config is written back into bytes that parse to the same config (same remotes, addresses, tokens and default) ([ADR 0016](../adr/0016-cli.md#sessions-and-the-config-file)) |
| `dns_response` | any bytes as a DNS response from a name server: terminates on every input, compression pointers only go backwards, and an accepted response stays within 4,096 bytes, 64 records and 253 byte names ([ADR 0042](../adr/0042-dns-01.md#propagation-check-against-authoritative-nameservers)) |
| `cli_remote` | any text as a remote address and name: an accepted address is shown in a form that parses to the same address, the host for `ssh` comes after `--` and does not start with `-`, and no `ssh` argument is empty or contains spaces or control characters ([ADR 0016](../adr/0016-cli.md#transport)) |
| `cli_request_framing` | any bytes as `rakitra bridge` stdin: reading all at once and byte by byte gives the same requests and errors, what is forwarded is always a prefix of the input (all of it on success), and every head is at most 16 KiB and ends with an empty line ([ADR 0016](../adr/0016-cli.md#amendment-43b)) |
| `client_sse` | any bytes as a log event stream as the CLI reads it: cut points do not change the result, no event carries data beyond the limit, and every saved id can be sent back as `Last-Event-ID` ([ADR 0016](../adr/0016-cli.md)) |
| `crypto_env` | any bytes as a sealed env var value and sealed TOTP secret: never opens without the right key and AAD, and valid text or a 20 byte secret seals and then opens back intact ([ADR 0008](../adr/0008-secret-encryption.md)) |

This needs `cargo-fuzz` and the nightly above. Debug assertions must be on (`--debug-assertions`), because the `fuzzing` feature of `rakitrad` and `rakitra-proxy` refuses to build without them. The recipes:

```sh
just fuzz-build                 # build all targets (part of `just check`)
just fuzz <target> [seconds]    # one target, default 300 seconds
just fuzz-all [seconds]         # all targets at once, default 300 seconds
just long [seconds]             # all targets for 1 hour, then proptest 100,000 cases
```

New inputs go into `target/fuzz-corpus/<target>`, so the corpus in the repository contains only chosen seeds. Interesting inputs are added deliberately, not every result of a run.

Locally, `just check` builds all targets. A pull request that touches what a target parses, `fuzz/` or `Cargo.lock` runs `just fuzz-all` (5 minutes per target, all at once, so about 5 minutes in total). Before a release, `just long` runs every target for 1 hour and then proptest with 100,000 cases (`PROPTEST_CASES`). The duration must be a whole number above 0: libFuzzer reads other values as 0, which means unlimited.

In CI (the `fuzz` job, only for pull requests into `main`), each target is built and run for 5 minutes if the pull request touches what it parses, `fuzz/` or `Cargo.lock`. A new target must be added to that job's matrix with the paths it parses; the `ci_fuzz` test in `xtask` fails if one is missing. Long runs can also be started by hand on GitHub, for example on a release branch: `gh workflow run ci.yml --ref <branch> -f long=true` (1 hour of fuzzing per target, proptest 100,000 and full mutation testing).

### System tests

Code that needs a real system (init system, nftables, cgroups, Linux users, root) is tested in QEMU VMs, not in `cargo test` ([ADR 0006](../adr/0006-system-test-vm.md)). The harness is `rakitra-vm` in [`tools/vm/`](../../tools/vm/README.md).

- `just system <image>` builds the x86_64 musl binaries, boots a pinned image (1 vCPU / 512 MB, KVM) and runs the scenarios. Available images: `cargo run -p rakitra-vm -- list` (Debian 12 and 13, Ubuntu 22.04 and 24.04, Alpine 3.25).
- `just system-all` runs all tier 1 images, before every release.
- The main scenarios:
  - `smoke`: the platform minimum (kernel 5.15 or newer, init system, cgroup v2) and that the release binaries run;
  - `deploy` (systemd images): the daemons are installed as the installer does, an app is deployed through the CLI and then reached through `rakitra-proxy` on its domain;
  - `containers` (systemd images): Podman is installed from a local apt mirror, then a container app is deployed from a registry inside the VM, redeployed and rolled back without a failed request, checked against the host's loopback, and the memory of each unit is reported;
  - `connections` (systemd images): a strict native, Podman and Docker app each reach their declared connection and nothing else of the server;
  - `managed` (systemd images): the levels of server management are kept, and for Docker and Podman a container with a volume, a network, a secret and a config, and a stack, are created, used and removed. The value of the secret must be nowhere but in the container. The services of the system are controlled at `full`;
  - `acme` (systemd images): `rakitrad` orders a certificate from Pebble (HTTP-01 and TLS-ALPN-01), the proxy redirects HTTP to HTTPS, and an early renewal is refused. The host downloads Pebble with a pinned hash and sends it into the VM, which stays without network.
  - `units` (systemd images, last): the real installer runs, then the helper, proxy and rakitrad must serve under the shipped units without ever being restarted;
  - `alpine` (OpenRC image): the host prepares a local apk mirror in the VM (index and packages from the Alpine release, signatures checked by `apk` in the VM), so the installer's `apk add` runs without network.

  New scenarios are added with the features they test (helper, runtime, proxy, installer).
- Machine needs: QEMU, `qemu-img`, the OpenSSH client, `curl` and access to `/dev/kvm` (group `kvm`). Details in the [harness README](../../tools/vm/README.md).
- The harness logic is tested with `cargo test` and takes part in the coverage and mutation gates like other crates. Whatever runs QEMU and SSH is replaced by a fake runner inside the process; real process execution is tested with small system programs (`true`, `false`, `cat`, `tail`).
- A failure is a failure: the logs of the last run are in `target/vm/logs/<image>/` (`console.log`, `qemu.log`, `session.log`) and are mentioned in the pull request report.

### Fault injection

Error paths that cannot be triggered by a real failure (a pragma SQLite refuses, an unreadable `/proc/self`, a thread that cannot be created) are tested through our own failpoints in `rakitra_core::failpoint`. Failures that **can** be triggered for real (a `DROP`ped table, a migration with broken SQL, a peer closing the connection) are tested for real, not with a failpoint.

- `failpoint::inject(name, result, make_error)` is placed between a call and its `?`. It returns the real result unless the failpoint is turned on; then it returns an error of the operation's real type. So the actual `?` and `map_err` path is exercised.
- Failpoints can only be turned on with the `failpoints` feature (`rakitra-core`, `rakitra-auth`, `rakitra-crypto`, `rakitra-db`, `rakitrad`), which is off by default. Without it, `inject` returns its result unchanged. A release build with this feature is refused by `compile_error!`.
- Tests in another crate that need special data from `rakitra-db` use the `testing` feature, which is also only for test builds and refused by `compile_error!` in release builds. Today it holds `Database::append_audit_at`, to create audit entries dated in the past or future when testing `rakitrad` retention. It is enabled only through `[dev-dependencies]`.
- Failpoints are global to a process. So their tests are in their own binary (`tests/failpoints.rs` per crate) and each test holds `failpoint::serial()`, so they cannot interfere with each other or hit other tests.
- Failpoint names have the form `<crate>.<part>.<point>`, for example `db.writer.wal` or `rakitrad.sigterm`.

The `fail` crate is not used, because it pulls in `rand` 0.8, `rand_core` 0.6 and `getrandom` 0.2. Those versions duplicate what the workspace already uses and are rejected by `deny.toml`.

For code in other crates that uses the database, `Database::fail_call(n)` (feature `testing` in `rakitra-db`, `doc(hidden)`, never in release builds) makes the `n`th read or write call fail once with `DbError::WriterStopped`, and `Database::calls_made()` counts the calls. A test runs an operation repeatedly with `n = 0, 1, 2, ...` from fresh initial state until `calls_made()` is no more than `n`, so every error arm in the caller is reached without a failpoint per point.

### Determinism

- Unit tests may not touch the real network, the system clock or the file system outside a temporary directory.
- Time is injected (a `Clock` trait) or uses `tokio::time::pause()`.
- Randomness uses a seed; the seed is printed when a test fails.
- proptest regressions (`proptest-regressions/`) are committed.
- Test resources are cleaned up with RAII (`tempfile`, guards with `Drop`).

### Authorization matrix

Its rows come from OpenAPI: every operation and every kind of caller, with the expected result. The table of expected results is in [docs/api/authorization.md](../api/authorization.md), committed and reviewed. The `api::matrix` test in `rakitrad` sends every cell and compares the answer with the table. A new operation without a row, or a row for an operation that no longer exists, fails CI. The failure message contains the rows as actually answered, so a new row is copied and then checked before committing.

- Current columns: no session, expired session, revoked session, root without a session, bearer in and outside sudo mode, and cookie with and without CSRF token.
- Columns for `viewer`, `developer`, `admin` and other projects arrive with RBAC in Phase 3.
- A cell is `ok` when the caller passes the session and permission check, whatever the answer after that (usually `404` or `400`, because the id is new). Otherwise the cell holds the 401 or 403 error code.

### Web UI

- Every component: rendering, keyboard interaction, loading, empty and error states, light and dark.
- Every page: axe without violations, full keyboard navigation, complete i18n text in every locale.
- Automatic contrast test of colour tokens ([07-web-ui-design](../07-web-ui-design.md#kontras-terukur)).

## Test names and structure

- Test names (English): `<unit>_<condition>_<result>`, for example `parse_domain_with_trailing_dot_strips_dot`, `login_with_revoked_session_returns_unauthorized`.
- Arrange, act, assert; one behaviour per test.
- Assertions compare with independently known values, not the result of calling the same code.
- Error assertions check the error **variant**, not just `is_err()`.
- Shared fixtures, fakes and proptest generators are in `rakitra-testkit`. This crate may only be a dev dependency; `just deny` fails if a crate needs it to build. It contains:
  - `PATIENCE`, `private_dir()` (a `0700` temporary directory with its uid and gid), `own_uid()`;
  - `process::Process`: runs a binary and reads its log with a deadline, sends signals, waits for exit and tests a log that is no longer read;
  - `log::init()`: installs a global collecting subscriber (once per process) so `tracing`'s interest cache is never wrong; called by fixtures and by `capture()`;
  - `log::capture()`: captures that thread's logs for the duration of a test, so a test can check that a failure really is logged. Without a subscriber, `tracing` does not evaluate log arguments at all, so they would go untested;
  - `strategy::WEIRD`, `weird_text()` and `around(limit)`: samples and generators from the odd case catalogue, and text exactly at a byte limit plus or minus one.

## Catalogue of odd cases

Use this catalogue when building a case matrix. Not every category applies to every function, but every category that **could** happen must be tested or explained as irrelevant.

### Text and strings

- Empty, only spaces, only newlines
- Very long (1 KB, 1 MB, 10 MB), exactly at the maximum, maximum plus one
- Unicode: emoji, ZWJ sequences, zero width space, RTL override (U+202E), combining marks, NFC vs NFD, homoglyphs (Cyrillic `а` vs Latin `a`)
- Null bytes, control characters, CRLF (header and log injection), tabs
- Invalid UTF-8, BOM
- Shell and template characters: `` ` ``, `$()`, `;`, `|`, `&&`, `'`, `"`, `{}`, `%s`, `${VAR}`
- Double percent encoding (`%252e%252e`), mixed encodings

### Numbers and units

- 0, -1, type maximum and minimum, overflow, underflow
- Leading zeros (`007`), scientific notation (`1e3`), hex (`0x10`), spaces (` 80`), `+` sign
- Units: `512M` vs `512MB` vs `512mb` vs `0.5G` vs `512` vs `512 M`, unknown units, negative units

### Domains, hosts, IPs

- Trailing dot (`example.com.`), uppercase, IDN and punycode, wildcard `*.`, nested wildcards
- Label of 63 vs 64 characters, total 253 vs 254 characters, label starting or ending with `-`, underscore
- IPv4 and IPv6 literals (with brackets), `localhost`, `0.0.0.0`, `::`, link local addresses, IPv4 mapped IPv6
- Host header with port, duplicate Host header, empty SNI, SNI different from Host

### Ports

- 0, 1, 1023, 1024, 65535, 65536, already in use, used by another app

### Paths and files

- `..`, absolute paths, symlink to `/etc`, symlink loop, hard link
- File swapped between check and use (TOCTOU)
- Names containing newlines, spaces or Unicode, very deep, empty file vs missing
- Wrong permissions, wrong owner, full disk, no inodes left, read only filesystem, `/tmp` with noexec
- Archives: zip slip, symlinks inside the archive, decompression bomb, duplicate entries

### Time

- DST, leap seconds, different time zones, clock going backwards (NTP correction), clock jumping far ahead, year 2038
- Certificate or token expiring this very second, expiring during a request, not yet valid
- TTL 0, negative TTL, very large TTL

### Network

- Connection dropped midway, very slow client (slowloris), partial response
- DNS failing, slow or returning many records, IPv6 only server
- TLS handshake failure, invalid upstream certificate, redirect loop
- Main unreachable for hours and then back, network partition, duplicated or out of order messages
- Third party rate limits (ACME, DNS APIs), repeated 5xx responses

### Concurrency

- Two deploys of the same app at once, deploy and rollback at once
- Two admins changing the same setting, double submit
- A resource deleted or renamed while in use
- SIGTERM, SIGHUP or SIGKILL at every step of a multi-step operation, power loss (fault injection)

### Resources

- Out of memory, memory almost full, CPU at 100%, fork bomb in an app, out of file descriptors
- Very large logs, thousands of apps, domains or env vars, a 1 MB env var

### Data and serialisation

- JSON with duplicate keys, very deep nesting, huge numbers, unknown fields, wrong types, `null` vs missing field
- TOML with duplicate tables, mixed types
- Corrupt database, migration failing halfway, corrupt worker state file
- Different IPC protocol versions between two binaries

### Security

- No session, expired or revoked session, wrong role, resource of another project (IDOR)
- CSRF, session fixation, token replay, token used twice, brute force, timing attacks
- Request smuggling, header injection, open redirect
- SSRF through webhook, Git or backup URLs (`file://`, `http://169.254.169.254`, `http://localhost`, DNS rebinding)
- Malicious Git repository: submodules, hooks, symlinks out of the repository, very large files
- Path traversal in static file serving

### Environment

- Unknown distribution, kernel without Landlock, cgroup v1, no nftables
- ufw or firewalld active, SELinux or AppArmor enforcing
- Non UTF-8 locale, missing `HOME`, odd hostname, no swap
- x86_64 and aarch64
