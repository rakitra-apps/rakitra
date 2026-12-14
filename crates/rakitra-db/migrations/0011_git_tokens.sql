-- 0011: the HTTPS token of an app's Git source (ADR 0011 and ADR 0008,
-- amendment 3.5d).
-- A released migration never changes; corrections go in a new one.
--
-- The token is stored only as rakitra-crypto seals it (format version 1,
-- key `rakitra git-token v1`, the app id in its AAD), so a token moved to
-- another row does not open. `key_id` repeats the id in the sealed header,
-- as for env vars, so a rotation finds the rows on an old key from the
-- index. The username is not secret and is stored as it is.
--
-- A token belongs to its Git source: it goes first, in the transaction
-- that deletes the source or the app, or that points the source at another
-- origin.

CREATE TABLE git_tokens (
    app_id TEXT PRIMARY KEY NOT NULL REFERENCES git_sources (app_id) ON DELETE RESTRICT,
    -- GitUsername: 1 to 64 of A-Z a-z 0-9 . _ @ + -, never a colon.
    username TEXT NOT NULL CHECK (
        length(CAST(username AS BLOB)) BETWEEN 1 AND 64
        AND length(username) = length(CAST(username AS BLOB))
        AND username NOT GLOB '*[^A-Za-z0-9._@+-]*'
    ),
    -- 0x01, the key id, a 24-byte nonce, 1 to 1024 bytes of token and a
    -- 16-byte tag: 46 to 1069 bytes.
    sealed BLOB NOT NULL CHECK (
        typeof(sealed) = 'blob'
        AND length(sealed) BETWEEN 46 AND 1069
        AND substr(sealed, 1, 1) = x'01'
        AND hex(substr(sealed, 2, 4)) = printf('%08X', key_id)
    ),
    key_id INTEGER NOT NULL CHECK (key_id BETWEEN 1 AND 4294967295),
    -- Unix time in milliseconds.
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
) STRICT;

CREATE INDEX git_tokens_key ON git_tokens (key_id);
