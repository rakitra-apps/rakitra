-- 0031: which container uses which secrets and configs (ADR 0052). A released
-- migration never changes; corrections go in a new one.
--
-- The files a container reads are in memory and gone after a reboot, so
-- rakitrad keeps what it needs to write them again and to start the container.
-- No value is here, only names.

CREATE TABLE server_container_items (
    server_id TEXT NOT NULL REFERENCES servers (id) ON DELETE CASCADE,
    engine TEXT NOT NULL CHECK (engine IN ('docker', 'podman')),
    container TEXT NOT NULL CHECK (
        length(CAST(container AS BLOB)) BETWEEN 1 AND 128
    ),
    -- The id the engine gave it, which also names it.
    container_id TEXT NOT NULL CHECK (
        length(CAST(container_id AS BLOB)) <= 128
    ),
    pod TEXT CHECK (length(CAST(pod AS BLOB)) BETWEEN 1 AND 128),
    kind TEXT NOT NULL CHECK (kind IN ('secret', 'config')),
    name TEXT NOT NULL CHECK (length(CAST(name AS BLOB)) BETWEEN 1 AND 63),
    -- Whether it starts by itself after a reboot.
    restarts INTEGER NOT NULL CHECK (restarts IN (0, 1)),
    -- Whether someone stopped it in Rakitra, so it stays stopped.
    stopped INTEGER NOT NULL CHECK (stopped IN (0, 1)),
    PRIMARY KEY (server_id, engine, container, kind, name)
) STRICT, WITHOUT ROWID;
