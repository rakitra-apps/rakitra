-- 0022: the key main seals a worker's secrets to (ADR 0029). A released
-- migration never changes; corrections go in a new one.
--
-- The worker makes an X25519 key for this and nothing else, and sends only
-- its public half when it joins. The row goes with the worker (removing it
-- deletes the row), and a worker that joined before this migration has none:
-- main sends it no secrets.

CREATE TABLE worker_keys (
    server_id TEXT PRIMARY KEY NOT NULL REFERENCES servers (id) ON DELETE RESTRICT,
    public_key BLOB NOT NULL CHECK (
        typeof(public_key) = 'blob' AND length(public_key) = 32
    ),
    -- Unix time in milliseconds.
    created_at INTEGER NOT NULL
) STRICT;
