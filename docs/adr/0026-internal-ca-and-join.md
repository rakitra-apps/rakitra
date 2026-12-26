# 0026 · Internal CA and worker join

- **Status**: Accepted
- **Date**: 2026-12-23
- **Proposed by**: project maintainers
- **Approved by**: owner, 2026-12-23 (the M7 plan)
- **Updates**: [ADR 0008](0008-secret-encryption.md) (the CA key is sealed with the master key)

## Context

A worker connects to the main server over mTLS ([architecture](../01-architecture.md)). The main server needs its own CA to issue worker certificates, a safe way to add a new worker without sending a private key over the network, and a way to revoke a worker that takes effect immediately.

## Decision

1. **One internal CA**, created when the first worker is added, valid for 10 years. Its private key is sealed by the Keyring (HKDF `rakitra ca-key v1`, the CA name as AAD) and stored in the `ca` table; in memory it is `Zeroizing`.
2. **The key pair is created on the worker.** The worker sends a CSR; the CA only takes its public key. CN and SAN are set by the CA from the worker name on the token, not from the CSR, so a worker cannot ask for another identity.
3. **Worker certificates** are `clientAuth` only, valid for 1 year, with a random 16 byte serial.
4. **Join token**: `rjt1_` plus 64 random hex characters, valid for 15 minutes, used once, stored only as a SHA-256 hash and shown once by `rakitra server add`. Adding a token for a worker that has already joined is refused.
5. **Revoking means deleting the row.** A certificate is only considered valid while its row exists in `worker_certificates`, `revoked_at` is empty and `not_after` has not passed. `rakitra server remove` deletes the worker's token and certificate along with its row in one transaction, so revocation takes effect at once and fails closed. The main server cannot be removed.
6. **The join endpoint** `POST /v1/agent/join` has no session (the token is the proof). Every token rejection answers the same 401; failures are rate limited per client (reusing the webhook throttle, a separate instance) and reading the body is limited to 4 at a time. A broken CSR does not burn the token.
7. **Audit**: `ca.create`, `server.token`, `server.join`, `server.remove`.

## Consequences

- **Certificate renewal** over the channel: [ADR 0038](0038-worker-certificate-renewal.md).
- **Master key rotation does not reseal the CA key yet**; until that is added, rotating the master key means the CA has to be created again.
- The mTLS listener on the main server (which uses this CA) is built in 7.2; until then the certificates are not used for anything.
- Not tested on a real VM yet (10.2).
