-- 0021: the internal CA and the workers that join it (ADR 0026). A released
-- migration never changes; corrections go in a new one.
--
-- `ca` holds the one CA of the main server: its certificate (public) and its
-- private key, stored only as rakitra-crypto seals it (format version 1,
-- key `rakitra ca-key v1`, the CA's name in its AAD). `key_id` repeats the
-- id in the sealed header, as for the other secrets.
--
-- `join_tokens` holds the SHA-256 of the one pending join token of a worker
-- server, never the token. Redeeming deletes the row, so a token works once.
--
-- `worker_certificates` holds the client certificates the CA made. A
-- certificate is accepted only while its row exists, is not revoked and has
-- not expired, so removing a worker (which deletes its rows) revokes at
-- once, and an unknown serial is refused.

CREATE TABLE ca (
    id INTEGER PRIMARY KEY NOT NULL CHECK (id = 1),
    certificate_pem TEXT NOT NULL CHECK (
        length(CAST(certificate_pem AS BLOB)) BETWEEN 1 AND 8192
        AND certificate_pem GLOB '-----BEGIN CERTIFICATE-----*'
    ),
    -- 0x01, the key id, a 24-byte nonce, the PEM (1 to 16384 bytes) and a
    -- 16-byte tag.
    sealed_key BLOB NOT NULL CHECK (
        typeof(sealed_key) = 'blob'
        AND length(sealed_key) BETWEEN 46 AND 16429
        AND substr(sealed_key, 1, 1) = x'01'
        AND hex(substr(sealed_key, 2, 4)) = printf('%08X', key_id)
    ),
    key_id INTEGER NOT NULL CHECK (key_id BETWEEN 1 AND 4294967295),
    -- Unix time in milliseconds.
    created_at INTEGER NOT NULL
) STRICT;

CREATE TABLE join_tokens (
    server_id TEXT PRIMARY KEY NOT NULL REFERENCES servers (id) ON DELETE RESTRICT,
    token_hash BLOB NOT NULL UNIQUE CHECK (
        typeof(token_hash) = 'blob' AND length(token_hash) = 32
    ),
    -- Unix time in milliseconds.
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL CHECK (expires_at > created_at)
) STRICT;

CREATE TABLE worker_certificates (
    serial TEXT PRIMARY KEY NOT NULL CHECK (
        length(serial) = 32 AND serial NOT GLOB '*[^0-9a-f]*'
    ),
    server_id TEXT NOT NULL REFERENCES servers (id) ON DELETE RESTRICT,
    -- Unix time in milliseconds.
    issued_at INTEGER NOT NULL,
    not_after INTEGER NOT NULL CHECK (not_after > issued_at),
    revoked_at INTEGER
) STRICT;

CREATE INDEX worker_certificates_server ON worker_certificates (server_id);
