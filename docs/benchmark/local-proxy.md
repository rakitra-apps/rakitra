# Proxy: early measurements on a local machine (10.7a to 10.7d, partial)

Date: 2026-12-25. Script: [tools/bench/proxy.sh](../../tools/bench/proxy.sh) (needs `oha`, Go for the upstream, and a test certificate from `openssl`).

## Limits of these numbers

- **Not a VM.** The release build of `rakitra-proxy` (5.7 MiB) ran directly on the host, pinned to 1 core (`taskset -c 0`) and limited with `MemoryMax=512M`. The upstream (Go, 1 KiB per response) ran on cores 4 and 5, `oha` on cores 8 to 13. One machine with 14 cores; absolute numbers are not comparable to a VPS.
- Only the proxy was measured. `rakitrad`, the helper, builds and deploys were not.
- Idle lasted only 2 minutes (the roadmap target is hours). The 12-hour soak, chaos and deploy load were not done in this run.
- All load came from one IP (127.0.0.1), so the limit of 256 connections per IP applies.
- Other platforms were not measured here. See [comparison](comparison.md) for that.

## Results

| Profile | Load | Result (3 rounds where stated) |
|---|---|---|
| Idle | 120 seconds without traffic | RSS 5.4 to 5.6 MiB; 1 thread; 13 file descriptors; about 15 voluntary context switches per 120 seconds (roughly 0.12 wakeups per second) |
| Minimal | 100 rps, 10 connections, 30 seconds | 100 rps, 100 % success; p50 0.73 to 0.95 ms, p95 0.83 to 1.11 ms, p99 0.90 to 1.18 ms; RSS 7.8 MiB |
| Medium | 200 connections, no rate limit, 30 seconds | 26.9 to 27.9 thousand rps, 100 % success; p50 4.9 to 5.6 ms, p95 17.9 to 26.0 ms, p99 42 to 53 ms; RSS rose to 22.2 MiB |
| Extreme | 10,000 concurrent connections, 30 seconds | 2.6 % success: 256 connections served, the rest refused by the per IP limit (handshake closed). No crash, RSS stayed at 22.2 MiB |
| Extreme | 20,000 connections, 30 seconds | 1.3 % success, same behaviour; no crash and no memory spike |
| Recovery | 100 rps after the extreme load | 100 % success, p50 0.94 ms |

## Findings

1. **The proxy RSS is 22.2 MiB after 200 active connections** (peak 22.6 MiB) and does not fall while idle. This matches what [02-runtime](../02-runtime.md) already records: the 15 MiB budget applies to typical load, and 192 concurrent HTTP/2 requests already reach 18.6 MiB. Under medium load the budget is exceeded by about 50 %, bounded by the connection limits rather than by the budget. The idle baseline (5.6 MiB) and minimal load (7.9 MiB) are under budget. Memory that does not return after load is a candidate for improvement (allocator) and has not been investigated.
2. Degradation under too many connections is graceful: the proxy refuses them, does not pile up memory, and recovers at once.
3. One core handles about 27 thousand TLS requests per second to a local upstream.
