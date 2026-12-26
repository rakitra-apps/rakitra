# M10 security findings

Detailed notes for each test. The summary, the remaining risks and what has not been tested are in the [Phase 1 report](phase-1-report.md).

## Completed

| Step | Result |
|---|---|
| 10.6a Dependencies | `cargo audit` (249 crates) and `cargo deny` are clean. The repository has no `package.json` and no npm dependencies yet (the web panel does not exist), so a pnpm audit does not apply until the UI is added. |
| 10.4 Security review | No high confidence findings. |
| 10.4 Code review | Two important findings and six nits, all fixed. |
| 10.6b Seccomp | The allowlist was read syscall by syscall. **Finding:** `clone3` was not on the allowlist, so a process that created a thread through a modern glibc was killed (`SIGSYS`) instead of being answered with `ENOSYS`. Fixed, with a test that failed before the fix (`an_app_can_still_start_a_thread_under_the_filters`). |
| 10.6b Landlock | The rules were read. No gap found. See the design notes below. |

## Design notes (not defects)

- `/tmp` and the app data directory are writable and executable (Landlock `from_all`).
- Landlock only restricts TCP `bind`. Outgoing TCP connections are not restricted, so an app can reach the loopback port of another app.
- A renewed worker certificate leaves the old one valid until it expires (ADR 0038).
- Accepted DNS-01 limits: a TXT record left over after a timeout, only the first page of zones, and RFC 2136 and acme-dns credentials that are not checked when added.

## Proxy penetration test (10.6c), debug build in the local lab

The scripts are in `tools/pentest/`. The proxy ran as a normal user with one self-signed certificate and two fake upstreams.

| Tool | Result |
|---|---|
| `testssl.sh` | TLS 1.2 and 1.3 only. All ciphers are AEAD with forward secrecy, X25519MLKEM768 is offered. Not vulnerable to Heartbleed, CCS, ROBOT, CRIME, BREACH, POODLE, SWEET32, FREAK, DROWN, LOGJAM, BEAST, LUCKY13 or RC4. HSTS for one year, no `Server` banner. A handshake without SNI is refused (on purpose). |
| Smuggling (`smug.py`, 40 cases over TLS) | No smuggling. CL+TE, obfuscated TE, a duplicate, negative, `+4` or `0x4` CL, obs-fold, bare CR, NUL, a duplicate or missing Host, HTTP/0.9 and an overflowing chunk all get 400. Hop-by-hop headers are removed, a forged `X-Forwarded-For` is replaced, an h2c upgrade is dropped, TRACE and CONNECT get 501, more than 100 headers get 431. |
| `slowhttptest` (slowloris, slow body, slow read) | The limit of 256 connections per IP works (256 connected, 744 closed). Slow connections are cut after about 40 seconds. A client from another IP is still served while one IP is at its limit. |
| Autobahn (247 cases, 9.\*, 12.\* and 13.\* excluded) | 229 OK, 14 non-strict, 3 informational, 1 failed (`7.1.5`, the close code comes from the Python upstream server; the proxy is only a byte tunnel after `101`). |
| HTTP/2 (`h2atk.py`, `pingflood.py`) | Rapid reset: the connection is closed after about 859 streams. CONTINUATION flood: closed at about 765 KiB. PING and SETTINGS floods: backpressure, flat RSS. With 2,000 open streams and 60 KB of headers the proxy stays up. |

Two informational deviations, neither of them a gap: a request with LF and no CR is accepted (the proxy re-serializes it, so the upstream always sees a clean request), and lowercase methods are forwarded. The RSS of the **debug** proxy rose from 13.8 to 20.2 MB under attack. Numbers for release builds are measured in part E of the plan.

## API penetration test (10.6d), Unix socket, debug rakitrad

`tools/pentest/api_ns.sh` runs rakitrad in a user namespace with a fake root (the first owner can only be created by root on the socket). 30 checks passed. The script reports 7 "failures" that are wrong expectations in the script, not defects: 409 because an owner already exists, and one NUL and one space in a URL that the client or the server rejects with 400.

- The first owner can only be created by root on the socket. A second user without a session is refused (409).
- Forged tokens (last character changed, truncated, empty, garbage, NUL) and Basic auth get 401 or 400.
- An unknown user and a wrong password give the same answer (401) and take the same hashing time (208 ms against 206 ms), so accounts cannot be enumerated.
- Brute force: from the fifth attempt on, the answer is 429 with `Retry-After`. The real owner is refused too during that window (throttling is per source, as designed).
- Input: an unknown field gets 400, non JSON 400, an array 400, a 5 MB body is refused, JSON nested 100,000 levels gets 413, and SQL injection in the user name has no effect.
- Paths: `..`, `%2e%2e`, `%00`, a 10 KB path and traversal to `/etc/passwd` get 404. TRACE, CONNECT and PATCH get 405.
- The session cookie `__Host-rakitra-session` is `Secure; HttpOnly; SameSite=Strict`. A write without a CSRF token gets 403 `csrf_failed`, and one from a foreign Origin gets 403.
- Logout (204) revokes the token at once (401).
- Session fixation: a cookie planted by an attacker is replaced at login, and the planted cookie is answered with 401.
- TOTP (`totp_pentest.py`, 13 of 13 passed): a wrong code gets 422, a password alone gets 401 `second_factor_required`, the confirmation code cannot be replayed, each code works once, stale codes are refused, recovery codes work once, reauthentication needs the second factor, and repeated guesses get 429.
- IDOR and roles: the authorization matrix (`bins/rakitrad/src/api/matrix.rs`) passes in `cargo test --workspace`.
- The web panel does not exist yet. What was tested is the panel API. Webhook signatures are only covered by unit tests and fuzzing.

## Real defects found in this session

- Seccomp: `clone3` was not on the allowlist, so an app that created a thread through a modern glibc died with `SIGSYS` (commit `3b803b5`, with a regression test).
- The test `a_worker_replaced_by_one_of_the_same_name_is_sent_its_own_table` had a race: it failed about one time in three when `watch` ran between `add_server` and `add_domain`. Fixed with `RoutesChanged::notify`.
- `rakitra-run` failed on servers with mounts below `/dev` (for example `/dev/pts`): after the private `tmpfs` covered `/dev`, sealing still tried to read the covered mount. Found by `just system-all`. It had been in `develop` since M8. It failed closed (the job was refused rather than run without isolation). Fixed.
- The DNS record handle was limited to 256 bytes, shorter than the longest name, so DNS-01 always failed for long hosts. Fixed (600 bytes).
- `rakitra-proxy` never started under the systemd unit from the installer (debian-12, systemd 252, kernel 6.1): with `RestrictSUIDSGID=yes`, systemd answers `openat2` with `ENOSYS`, and static sites are opened with `openat2`. This slipped past `just system-all` because the other scenarios start the daemon through `systemd-run`, not through the shipped unit. Found while preparing the benchmark. It is not present in `v0.1.0`. Fixed by removing the directive from the proxy unit **only**. Guarded by `packaging/check.sh` and the `units` system test scenario.
- A consequence of that fix: a compromised proxy could create a setuid file in its state directory, which another local user could run to get the `rakitra-proxy` uid (including the TLS private keys), without root. Closed with a state parent owned by `root:rakitra-proxy` with mode `0750` and the state in `/var/lib/rakitra-proxy/state` ([ADR 0017](../adr/0017-proxy-config.md)). On the bench VM, the other persistent directories that the proxy sandbox can write are on `nosuid` mounts or inside `PrivateTmp`, which other users cannot enter. This was judged from modes, owners and mount options, not tested with an exploit. On OpenRC (no sandbox) `/tmp` stays open, as it does for any other service.

## Findings from reviews 10.4c and 10.4d (launcher, CLI, daemon)

Fixed, each with a test:

- `rakitra setup` did not show the TOTP recovery codes it created.
- An upgrade on a worker reinstalled the main role.
- The hardening firewall blocked DHCPv6 replies.
- The Node and Go runtimes died with `SIGSYS` on calls they only probe (`io_uring_setup`, `pidfd_*`), and `/dev/fd`, `stdin`, `stdout` and `stderr` were missing in the OpenRC sandbox.
- On OpenRC the app data directory was not created, `rakitra-run` was not installed, logs were not rotated while nobody read them, and child processes of an app survived when the app was stopped.
- A deployment to a worker failed if the main server had just been restarted.
- One slow client could hold every read slot for webhooks and joins.
- `worker_secrets` (not used yet) sealed with the app id, while the worker opens with the app name.

Accepted as limitations:

- Node cannot be built or run on Alpine (the musl toolchain was deferred to M8).
- The OpenRC sandbox has no `/dev/shm`.
- Four or more deliberately slow addresses can still make webhooks and joins answer 503 while they are sending. Bodies are limited in time and size.

## Last round: CLI and crates not yet reviewed

Fixed, each with a test:

- An app environment on a worker larger than about 18 KiB did not fit in one 64 KiB frame: the deployment failed and the whole worker channel was dropped (ADR 0031, channel protocol 9).
- `rakitra server add` printed the join token from the daemon without filtering terminal control characters.
- `--json` errors passed C1 and bidi characters from the daemon to the terminal.
- One giant cell made a CLI table use many times the size of the response in memory.
- A worker installed with `--no-start` could become a main server when upgraded without `--role`.

Not changed:

- While a deployment is held back (at most 90 seconds), a failing cleanup is retried every second and fills the log.
- Successful `--json` output is printed as received, as ADR 0016 says.

## Memory safety (10.6g) and secret leaks (10.6f), static checks

- There is no `unsafe` block in `bins/`, `crates/` or `tools/`. `unsafe_code = "forbid"` is set on the workspace and every crate inherits it (`[lints] workspace = true`), with no `allow` or `expect` for that lint. The guarantee applies to Rakitra's own code. Third party dependencies (rustls, aws-lc-rs, rusqlite, hyper and others) use `unsafe` and are not covered. Sanitizer results are below.
- There is no `println!`, `eprintln!` or `dbg!` in production code. Log messages that mention `token`, `password` or `key` contain only ids and error kinds, never the values. `Debug` for `SessionToken` and its hash is written by hand (redacted).
- The rakitrad log from the API penetration test (sign-in, forged tokens, brute force) contains no session token and no password.
- No value that looks like a secret is embedded in any `.rs`, `.toml`, `.sh` or `.md` file.
- Not tested dynamically in this pass: crash dumps, an app's `/proc/<pid>/environ`, and the contents of backups. See the next section.

## Isolation (10.6b) and secret leaks (10.6f) on a VM

`tools/pentest/vm_isolation.sh`, run on a Debian 12 VM set up with the installer (2026-12-25). All checks passed.

- Only root can read the master key and the app env files. Only rakitrad can read the database, and only the proxy can read the proxy state and sites. An app cannot enter another app's directory, write its own release, or open any Rakitra socket. Each socket accepts only the intended user.
- rakitrad and apps run without capabilities. The proxy has only `CAP_NET_BIND_SERVICE`. All three have `no_new_privs` and seccomp. The helper runs as root (on purpose) with seccomp and a reduced capability set.
- A marker value in an env var reaches the app, cannot be read by another user through `/proc/<pid>/environ`, and does not appear in process arguments, the journal, `/var/log`, the database, the state or a release. The same holds for passwords and session tokens.
- `SIGSEGV` on the three daemons produces no core dump. **Finding 🟢:** the soft core limit was already 0, but the hard limit was `unlimited`, so a process could raise it itself. The systemd units now set `LimitCORE=0` and the OpenRC scripts `ulimit -c 0`.
- Database backups are only made before a migration and are copies of the database, where secrets are sealed. A fresh install has no backup, so this was not checked separately.
- On Alpine, the services were shown to start with the new `rc_ulimit`, but the limit values were not measured.

## AddressSanitizer (10.6g)

Run on 2026-12-25 with `nightly-2026-12-08`, the whole workspace (`--lib --bins --tests`, all features), x86_64.

| Run | What was instrumented | Result |
|---|---|---|
| 1 | Rust code, LeakSanitizer on | 4,845 tests passed, no memory errors; leak reports in 5 test binaries |
| 2 | Rust and C code (SQLite and aws-lc, `CFLAGS=-fsanitize=address`), LeakSanitizer off | 4,845 tests passed, no memory errors |

- Every leak block in run 1 was traced to an allocation in test code (`String::leak` and `Box::leak` used to create a `&'static str`) or in the development tool `tools/vm`, which is not released. None comes from a production code path.
- The fuzzing of 10.4b (29 targets for one hour each, with the ASan built into cargo-fuzz) found nothing.
- Miri was not run. Miri mainly checks `unsafe` code, and Rakitra has none. `unsafe` inside dependencies is therefore only covered by the ASan and fuzzing runs above, along the paths the tests exercise.
- ThreadSanitizer and the aarch64 architecture were not tested.

## Multi-server on VMs (10.6e, 10.1c)

`tools/lab/multi.sh`: one main server and two workers (Debian 12, 1 vCPU, 512 MB), set up with the installer.

- **Defect 🔴 (function, not a security gap):** deploying to a worker always failed (`helper_failed`). The agent put the env file in `/var/lib/rakitra-agent/env-staging`, while the helper unit from the installer always read `/var/lib/rakitra/env-staging`. Fixed: the installer sets `--env-staging-dir` according to the role (systemd and OpenRC), checked by `packaging/check.sh`. Earlier VM tests never deployed to a worker.
- **Defect 🟡 (security):** deleting an app on a worker never stopped its unit. The list of units was taken from the worker, but the removal was sent to the main server because the app row was already gone. The app kept running with its env file (which holds secrets) on the worker, and the helper refused to delete its directory (`InUse`) again every minute. Fixed in `forget()`; the regression test failed before the fix.
- **Defect 🟡 (security, availability):** an old worker channel stayed open after a new channel replaced it. One leaked worker certificate could open 256 channels, keep them alive with pings and block every other worker (it needs a valid certificate and exposes no data). Fixed: a replaced session ends; the regression test failed before the fix.
- **By design, worth knowing:** `server remove` is a revocation (ADR 0026). If it runs while cleanup is still pending, the removed worker keeps running whatever it has. The installation guide now warns about this.
- A join only works while the panel is public. The guide and the output of `rakitra server add` now say so. After the panel goes back to private, the agent channel keeps working and the apps on both workers answer 200.

Final results (2026-12-25), all passed:

| Attack or disturbance | Result |
|---|---|
| Join while the panel is private | not answered |
| A forged, broken, twice used or older than 15 minutes join token | 401; repeated guesses get 429 |
| Agent channel without a certificate, self-signed, from another CA, or with the certificate of a removed server | refused |
| TLS 1.2, early data (replay) | refused; early data is not offered |
| A hostile worker with a valid certificate: a 4 GiB frame, garbage bytes, a reply without a request, a message that only the main server sends, a second channel | channel closed; the main server keeps answering |
| Removing a worker that has apps | refused |
| Removing a connected worker | channel closed, not reconnected within 20 seconds |
| Deploy over a 200 ms ± 50 ms path with 10 % loss | live |
| Deploy over a 500 ms ± 100 ms path with 30 % loss | live (65 seconds; 14 seconds without the disturbance) |
| Partition between main and w1 | the app keeps serving, deploys are refused, recovery once the network returns |
| `rakitrad` restart, w1 reboot | the app answers, the worker reconnects |

The network disturbances were applied with `tc netem` on the traffic from w1 to the main server. These are VMs on one computer, not a real network between servers.
