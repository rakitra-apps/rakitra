# Phase 1 security report

Date: 2026-12-25. Covers the code on the M10 branch, before the `v0.2.0` release. Details of each test are in [m10-findings](m10-findings.md).

## Limits of this report

Read this section first. It says what the results below do not prove.

- There has been no third-party audit. All reviews were done by the same party that wrote the code.
- All testing happened on one computer, with local processes and virtual machines. No server on the internet, no real network between servers, and x86_64 only.
- The proxy and API penetration tests used debug builds.
- Mutation testing was skipped by decision of the owner.
- The web panel does not exist yet, so it was not tested.

## What was tested

| Area | Method | Result |
|---|---|---|
| Dependencies | `cargo audit`, `cargo deny` | clean |
| Code review | security review, code review, and a review of each module | important findings fixed |
| App isolation | Debian 12 VM: file permissions, sockets, capabilities, seccomp, `/proc` | all checks passed |
| Proxy | `testssl.sh`, request smuggling, slowloris, Autobahn, HTTP/2 floods | no smuggling and no known TLS vulnerability |
| Panel API | brute force, TOTP, session fixation, CSRF, IDOR, injection, traversal | no findings |
| Multi-server | join tokens, mTLS, replay, a hostile worker, network partition | two defects found and fixed |
| Secret leaks | logs, journal, process arguments, core dumps, database | one 🟢 finding (core dumps), fixed |
| Memory safety | zero `unsafe`, AddressSanitizer, fuzzing of 29 targets for one hour each | no memory errors |

## Security findings that were fixed

| Finding | Severity |
|---|---|
| Old worker channels stayed open: one leaked worker certificate could take all 256 channel slots | 🟡 |
| Deleting an app on a worker did not stop its instances, and the secrets stayed there | 🟡 |
| One slow client could hold every read slot for webhooks and joins | 🟡 |
| The hardening firewall blocked DHCPv6 replies | 🟡 |
| Upgrading a worker without `--role` could turn it into a main server with its own master key | 🟡 |
| `rakitra server add` and `--json` errors passed terminal control characters from the daemon through | 🟢 |
| A service process could raise its own core dump limit | 🟢 |

Functional defects found during testing are listed in [m10-findings](m10-findings.md). Examples: deploying to a worker always failed, the proxy did not start under the unit shipped by the installer, and threads died under seccomp.

## Memory safety guarantee

Rakitra's own code contains no `unsafe` block, and `unsafe_code = "forbid"` keeps it that way.

This guarantee does **not** cover dependencies such as rustls, aws-lc-rs, SQLite and hyper, which use `unsafe` or C. Dependencies are only covered by AddressSanitizer and fuzzing, and only along the paths those runs exercised. Miri and ThreadSanitizer were not run.

## Remaining risks

| Risk | Explanation | What you can do |
|---|---|---|
| An app can connect to another app's loopback port | Landlock only restricts `bind`. Outgoing TCP connections are not restricted. | Do not run apps that do not trust each other on the same server. Apps should authenticate their callers. |
| A removed worker keeps running | `server remove` withdraws trust. It does not shut the machine down. | Delete its apps while the worker is still connected, or wipe that server. |
| An old worker certificate stays valid until it expires | Renewal does not revoke it ([ADR 0038](../adr/0038-worker-certificate-renewal.md)). | If a worker key leaks, run `server remove` and join again. |
| The panel must be public during a join | Private mode answers nothing. | Switch back to private after the join. |
| The worst HTTP/2 attack uses far more RAM than the budget | 195 MiB measured with 1,000 connections that never read the response. | A 512 MB server still has room left, but apps feel the pressure. |
| The per-IP limit is shared behind one NAT | 256 connections per address. | Plan for this if all visitors arrive through one load balancer. |
| Four or more slow addresses can make webhooks and joins answer 503 | Only while they are sending. | Limit them in your firewall. |
| The proxy runs without `RestrictSUIDSGID` | That directive stops the proxy from starting. The gap is closed through directory ownership, which was not tested with an exploit. | Nothing to do. |
| OpenRC has no sandbox comparable to systemd | Services run with fewer restrictions. | Choose a systemd distribution when you can. |
| DNS-01 limits | A TXT record can remain after a timeout. RFC 2136 and acme-dns credentials are not checked when added. | Check the zone and the credentials. |

## Not yet tested

- aarch64.
- BIND or Knot, and real DNS provider accounts, for DNS-01.
- The rlimit values on Alpine.
- Long running load (soak) for resource leaks. A 12 hour soak was not run (90 minutes were) and is not planned, see [step 10.7](../roadmap/fase-1.md#e--resilience-and-resources-107).

To report a vulnerability, follow [SECURITY.md](../../SECURITY.md).
