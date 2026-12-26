# 0027 · Agent channel: ALPN on port 443 and mTLS in rakitrad

- **Status**: Accepted
- **Date**: 2026-12-23
- **Proposed by**: project maintainers
- **Approved by**: owner, 2026-12-23 (the M7 plan; the option "the proxy forwards by ALPN")
- **Updates**: [ADR 0026](0026-internal-ca-and-join.md) (uses its CA and worker certificates)

## Context

A worker reaches the main server over 443 ([architecture](../01-architecture.md#multi-server)). Port 443 is held by `rakitra-proxy`, and this channel has to keep working while the panel is private, without a new port or firewall rule.

## Decision

1. **One port, told apart by ALPN.** A worker uses TLS 1.3 with ALPN `rakitra-agent/1`. The proxy peeks at the ClientHello (`peek`, not consumed, at most 4 KiB and 10 seconds) and, if that ALPN is offered, connects the raw bytes to `agent.sock`. Otherwise the connection is handled as usual. The proxy does not terminate this TLS, holds no key for it and does not read its messages.
2. **mTLS ends in rakitrad.** A client certificate is required and checked only against the internal CA (`WebPkiClientVerifier`), TLS 1.3 only. After the handshake the certificate name and serial are read (`identity_of`) and matched against `worker_certificates`: the serial must exist, not be revoked, not be expired, and belong to a worker with the same name. Otherwise the connection is closed.
3. **The main server certificate** is made in memory from the CA (`issue_endpoint`, `serverAuth`, name `main.rakitra.internal`), never stored, and remade every hour. A worker only trusts the pinned CA and that fixed name, not the panel domain name: the channel does not depend on DNS or a public certificate.
4. **Messages** are rakitra-ipc frames containing JSON (`hello`, `welcome`, `refused`, `ping`, `pong`), protocol version 1, frames at most 64 KiB. The first message must be `hello`; another version is rejected with `refused`. The main server sends `ping` every 30 seconds; a channel silent for 90 seconds is closed.
5. **Revocation.** A removed worker is refused immediately on a new connection, and an open channel is closed at most 5 seconds later (the certificate is checked again every 5 seconds). A failure to read the database counts as not valid.
6. **Limits.** At most 256 channels at once (global), handshake and hello limited to 10 seconds. `agent.sock` is in its own directory (`/run/rakitra/agent`, mode 2750, group `rakitra-proxy`) and only serves the proxy uid.
7. **Without a CA** (no worker added yet) the connection is closed without an answer.

## Consequences

- The proxy becomes a blind pipe: it knows no address other than its own, so the proxy's per IP limit still applies in front of this channel, but rakitrad only has a global limit.
- Revocation of an open channel is not instant (at most 5 seconds).
- There is no worker certificate renewal yet (see ADR 0026).
- The channel only carries the handshake and heartbeat. Desired state, secrets, status and logs follow in 7.3 to 7.5. The worker side (connecting with `Backoff` of 1 to 60 seconds plus jitter) already exists in the `rakitra-link` crate but is only run by `rakitrad --role agent` in 7.3.
- Not tested on a real VM yet (10.2).
