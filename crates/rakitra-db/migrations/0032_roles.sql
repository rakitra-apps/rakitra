-- 0032: roles and project scopes (ADR 0058). `users.role` gains `member`,
-- and `grants` says what a member may do where.
-- A released migration never changes; corrections go in a new one.
--
-- SQLite cannot change a CHECK, so `users` is rebuilt (the procedure of its
-- documentation, with foreign keys off, which the runner arranges for this
-- version and checks before the commit).

CREATE TABLE users_new (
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
    -- An owner may do everything; a member only what a grant says.
    role TEXT NOT NULL CHECK (role IN ('owner', 'member')),
    -- Unix time in milliseconds.
    created_at INTEGER NOT NULL
) STRICT;

INSERT INTO users_new (id, username, role, created_at)
    SELECT id, username, role, created_at FROM users;

DROP TABLE users;
ALTER TABLE users_new RENAME TO users;

-- What a grant's (environment, project) pair points at.
CREATE UNIQUE INDEX environments_in_project ON environments (id, project_id);

CREATE TABLE grants (
    user_id TEXT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    project_id TEXT NOT NULL REFERENCES projects (id) ON DELETE CASCADE,
    -- NULL for the whole project.
    environment_id TEXT,
    role TEXT NOT NULL CHECK (role IN ('viewer', 'developer', 'admin')),
    -- Unix time in milliseconds.
    created_at INTEGER NOT NULL,
    -- An environment grant names the project the environment is in.
    FOREIGN KEY (environment_id, project_id)
        REFERENCES environments (id, project_id) ON DELETE CASCADE
) STRICT;

-- At most one grant per user and scope. NULLs are distinct in a UNIQUE
-- index, so each kind of scope has its own.
CREATE UNIQUE INDEX grants_project_once ON grants (user_id, project_id)
WHERE environment_id IS NULL;
CREATE UNIQUE INDEX grants_environment_once ON grants (user_id, environment_id)
WHERE environment_id IS NOT NULL;

CREATE INDEX grants_project ON grants (project_id);
CREATE INDEX grants_environment ON grants (environment_id) WHERE environment_id IS NOT NULL;
