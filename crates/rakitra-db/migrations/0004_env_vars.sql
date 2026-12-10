-- 0004: env vars, sealed by rakitra-crypto (ADR 0008).
-- A released migration never changes; corrections go in a new one.
--
-- `value` is a version 1 sealed value: 0x01, the key id (4 bytes,
-- big-endian), a 24-byte nonce, at most 65536 bytes of ciphertext and a
-- 16-byte tag. Its associated data binds it to the app id and the name, so
-- a value moved to another row does not open. `key_id` repeats the id in
-- the header, so rotation can count and find rows by key; a CHECK holds
-- the two equal.

CREATE TABLE env_vars (
    app_id TEXT NOT NULL REFERENCES apps (id) ON DELETE RESTRICT,
    -- ASCII letters, digits and `_`, not starting with a digit, 1 to 128
    -- characters; not PORT and not RAKITRA_*, which rakitra sets itself.
    name TEXT NOT NULL CHECK (
        length(CAST(name AS BLOB)) BETWEEN 1 AND 128
        AND length(name) = length(CAST(name AS BLOB))
        AND name NOT GLOB '*[^A-Za-z0-9_]*'
        AND name NOT GLOB '[0-9]*'
        AND name <> 'PORT'
        AND name NOT GLOB 'RAKITRA_*'
    ),
    key_id INTEGER NOT NULL CHECK (key_id BETWEEN 1 AND 4294967295),
    -- 45 = 1 + 4 + 24 + 16 bytes around an empty value; 65581 adds 64 KiB.
    value BLOB NOT NULL CHECK (
        length(value) BETWEEN 45 AND 65581
        AND substr(value, 1, 1) = x'01'
        AND hex(substr(value, 2, 4)) = printf('%08X', key_id)
    ),
    -- Unix time in milliseconds.
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (app_id, name)
) STRICT;

CREATE INDEX env_vars_key ON env_vars (key_id);

-- At most 256 env vars per app.
CREATE TRIGGER env_vars_at_most_256 BEFORE INSERT ON env_vars
WHEN (SELECT count(*) FROM env_vars WHERE app_id = NEW.app_id) >= 256
BEGIN
    SELECT RAISE(ABORT, 'an app has at most 256 env vars');
END;

-- A value is sealed for its app and name: moving it would make it
-- unreadable, so a row keeps both for life.
CREATE TRIGGER env_vars_stay_put BEFORE UPDATE OF app_id, name ON env_vars
WHEN NEW.app_id IS NOT OLD.app_id OR NEW.name IS NOT OLD.name
BEGIN
    SELECT RAISE(ABORT, 'an env var never moves to another app or name');
END;
