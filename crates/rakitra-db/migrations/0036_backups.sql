-- 0036: where backups go, when they are made and which were (ADR 0063). A
-- released migration never changes; corrections go in a new one.

-- The one storage of the installation. `sealed` holds the secret key only as
-- rakitra-crypto seals it (format version 1, key
-- `rakitra backup-target v1`).
CREATE TABLE backup_target (
    id INTEGER PRIMARY KEY NOT NULL CHECK (id = 1),
    endpoint TEXT NOT NULL,
    region TEXT NOT NULL,
    bucket TEXT NOT NULL,
    prefix TEXT NOT NULL,
    access_key TEXT NOT NULL,
    sealed BLOB NOT NULL CHECK (
        typeof(sealed) = 'blob'
        AND length(sealed) BETWEEN 46 AND 301
        AND substr(sealed, 1, 1) = x'01'
        AND hex(substr(sealed, 2, 4)) = printf('%08X', key_id)
    ),
    key_id INTEGER NOT NULL CHECK (key_id BETWEEN 1 AND 4294967295),
    updated_at INTEGER NOT NULL
) STRICT;

-- What is backed up on a schedule: a database by its id, or `rakitra` for
-- Rakitra's own.
CREATE TABLE backup_schedules (
    subject TEXT PRIMARY KEY NOT NULL CHECK (
        subject = 'rakitra' OR length(subject) = 36
    ),
    interval_hours INTEGER NOT NULL CHECK (interval_hours BETWEEN 1 AND 720),
    keep INTEGER NOT NULL CHECK (keep BETWEEN 1 AND 365),
    -- When the last backup of the schedule started.
    started_at INTEGER
) STRICT;

-- The backups. A row outlives its database, so what is in storage can still
-- be restored into another one.
CREATE TABLE backups (
    id TEXT PRIMARY KEY NOT NULL CHECK (
        length(id) = 36
        AND id GLOB '????????-????-7???-????-????????????'
    ),
    -- NULL for Rakitra's own database.
    database_id TEXT,
    name TEXT NOT NULL,
    engine TEXT CHECK (
        engine IS NULL OR engine IN ('postgres', 'mariadb', 'valkey', 'mongodb')
    ),
    state TEXT NOT NULL CHECK (state IN ('running', 'stored', 'failed')),
    object_key TEXT NOT NULL,
    size_bytes INTEGER CHECK (size_bytes IS NULL OR size_bytes >= 0),
    error TEXT CHECK (error IS NULL OR length(CAST(error AS BLOB)) <= 1024),
    created_at INTEGER NOT NULL,
    finished_at INTEGER
) STRICT;

CREATE INDEX backups_of_database ON backups (database_id, created_at);

-- The last restore into each database.
CREATE TABLE restores (
    database_id TEXT PRIMARY KEY NOT NULL CHECK (length(database_id) = 36),
    backup_id TEXT NOT NULL CHECK (length(backup_id) = 36),
    state TEXT NOT NULL CHECK (state IN ('running', 'done', 'failed')),
    error TEXT CHECK (error IS NULL OR length(CAST(error AS BLOB)) <= 1024),
    started_at INTEGER NOT NULL,
    finished_at INTEGER
) STRICT;
