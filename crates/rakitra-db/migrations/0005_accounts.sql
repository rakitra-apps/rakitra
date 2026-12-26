-- 0005: user accounts and their credentials (step 2.1c).
-- A released migration never changes; corrections go in a new one.
--
-- A credential is stored as the bytes rakitra-auth and rakitra-crypto
-- write, and the CHECKs hold their shapes, so nothing in the clear can be
-- stored by mistake:
--   password  a version 1 password hash: 49 bytes starting 0x01;
--   totp      a TOTP secret sealed in format version 1 (ADR 0008,
--             amendment 2.1b): 65 bytes, its key id repeated in key_id as
--             for env vars, and the last step used, so no code is taken
--             twice;
--   recovery  the SHA-256 of one recovery code, in slots 0 to 9.
-- Deleting is RESTRICT, as everywhere: a user's credentials go first, in
-- the same transaction.

CREATE TABLE users (
    id TEXT PRIMARY KEY NOT NULL CHECK (
        length(CAST(id AS BLOB)) = 36
        AND id GLOB '????????-????-7???-[89ab]???-????????????'
        AND id NOT GLOB '*[^0-9a-f-]*'
        AND length(id) - length(replace(id, '-', '')) = 4
    ),
    -- The name rules, at most 32 characters, and not a reserved name.
    username TEXT NOT NULL UNIQUE CHECK (
        length(CAST(username AS BLOB)) BETWEEN 1 AND 32
        AND length(username) = length(CAST(username AS BLOB))
        AND username GLOB '[a-z]*'
        AND username NOT GLOB '*[^a-z0-9-]*'
        AND username NOT GLOB '*-'
        AND instr(username, '--') = 0
        -- Rakitra's own audit actors.
        AND username NOT IN ('rakitrad', 'root')
    ),
    -- Only the owner until roles come (phase 2).
    role TEXT NOT NULL CHECK (role IN ('owner')),
    -- Unix time in milliseconds.
    created_at INTEGER NOT NULL
) STRICT;

CREATE TABLE credentials (
    user_id TEXT NOT NULL REFERENCES users (id) ON DELETE RESTRICT,
    kind TEXT NOT NULL CHECK (kind IN ('password', 'totp', 'recovery')),
    -- 0 for a password or a TOTP secret; 0 to 9 for recovery codes.
    slot INTEGER NOT NULL,
    value BLOB NOT NULL,
    -- The key a TOTP secret is sealed with; NULL otherwise.
    key_id INTEGER,
    -- The last TOTP step taken; NULL before the first, and for the others.
    last_step INTEGER,
    -- A TOTP secret's serial, drawn anew each time a secret is set and kept
    -- when rotation re-seals it: a code checked against one secret takes a
    -- step only while that secret is stored. NULL for the others.
    serial INTEGER,
    -- Unix time in milliseconds.
    created_at INTEGER NOT NULL,
    PRIMARY KEY (user_id, kind, slot),
    CHECK (
        (
            kind = 'password' AND slot = 0
            AND length(value) = 49 AND substr(value, 1, 1) = x'01'
            AND key_id IS NULL AND last_step IS NULL AND serial IS NULL
        ) OR (
            kind = 'totp' AND slot = 0
            AND length(value) = 65 AND substr(value, 1, 1) = x'01'
            AND key_id BETWEEN 1 AND 4294967295
            AND hex(substr(value, 2, 4)) = printf('%08X', key_id)
            AND (last_step IS NULL OR last_step >= 0)
            AND serial IS NOT NULL
        ) OR (
            kind = 'recovery' AND slot BETWEEN 0 AND 9
            AND length(value) = 32
            AND key_id IS NULL AND last_step IS NULL AND serial IS NULL
        )
    )
) STRICT;

CREATE INDEX credentials_key ON credentials (key_id) WHERE key_id IS NOT NULL;

-- Two slots with one code would let it be spent twice.
CREATE UNIQUE INDEX credentials_recovery_once ON credentials (user_id, value)
WHERE kind = 'recovery';

-- A sealed TOTP secret is bound to its user: moving a row would make it
-- unreadable, so a credential keeps its user, kind and slot for life.
CREATE TRIGGER credentials_stay_put BEFORE UPDATE OF user_id, kind, slot ON credentials
WHEN NEW.user_id IS NOT OLD.user_id OR NEW.kind IS NOT OLD.kind OR NEW.slot IS NOT OLD.slot
BEGIN
    SELECT RAISE(ABORT, 'a credential never moves to another user, kind or slot');
END;
