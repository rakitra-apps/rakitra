# 0022 · Panel modes: public and private

- **Status**: Accepted
- **Date**: 2026-12-21
- **Proposed by**: project maintainers
- **Approved by**: owner, 2026-12-21: the 5.7a to f plan, `owner`/`admin` login without TOTP refused through the panel domain (IP allowlist deferred), switching to private only from the local socket or SSH with a 5 minute confirmation, and the `rustls-native-certs` dependency for HTTPS in the CLI. Other details in this ADR follow [04-security](../04-security.md#panel-modes-public-and-private) and were reported to the owner with this ADR.

## Context

[04-security](../04-security.md#panel-modes-public-and-private) sets two panel modes. Up to step 5.6, the `rakitrad` API only exists on the local socket ([ADR 0009](0009-api-authentication.md)), and a CLI on a laptop uses an SSH tunnel ([ADR 0016](0016-cli.md)). Step 5.7 opens that API to the internet for the first time. Still undecided: the path from the proxy to `rakitrad`, who enforces the mode, login rules through a public domain, how to switch mode without locking yourself out, and HTTPS transport in the CLI.

## Options considered

### A. The path from the proxy to `rakitrad`

1. **A second Unix socket only for the proxy** (`panel.sock`). The origin of a request is clear from which socket it came in on, and `api.sock` stays unreachable by the proxy.
2. **The proxy connects to `api.sock`.** The proxy would have to join the `rakitra` group, and `rakitrad` would have to tell the proxy from the CLI by uid alone. A wrong check means internet requests are considered local.
3. **`rakitrad` listens on a loopback port.** Every process on the server, including user apps, could connect and forge the client IP.

### B. Who enforces private mode

1. **The proxy only** (the panel route is not sent). If the proxy fails to accept a new table, the panel stays open.
2. **The proxy and `rakitrad`.** The route is not sent, and `rakitrad` refuses every request on `panel.sock` while in private mode.

## Decision

Options A1 and B2.

### `panel.sock`

- Path `/run/rakitra/panel/panel.sock`. Directory `2750 rakitrad:rakitra-proxy`, socket `0660`. `rakitrad` checks `SO_PEERCRED`: only the `--proxy-uid` uid is accepted.
- There is no root emergency path on this socket, and creating the first owner is not available.
- The client IP is taken from `X-Real-IP` written by the proxy ([ADR 0017](0017-proxy-config.md)), and becomes the audit `source` and the rate limit key. A missing header or one that is not an IP address is answered `400`. On `api.sock` the header is still ignored.
- Its connection limit is separate from `api.sock`, so internet traffic cannot use up the slots of the local and emergency path.
- Still one request per connection, like `api.sock`. The proxy does not reuse connections to this upstream.

### Route and panel domain

- `rakitra panel domain <host>` sets the panel domain: one exact host, not a wildcard. A domain already used by an app is refused, and an app cannot add the panel domain. The panel domain can only be changed in private mode.
- Its certificate is issued by `rakitrad` through ACME like an app domain ([ADR 0019](0019-acme.md)), in private mode too, so switching to public does not wait for issuance.
- In proxy IPC there is a new upstream `panel` (without a path: the socket path is a proxy flag, not sent over the wire). `PROTOCOL_VERSION` rises.
- The panel route and certificate are only sent to the proxy in public mode. In private mode the panel domain is treated like an unknown host: the TLS handshake is stopped ([ADR 0018](0018-proxy-tls.md)).
- Plain HTTP requests are never forwarded to the panel. The proxy answers with a redirect to HTTPS.

### Login through the panel domain

- On `panel.sock`, `owner` and `admin` accounts without TOTP cannot sign in. A login with a correct password is answered exactly like a wrong password (`401`), and counted by the rate limit, so the public domain cannot be used to test passwords.
- Sessions belonging to such an account are also refused on `panel.sock`, even when created through SSH. TOTP is enrolled through the local socket.
- The other rules of [ADR 0009](0009-api-authentication.md) apply the same: a session is required, cookies need CSRF, sudo mode for sensitive actions.
- Webhook deliveries with a wrong signature are limited per client IP.

### Switching mode

- The initial mode is private. `rakitra panel mode public|private` needs sudo mode and is recorded in the audit log.
- To **public** is only accepted when the panel domain already has a valid certificate and at least one `owner` uses TOTP.
- To **private** is only accepted from `api.sock` (console or SSH), which proves a private path exists.
- After switching, `rakitra panel confirm` must arrive through the new path within 5 minutes: through the panel domain for public, through `api.sock` for private. Without it the mode returns to what it was. The deadline is stored in the database, so restarting `rakitrad` does not cancel the revert.
- **Emergency path**: root without a session on `api.sock` may change the mode, without sudo mode, without the certificate or TOTP prerequisites, and without confirmation. Without a panel domain, switching to public is still refused.

Note: the proxy redirects HTTP to HTTPS with 308. If a front in front of the proxy terminates TLS and forwards plain HTTP to the proxy, that redirect loops forever; a public panel requires the proxy to receive TLS directly.

### The CLI over HTTPS

- `rakitra login https://<panel-domain>`. The certificate is checked with the OS trust roots (`rustls-native-certs`). There is no option to skip the check, and `http://` is refused.
- Login, bearer token, config file and time limits are the same as for other transports ([ADR 0016](0016-cli.md)).

## Consequences

- **In private mode, webhooks from GitHub, GitLab or Gitea do not arrive**, because the whole panel domain does not answer. A server that needs auto deploy through webhooks uses public mode. Opening only `/v1/hooks/` in private mode needs a separate decision.
- The panel domain appears in Certificate Transparency logs as soon as its certificate is issued, so its name is not secret even in private mode.
- The installer (M6) creates the directory `/run/rakitra/panel/`.
- The Web UI (Phase 2) uses the same path as the API.
- Tests: the authorization matrix gets `panel.sock` rows (no session, root, account without TOTP, private mode, missing or forged `X-Real-IP`); route table and IPC fuzz targets updated; `just budget` checks the CLI binary; a `just system` scenario for both modes, confirmation and automatic revert.
- Documents updated: [04-security](../04-security.md), [05-remote-access](../05-remote-access.md), [06-interfaces](../06-interfaces.md), roadmap.
