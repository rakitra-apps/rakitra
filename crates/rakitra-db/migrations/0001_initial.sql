-- 0001: settings and the append-only audit log.
-- A released migration never changes; corrections go in a new one.

CREATE TABLE settings (
    key TEXT PRIMARY KEY NOT NULL
        CHECK (length(key) BETWEEN 1 AND 128),
    value TEXT NOT NULL
        CHECK (length(CAST(value AS BLOB)) <= 65536),
    -- Unix time in milliseconds.
    updated_at INTEGER NOT NULL
) STRICT;

CREATE TABLE audit_log (
    -- Insertion order; never reused because rows are never deleted.
    seq INTEGER PRIMARY KEY,
    id TEXT NOT NULL UNIQUE
        CHECK (length(id) = 36),
    -- Unix time in milliseconds.
    at INTEGER NOT NULL,
    actor TEXT NOT NULL
        CHECK (length(actor) BETWEEN 1 AND 256),
    action TEXT NOT NULL
        CHECK (length(action) BETWEEN 1 AND 256),
    target TEXT
        CHECK (target IS NULL OR length(target) BETWEEN 1 AND 256),
    source TEXT NOT NULL
        CHECK (length(source) BETWEEN 1 AND 256)
) STRICT;

-- Append-only: rows can be added, never changed or removed. With
-- recursive_triggers on (set on every connection), the deletes that
-- INSERT OR REPLACE would make fire these triggers too.
CREATE TRIGGER audit_log_no_update BEFORE UPDATE ON audit_log
BEGIN
    SELECT RAISE(ABORT, 'audit_log is append-only');
END;

CREATE TRIGGER audit_log_no_delete BEFORE DELETE ON audit_log
BEGIN
    SELECT RAISE(ABORT, 'audit_log is append-only');
END;
