# 0034 · One proxy per server: routes and certificates are sent over the channel

- **Status**: Accepted
- **Date**: 2026-12-23
- **Proposed by**: project maintainers
- **Approved by**: owner, 2026-12-23 (the M7 plan, with the instruction to continue with the c-1 to c-4 split)

## Context

After c-2 ([ADR 0032](0032-deploy-target.md)) an app can run on a worker, but the route table on the main server still pointed the app's live port at `Loopback(port)`. That port belongs to the worker: on the main server it goes the wrong way, or happens to hit another app. Web visitors also arrive at the worker's IP when the app domain's DNS points there, so the worker needs its own proxy with its own table and certificates.

## Decision

1. **One `rakitra-proxy` per server.** An app's route table and certificates only exist in the proxy of the server where the app runs. `ServedDomain` holds `worker` (the app server if its role is worker, otherwise empty); `Scope::Home` holds domains without a worker and the panel domain, `Scope::Worker(id)` holds the app domains on that worker and nothing else. This also closes the c-2 gap: the main table no longer contains ports belonging to a worker.
2. **A relay on the channel** (message version 6): `proxy` and `proxied`, a request and reply pair like `call` and `work`. The main server sends the same `ProxyRequest` it sends to a local proxy; the agent forwards it to `rakitra-proxy` on its machine through the same socket (`--proxy-uid`, `--proxy-socket`, owner uid checked) and answers `answered`, `unavailable` (no proxy, or no answer within 30 seconds) or `busy` (the agent's concurrency limit). The agent does not interpret the content.
3. **One sender per connected worker.** A task on the main server checks every 5 seconds which workers are connected, runs a `Sender` with `Scope::Worker` for each new one, and stops those that dropped or were replaced. This sender uses the same code as the local one: the table is sent on changes and on every period, and certificates the proxy does not have yet are sent after it. A worker that reconnects gets a new sender that sends everything again; the table revision starts from 1 and the proxy accepts any revision.
4. **Certificates and keys.** The main server opens the certificate private key from storage and sends it as plain PEM over the mTLS channel to the worker's proxy, as it does to the local proxy. The key is not resealed to the worker box key because the path is already mTLS and the proxy stores it in plain form on its own disk ([ADR 0018](0018-proxy-tls.md)). The honest guarantee: a worker holds private keys only for the domains of apps running on it, not for all domains.
5. **ACME challenges go to every connected worker.** HTTP-01 tokens are public (the CA asks for them over plain HTTP), so every challenge list is sent to the local proxy and to the proxy of every connected worker, not only to the worker that owns the domain. An unreachable worker is logged as a warning; ordering continues.
6. **Limits.** One worker's table and each certificate must fit in one 64 KiB frame; anything larger fails to send and is logged as an error. A deploy to a worker does not wait for the worker to accept the table (the `RoutesChanged::accepted` wait is only for the local proxy); the worker sender is woken at once by the same change, so the delay is usually about one channel round trip.

## Consequences

- App domains on a worker are only served while the worker is connected and its proxy is running; in the meantime the worker's proxy uses the last table it saved.
- A worker without `rakitra-proxy` answers `unavailable`, and its sender retries with backoff.
- Static sites on a worker are still not supported (7.5d).
