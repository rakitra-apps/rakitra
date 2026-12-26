# 0038 · Worker certificate renewal

- **Status**: Accepted
- **Date**: 2026-12-23
- **Proposed by**: project maintainers
- **Approved by**: owner, 2026-12-23 (the M7 plan, with the instruction to continue with 7.5d and 7.5e through to the end)

## Context

A worker certificate is valid for one year ([ADR 0026](0026-internal-ca-and-join.md)). Without renewal, every worker stops connecting after a year and has to join again with a new token, while the worker is running production apps.

## Decision

1. **Renewal over the existing channel** (protocol 8): the worker sends `renew { csr_pem }`, and the main server answers `renewed { certificate_pem }` (empty when it refuses). There is no new endpoint and no token: the caller has already passed mTLS with a valid certificate.
2. **The worker key stays.** The CSR is made from the existing `worker.key`, so the private key never moves and there is no key rotation step. The consequence is recorded below.
3. **Window.** The worker asks when its certificate ends within 30 days ([`RENEW_WITHIN_SECS`](../../crates/rakitra-pki/src/ca.rs)); the main server only serves it when the remaining validity is at most 31 days. Outside the window the answer is empty, so a worker cannot add certificate rows at will.
4. **The main server checks** that the serial of the certificate in use belongs to a worker with the same name as the caller and is not revoked or expired, and that the CSR is valid (the CSR signature matches its key, as at join). Names and extensions in the CSR are still ignored: the content of the new certificate comes from the main server only.
5. **The old certificate is not revoked.** The answer can be lost on the way, and a worker that did not receive the new certificate must not be locked out. The old certificate stays valid until it expires or the worker is revoked (`server remove` deletes all its serials). One new `worker_certificates` row is recorded in one transaction with the audit entry `server.renew`.
6. **The worker saves** the new certificate only if it works with its key and CA (`client_config` succeeds, 64 KiB or less), writes it to `worker.pem.new`, then renames it to `worker.pem` (0644), so `worker.pem` is never half written. The open channel keeps using the old certificate; every later connection attempt reads the credentials again from disk, so the new certificate is used on the next connection without restarting the agent. Credentials that cannot be read on reload do not stop the agent: the old ones stay in use.
7. One request per connection, and an unrequested answer drops the channel.

## Consequences

- While the window is open, a connected worker renews once; if the main server refuses or the answer fails, it tries again on the next connection.
- Keeping the same worker key means a leaked key stays leaked after renewal; the only recovery is `server remove` and then a new join (new key). Key rotation on renewal can be added later without changing the protocol.
- Old certificates that are not revoked add one row per renewal per year per worker.
- A worker that is off for more than a year still has to join again.
- Two gaps from earlier ADRs stay open and are **not** closed here: the worker does not check its own name on `stage_env` ([ADR 0031](0031-worker-disk-work.md)), and the leftovers of an interrupted upload on a worker are only cleaned by the next upload ([ADR 0033](0033-upload-to-worker.md)).
- The channel protocol rises to 8: `rakitrad` on the main server and on workers have to be updated together.
