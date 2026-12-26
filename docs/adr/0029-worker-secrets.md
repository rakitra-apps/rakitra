# 0029 · Secrets for workers: sealed to the worker's public key

- **Status**: Accepted
- **Date**: 2026-12-23
- **Proposed by**: project maintainers
- **Approved by**: owner, 2026-12-23 (the M7 plan, and the answer "a separate X25519 key plus aws-lc-rs directly" for 7.4)
- **Updates**: [ADR 0008](0008-secret-encryption.md) (secrets at rest), [ADR 0026](0026-internal-ca-and-join.md) (join)

## Context

A worker has no master key and must not have one: it may only read the secrets of apps placed on it. The main server stores secrets encrypted with the master key, so to send one to a worker the value has to be opened and sealed again to something only that worker has. The TLS channel alone is not enough: a secret must also not be readable by the proxy or anyone along the path, and must not be movable to another worker, app or variable name.

## Decision

1. **A separate key.** A worker makes one long lived X25519 key used only for secrets. Its TLS key is not reused. The public part (32 bytes) is sent to the main server with the CSR at `join` (`box_public_key`, 64 lowercase hex digits) and stored in the `worker_keys` table (migration 0022). A key that is not 32 bytes, not lowercase hex, or all zero is rejected with 400 before the token is spent.
2. **Seal format** (`rakitra-crypto`, `WorkerPublicKey::seal` and `WorkerSecretKey::open`): `0x01 ‖ ephemeral public key (32) ‖ nonce (24) ‖ ciphertext (1 to 65536) ‖ tag (16)`. The symmetric key comes from ephemeral to static ECDH, HKDF-SHA256 with salt = ephemeral key ‖ recipient key and info `rakitra worker-box v1`; the cipher is XChaCha20-Poly1305. AAD = version ‖ context. Low order points (an all zero ECDH result) are rejected.
3. **Context** = `rakitra worker-secret v1` ‖ worker name ‖ app id ‖ variable name (separated by zero bytes). A value moved to another worker, app or name cannot be opened.
4. **Only the worker's own apps.** The main server only reads env vars of apps with `apps.server_id` equal to that worker (`Database::server_env_values`), opens them with the master key, then seals them (`worker_secrets::seal_for_worker`). A worker without a key gets nothing; one value that fails to seal fails the whole set.
5. **Dependency**: `aws-lc-rs` becomes a direct dependency of `rakitra-crypto` (already in the graph through rustls; approved by the owner). The public key is derived with ECDH against the base point because `compute_public_key` only exists for tests.
6. Revoking a worker deletes its row in `worker_keys`.

## Consequences

- The channel messages that carry secrets, the `join` client on the worker side that creates this key, and writing the private key to the state directory follow in 7.5. Until then nothing sends secrets.
- **The worker's private key on disk is only protected by mode 0600** (the agent has no master key). Anyone who can read the worker's state directory can open the secrets sent to that worker; that is the same limit that already applies to root on the worker, since its apps run there.
- There is no worker key rotation yet; replacing a key means revoking the worker and adding it again.
- The database schema rises to 22. This also fixes `SCHEMA_VERSION`, which was left at 20 although migration 0021 already existed (#153).
- Not tested on a real VM yet (10.2).
