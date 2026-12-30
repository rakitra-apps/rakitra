-- 0035: managed databases and the apps attached to them (ADR 0062). A
-- released migration never changes; corrections go in a new one.
--
-- A database takes the identity `db-<name>` on its server; the code keeps
-- apps and databases from sharing one. `sealed` holds the password only as
-- rakitra-crypto seals it (format version 1, key `rakitra database v1`, the
-- id in its AAD).

CREATE TABLE databases (
    id TEXT PRIMARY KEY NOT NULL CHECK (
        length(id) = 36
        AND id GLOB '????????-????-7???-????-????????????'
    ),
    environment_id TEXT NOT NULL REFERENCES environments (id) ON DELETE RESTRICT,
    server_id TEXT NOT NULL REFERENCES servers (id) ON DELETE RESTRICT,
    name TEXT NOT NULL UNIQUE CHECK (
        length(CAST(name AS BLOB)) BETWEEN 1 AND 26
        AND name NOT GLOB '*[^a-z0-9-]*'
        AND name GLOB '[a-z]*'
    ),
    engine TEXT NOT NULL CHECK (
        engine IN ('postgres', 'mariadb', 'valkey', 'mongodb')
    ),
    runtime TEXT NOT NULL CHECK (runtime IN ('container', 'native')),
    -- A container database listens on a port of its own; a native one on the
    -- cluster's.
    port INTEGER CHECK (
        CASE runtime
            WHEN 'container' THEN port IS NOT NULL AND port BETWEEN 31000 AND 31999
            ELSE port IS NULL AND engine = 'postgres'
        END
    ),
    -- The image the container runs, once pulled.
    image TEXT CHECK (image IS NULL OR runtime = 'container'),
    memory_bytes INTEGER NOT NULL CHECK (memory_bytes > 0),
    -- 0x01, the key id, a 24-byte nonce, the password (64 bytes) and a
    -- 16-byte tag.
    sealed BLOB NOT NULL CHECK (
        typeof(sealed) = 'blob'
        AND length(sealed) = 109
        AND substr(sealed, 1, 1) = x'01'
        AND hex(substr(sealed, 2, 4)) = printf('%08X', key_id)
    ),
    key_id INTEGER NOT NULL CHECK (key_id BETWEEN 1 AND 4294967295),
    -- Set once the database has started and may be attached.
    ready INTEGER NOT NULL DEFAULT 0 CHECK (ready IN (0, 1)),
    -- Unix time in milliseconds.
    created_at INTEGER NOT NULL,
    UNIQUE (server_id, port)
) STRICT;

CREATE INDEX databases_of_environment ON databases (environment_id);
CREATE INDEX databases_by_key ON databases (key_id);

-- Which app reads which database, through which env var.
CREATE TABLE database_apps (
    database_id TEXT NOT NULL REFERENCES databases (id) ON DELETE RESTRICT,
    app_id TEXT NOT NULL REFERENCES apps (id) ON DELETE CASCADE,
    env_name TEXT NOT NULL,
    PRIMARY KEY (database_id, app_id)
) STRICT;

CREATE INDEX database_apps_of_app ON database_apps (app_id);
