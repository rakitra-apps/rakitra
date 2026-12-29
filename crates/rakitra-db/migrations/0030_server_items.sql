-- 0030: Rakitra's own secrets and configs, per server (ADR 0052). A released
-- migration never changes; corrections go in a new one.
--
-- `sealed` holds the value only as rakitra-crypto seals it (format version 1,
-- key `rakitra server-item v1`, the id in its AAD), so a value moved to
-- another server, kind or name does not open. `id` is that binding spelled
-- out. `key_id` repeats the id in the sealed header, as for the other
-- secrets, so a rotation finds the rows on an old key.

CREATE TABLE server_items (
    id TEXT PRIMARY KEY NOT NULL CHECK (
        id = server_id || '/' || kind || '/' || name
    ),
    server_id TEXT NOT NULL REFERENCES servers (id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK (kind IN ('secret', 'config')),
    name TEXT NOT NULL CHECK (
        length(CAST(name AS BLOB)) BETWEEN 1 AND 63
        AND name NOT GLOB '*[^a-z0-9._-]*'
        AND name GLOB '[a-z0-9]*'
    ),
    -- 0x01, the key id, a 24-byte nonce, the value (1 to 32768 bytes) and a
    -- 16-byte tag.
    sealed BLOB NOT NULL CHECK (
        typeof(sealed) = 'blob'
        AND length(sealed) BETWEEN 46 AND 32813
        AND substr(sealed, 1, 1) = x'01'
        AND hex(substr(sealed, 2, 4)) = printf('%08X', key_id)
    ),
    key_id INTEGER NOT NULL CHECK (key_id BETWEEN 1 AND 4294967295),
    -- Unix time in milliseconds.
    updated_at INTEGER NOT NULL
) STRICT;

CREATE INDEX server_items_of_server ON server_items (server_id, kind, name);
CREATE INDEX server_items_by_key ON server_items (key_id);
