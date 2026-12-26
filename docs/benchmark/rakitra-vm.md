# Rakitra on a 1 vCPU / 512 MiB VM (10.7)

Measured on 2026-12-26 in the [lab](lab.md) with [tools/bench/vm.sh](../../tools/bench/vm.sh): Debian 12, `rakitrad`, `rakitra-proxy`, `rakitra-helper`, one static site (`site.lab`, about 5 KiB) and one test application (`app.lab`). Governor `performance`, load tool `oha` on host cores 8 to 13, plain HTTP traffic (no TLS).

## Limits of these numbers

- One machine runs both the VM and the load tool, so absolute numbers are not comparable to a VPS.
- HTTPS is not measured here. TLS measurements are in [local proxy](local-proxy.md).
- The test application is single threaded. The `app.lab` numbers under heavy load (504, p99 in seconds) also reflect the limit of that application, not only of the proxy.
- The proxy allows 256 connections per address and 1,024 in total. Load from one address with 1,000 or more connections is mostly refused on purpose.
- At 10,000 connections from 40 addresses, only 13 to 29 of the 40 load sources produced a summary. The success percentage on that row covers only the sources that reported, so it looks better than reality.
- The comparison with other platforms is in [comparison](comparison.md).

## Load

Three rounds per row, except extreme load from one address (one round). Each round lasts 30 seconds.

| Profile | Target | rps | Success | p99 |
|---|---|---|---|---|
| Minimal: 100 rps, 10 connections | static | 100 | 100 % | 0.46 to 0.50 ms |
| Minimal | application | 100 | 100 % | 0.51 to 0.53 ms |
| Medium: 200 connections | static | 23,952 to 24,281 | 100 % | 13.3 to 13.4 ms |
| Medium | application | 8,533 to 11,432 | above 99.9 % (91 responses were 502 or 504) | 16.2 to 17.1 ms |
| Extreme, 1 address, 1,000 connections | static | 29,061 | 65 % | 21 ms |
| Extreme, 1 address, 1,000 connections | application | 28,036 | 24 % | 1.0 s |
| Extreme, 1 address, 10,000 connections | static | 55,322 | 12 % | 0.44 s |
| Extreme, 1 address, 10,000 connections | application | 21,707 | 26 % | 1.0 s |
| Extreme, 40 addresses, 1,000 connections | static | 19,497 to 21,663 | 100 % | 59 to 65 ms |
| Extreme, 40 addresses, 1,000 connections | application | 5,184 to 7,168 | 98.5 to 99.1 % | 5.0 s |
| Extreme, 40 addresses, 10,000 connections | static | 20,765 to 24,403 | 93 to 94 % | 67 to 72 ms |
| Extreme, 40 addresses, 10,000 connections | application | 6,979 to 7,227 | 79 to 80 % | 8.9 to 10 s |

On the two extreme rows from one address, rps includes refused connections.

Other results:

- A 1 GiB request body to the application: a 200 response in 0.37 seconds (virtual network, not a real one).
- 2,000 connections with half sent headers: a normal request at second 15 was answered with 200, and no slow connection was still open after 60 seconds.
- After all the extreme load, both sites answered immediately and 100 rps was back to 100 % success.
- No OOM kill and no failed unit.

## Memory

| Component | RSS when idle | Peak RSS | Budget |
|---|---|---|---|
| `rakitra-helper` | 1.4 MiB | 1.4 MiB | 3 MB |
| `rakitrad` | 9 to 12 MiB | 22.8 MiB | 30 MB |
| `rakitra-proxy` | 3 to 4 MiB | 17 MiB (1 address), 57 MiB (40 addresses) | 15 MB |

The proxy peak exceeds 15 MB under extreme load. The budget applies to the load defined by `just budget`, and the higher numbers for attack load are already recorded in [02-runtime](../02-runtime.md). After the load, RSS went back to 3 to 10 MiB. The VM still had about 380 MiB of `MemAvailable` in every snapshot.

## Chaos (10.7f)

| Disturbance | Result |
|---|---|
| `kill -9` on `rakitrad` or `rakitra-helper` | Sites keep answering |
| `kill -9` on `rakitra-proxy` | Recovered in 1.25 seconds |
| `kill -9` on an application | Recovered in 1.30 seconds |
| Disk full | Sites and applications still return 200; a deploy fails with `rakitrad failed to answer` |
| Out of memory | The memory hog was killed (1 OOM kill); sites keep answering. The only failed unit recorded was the scope of the hog |
| `systemctl restart rakitrad` during a deploy | The running deployment is recorded as `failed (interrupted)`; the next deploy goes live |
| Reboot | Recovered on its own |
| Three deploys and then one rollback at 500 rps (10.7g) | 45,000 of 45,000 requests succeeded, p99 0.85 ms; every deployment and the rollback went live |

The CLI message on a full disk does not say that the disk is full.

The deploys in this test use a ready made binary (`build = "binary"`). Compilation load is measured in the next section.

## Builds under load (10.7g)

A small Go application (only `net/http`) was compiled on the VM. The first build, including the toolchain download, took 55 seconds. Then three more builds (14 to 15 seconds each) and one rollback ran while the application being replaced received 500 rps.

| Result | Value |
|---|---|
| Requests during the builds and the rollback | 40,000 of 40,000 succeeded |
| p99 | 0.42 to 0.99 ms |
| Version after each build and rollback | v2, v3, v4, then back to v3 |
| Lowest `MemAvailable` | 351 MiB |
| OOM kills, failed units | 0 |

The load was sent in 20 second chunks, so there are very short gaps between chunks that were not measured. The test application is small. A project with many dependencies, or a Node build, will use more memory and time.

## Idle (10.7a)

Three windows of 20 minutes without traffic, 1 hour in total.

| Component | RSS | File descriptors | Wakeups per second | CPU time in 1 hour |
|---|---|---|---|---|
| `rakitrad` | 11.6 MiB, stable | 24, stable | about 2 | 0.26 seconds |
| `rakitra-proxy` | 3.0 to 3.2 MiB | 13, stable | about 0.2 | 0.04 seconds |
| `rakitra-helper` | 1.3 MiB, stable | 11, stable | 0 | 0 |

No growth in memory or file descriptors. One hour is too short to see things that happen once a day, such as certificate renewal.

## Soak (10.7e)

Load without a rate limit, 50 connections to the static site and 50 to the application at the same time, in nine chunks of 10 minutes (90 minutes). Snapshots were taken between chunks.

| Target | rps per chunk | p50 | p99 | Requests | Status |
|---|---|---|---|---|---|
| static | 11,865 to 12,226 | 4.0 to 4.1 ms | 6.25 to 6.39 ms | 64.8 million | all 200 |
| application | 5,150 to 5,340 | 9.4 to 9.8 ms | 11.25 to 11.72 ms | 28.2 million | all 200 |

The only errors are requests still in flight when a chunk ended (about 50 per chunk, cancelled by the load tool).

| Component | RSS between chunks | File descriptors |
|---|---|---|
| `rakitrad` | 11.6 MiB, stable since the first chunk | 24 |
| `rakitra-proxy` | 2.9 to 3.2 MiB (peak 7.6 MiB) | 13 |
| `rakitra-helper` | 1.3 MiB | 11 |

`MemAvailable` stayed around 393 MiB, with no OOM kill and no failed unit. No sign of a leak.

**This is not 12 hours yet.** The target of 10.7e is a 12-hour soak. Only 90 minutes were run, so a slow leak or slow fragmentation cannot be ruled out.

## Acceptance test (10.2)

A clean 1 vCPU / 512 MB VM, installed from the release layout (`tools/lab/multi.sh accept <image>`, 2026-12-26).

| Distribution | Node on main | Node on worker | Static on main | Peak `rakitrad` | Peak `rakitra-proxy` | `rakitra-helper` |
|---|---|---|---|---|---|---|
| Debian 12 | passed | passed | passed | 25.3 MiB | 5.0 MiB | 1.4 MiB |
| Ubuntu 24.04 | passed | passed | passed | 25.6 MiB | 5.0 MiB | 1.4 MiB |
| Alpine 3.25 | not supported | not supported | passed | 23.1 MiB | 3.3 MiB | 1.4 MiB |

The `rakitrad` peak comes from sign in: Argon2id uses 12 MiB, and sign ins are handled one at a time. On Debian 12 the peak per operation is 26.2 to 26.6 MiB during sign in, 14.7 MiB during reads, and 14.7 MiB during a static upload and deploy. All are under the 30 MiB budget ([ADR 0019](../adr/0019-acme.md)). Raw data: [acceptance.txt](rakitra-vm/acceptance.txt).

## Raw data

[load.txt](rakitra-vm/load.txt), [idle.txt](rakitra-vm/idle.txt), [soak.txt](rakitra-vm/soak.txt), [chaos.txt](rakitra-vm/chaos.txt), [builds.txt](rakitra-vm/builds.txt). Times inside are UTC.
