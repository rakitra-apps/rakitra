-- 0008: apps deleted from the database whose units, data, user and
-- directories the deploy engine has yet to remove (ADR 0011).
-- A released migration never changes; corrections go in a new one.
--
-- A row is written in the transaction that deletes the app and removed
-- once everything of the app is gone, so the work outlives a restart, and
-- no new app takes the name before then.

CREATE TABLE app_cleanups (
    -- An app name: as in migration 0002.
    name TEXT PRIMARY KEY NOT NULL CHECK (
        length(CAST(name AS BLOB)) BETWEEN 1 AND 29
        AND length(name) = length(CAST(name AS BLOB))
        AND name GLOB '[a-z]*'
        AND name NOT GLOB '*[^a-z0-9-]*'
        AND name NOT GLOB '*-'
        AND instr(name, '--') = 0
    ),
    -- Unix time in milliseconds.
    deleted_at INTEGER NOT NULL
) STRICT;

-- The ports the deleted app's instances had: its units may still listen
-- there, so no new instance gets one until the cleanup is done.
CREATE TABLE cleanup_ports (
    port INTEGER PRIMARY KEY NOT NULL CHECK (port BETWEEN 20000 AND 29999),
    name TEXT NOT NULL REFERENCES app_cleanups (name) ON DELETE RESTRICT
) STRICT;

