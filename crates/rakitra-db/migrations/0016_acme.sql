-- 0016: the ACME client's state (ADR 0019). A released migration never
-- changes; corrections go in a new one.
--
-- `acme_accounts` holds one account per CA directory. Its credentials (the
-- JSON of the ACME client, with the account key) are stored only as
-- rakitra-crypto seals them (format version 1, key `rakitra acme-account
-- v1`, the directory URL in its AAD), so credentials moved to another
-- directory's row do not open. `key_id` repeats the id in the sealed
-- header, as for the other secrets.
--
-- `certificate_attempts` holds what a failed order leaves, per domain: how
-- many failed in a row, when the next try may start and why the last one
-- failed. A success deletes the row; so does removing the domain.

CREATE TABLE acme_accounts (
    -- The CA's directory URL; https only, short enough for an audit target.
    directory TEXT PRIMARY KEY NOT NULL CHECK (
        length(CAST(directory AS BLOB)) BETWEEN 9 AND 200
        AND directory GLOB 'https://*'
        AND directory NOT GLOB '*[^ -~]*'
    ),
    -- 0x01, the key id, a 24-byte nonce, the credentials (1 to 16384
    -- bytes) and a 16-byte tag.
    sealed BLOB NOT NULL CHECK (
        typeof(sealed) = 'blob'
        AND length(sealed) BETWEEN 46 AND 16429
        AND substr(sealed, 1, 1) = x'01'
        AND hex(substr(sealed, 2, 4)) = printf('%08X', key_id)
    ),
    key_id INTEGER NOT NULL CHECK (key_id BETWEEN 1 AND 4294967295),
    -- Unix time in milliseconds.
    created_at INTEGER NOT NULL
) STRICT;

CREATE TABLE certificate_attempts (
    domain_id TEXT PRIMARY KEY NOT NULL REFERENCES domains (id) ON DELETE CASCADE,
    failures INTEGER NOT NULL CHECK (failures BETWEEN 1 AND 1000000),
    -- Unix time in milliseconds.
    next_attempt INTEGER NOT NULL,
    last_error TEXT NOT NULL CHECK (length(CAST(last_error AS BLOB)) <= 512),
    updated_at INTEGER NOT NULL
) STRICT;
