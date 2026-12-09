-- 0001: settings and the append-only audit log.
-- A released migration never changes; corrections go in a new one.
-- Lengths are in bytes (CAST AS BLOB), as in the Rust checks: length() on
-- text would count characters.

CREATE TABLE settings (
    key TEXT PRIMARY KEY NOT NULL
        CHECK (length(CAST(key AS BLOB)) BETWEEN 1 AND 128),
    value TEXT NOT NULL
        CHECK (length(CAST(value AS BLOB)) <= 65536),
    -- Unix time in milliseconds.
    updated_at INTEGER NOT NULL
) STRICT;

CREATE TABLE audit_log (
    -- Insertion order. AUTOINCREMENT: a number is never handed out twice,
    -- even after old rows are removed, so paging cursors stay valid.
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    id TEXT NOT NULL UNIQUE
        CHECK (length(CAST(id AS BLOB)) = 36),
    -- Unix time in milliseconds.
    at INTEGER NOT NULL,
    actor TEXT NOT NULL
        CHECK (length(CAST(actor AS BLOB)) BETWEEN 1 AND 256),
    action TEXT NOT NULL
        CHECK (length(CAST(action AS BLOB)) BETWEEN 1 AND 256),
    target TEXT
        CHECK (target IS NULL OR length(CAST(target AS BLOB)) BETWEEN 1 AND 256),
    source TEXT NOT NULL
        CHECK (length(CAST(source AS BLOB)) BETWEEN 1 AND 256)
) STRICT;

-- Append-only for row statements: rows can be added, never changed or
-- removed. With recursive_triggers on (set on every connection), the
-- deletes that INSERT OR REPLACE would make fire these triggers too.
-- Schema statements (DROP, ALTER) are not covered; only migrations run
-- those.
CREATE TRIGGER audit_log_no_update BEFORE UPDATE ON audit_log
BEGIN
    SELECT RAISE(ABORT, 'audit_log is append-only');
END;

CREATE TRIGGER audit_log_no_delete BEFORE DELETE ON audit_log
BEGIN
    SELECT RAISE(ABORT, 'audit_log is append-only');
END;
