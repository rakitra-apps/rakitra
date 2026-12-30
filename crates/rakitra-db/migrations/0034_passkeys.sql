-- 0034: passkeys (ADR 0060).
-- A released migration never changes; corrections go in a new one.

CREATE TABLE passkeys (
    id TEXT PRIMARY KEY NOT NULL CHECK (
        length(CAST(id AS BLOB)) = 36
        AND id GLOB '????????-????-7???-[89ab]???-????????????'
        AND id NOT GLOB '*[^0-9a-f-]*'
        AND length(id) - length(replace(id, '-', '')) = 4
    ),
    user_id TEXT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    name TEXT NOT NULL CHECK (length(CAST(name AS BLOB)) BETWEEN 1 AND 63),
    -- The domain the browser bound the credential to.
    relying_party TEXT NOT NULL
        CHECK (length(CAST(relying_party AS BLOB)) BETWEEN 1 AND 253),
    -- The authenticator's id of the credential (WebAuthn: 1023 bytes at most).
    credential_id BLOB NOT NULL UNIQUE
        CHECK (length(credential_id) BETWEEN 1 AND 1023),
    -- The public key and signature counter; no secret.
    data TEXT NOT NULL CHECK (length(CAST(data AS BLOB)) BETWEEN 2 AND 16384),
    -- Unix time in milliseconds.
    created_at INTEGER NOT NULL,
    last_used_at INTEGER
) STRICT;

CREATE UNIQUE INDEX passkeys_name_once ON passkeys (user_id, name);
