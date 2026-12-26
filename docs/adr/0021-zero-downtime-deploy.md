# 0021 · Zero downtime deploys: health check, upstream switch and drain

- **Status**: Accepted
- **Date**: 2026-12-21
- **Proposed by**: project maintainers
- **Approved by**: owner, 2026-12-21 (the step 5.6 plan; TCP health check with optional HTTP)
- **Updates**: [ADR 0011](0011-deployments-and-releases.md) (content of the `starting` and `switching` states), [ADR 0013](0013-rakitra-toml.md) (the `[healthcheck]` key), [ADR 0017](0017-proxy-config.md) (upstream switching), [02-runtime](../02-runtime.md#zero-downtime-deployment)

## Context

Since 3.3, a new instance already runs on a new port before the old one is stopped. Two things still made requests fail during a deploy:

- an instance was declared ready as soon as its unit was `active` and stayed up 3 seconds, although the application might not be listening on the port yet;
- the old instance was stopped right after the switch transaction, before the proxy used the new table and before requests in flight had finished.

ADR 0011 already provides the `switching` state for this step. Constraints in force: one deploy engine for all apps, a 512 MB server, and a proxy that may be down without failing a deploy ([ADR 0017](0017-proxy-config.md)).

## Options considered

### A. When a new instance is declared healthy

1. **The port accepts connections (TCP), with optional HTTP.** Existing apps keep working, and apps with a health endpoint can ask for it.
2. **Always `GET /health`.** Stricter, but every app without that endpoint fails to deploy.

### B. When the old instance is stopped

1. **After the proxy confirms the new table, plus a fixed drain time.** Simple; requests longer than the drain time are cut.
2. **After the proxy reports no more requests to the old port.** Needs per upstream tracking and a new IPC message, and still needs a time limit for WebSockets.

## Decision

**A1 and B1.**

### Health check

- `rakitrad` checks the instance through `127.0.0.1:<port>`.
- Without configuration, healthy means the TCP connection succeeds.
- With `[healthcheck] path` in `rakitra.toml`, healthy means `GET <path>` is answered `2xx` or `3xx`. Redirects are not followed, the response body is not read, the `Host` header is `127.0.0.1:<port>`, and one attempt takes at most 5 seconds.
- A new instance is accepted when, within 30 seconds, it is `active` without restarting for 3 seconds **and** its last check succeeded. Otherwise the deploy is `failed` (`start_failed`), the old instance is not touched, and the proxy never sees the new instance.
- The path is stored per release, so a rollback uses the rule of that release. Releases made before this step use TCP.
- The check only happens during a deploy. There are no periodic health checks and no health checks in the proxy: one app has one instance, so the proxy has no other choice.

### Switch order

1. The switch transaction: `next` becomes `live`, the old `live` row leaves the table, and the deployment enters `switching`. From this point the outcome of the deploy is decided.
2. `current` is pointed at the new release, and `rakitrad` asks for the route table to be sent.
3. `rakitrad` waits for the proxy to accept a table containing that switch, at most 30 seconds.
4. **Drain 10 seconds.**
5. The old instance is stopped and removed, releases pruned by retention are removed, and the deployment becomes `live`.

- If the proxy does not answer within 30 seconds, steps 4 and 5 still run and this is logged. A dead proxy serves nobody, and keeping the old instance without limit would use up RAM and hold up every app's queue.
- A server without a proxy (`--proxy-uid` not given) skips steps 3 and 4.
- Switching between program and static uses the same order: the proxy moves first, then the old instance or files are cleaned up. When an app becomes static, the `current` symlink is removed.
- The first deploy of an app has no old instance, so it does not wait for the drain.

### Recovery

A deployment left in `switching` is completed at start: the route table is sent, the proxy is waited for, the drain runs, then units without an `instances` row are removed, and the deployment becomes `live`. This order runs before other recovery steps that remove units.

## Consequences

- **Easier**:
  - Deploys and rollbacks do not cut requests that finish within 10 seconds.
  - An app that cannot serve never replaces the running one.
- **Harder**:
  - Two instances of an app live together during a deploy, so the server must have room for one more instance.
  - Every deploy that replaces an instance takes 10 seconds longer, and the shared deploy engine waits that long.
  - Requests longer than 10 seconds and WebSockets to the old instance are cut. Applications have to reconnect.
  - **Behaviour change**: an app that does not listen on `PORT` now fails to deploy.
- **Documents**: 02-runtime, 06-interfaces (`[healthcheck]`), 08-data (per release health check table), CHANGELOG.
- **Tests**: failing, slow and successful health checks; the old instance is not stopped before the proxy confirms; recovery in `switching`; a `just system` scenario that sends requests continuously during a deploy with none failing.
