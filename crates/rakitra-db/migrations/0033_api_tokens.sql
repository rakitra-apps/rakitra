-- 0033: API tokens (ADR 0059).
-- A released migration never changes; corrections go in a new one.

CREATE TABLE api_tokens (
    id TEXT PRIMARY KEY NOT NULL CHECK (
        length(CAST(id AS BLOB)) = 36
        AND id GLOB '????????-????-7???-[89ab]???-????????????'
        AND id NOT GLOB '*[^0-9a-f-]*'
        AND length(id) - length(replace(id, '-', '')) = 4
    ),
    user_id TEXT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    project_id TEXT NOT NULL REFERENCES projects (id) ON DELETE CASCADE,
    name TEXT NOT NULL CHECK (length(CAST(name AS BLOB)) BETWEEN 1 AND 63),
    access TEXT NOT NULL CHECK (access IN ('read', 'write')),
    -- SHA-256 of the token; the token itself is never stored.
    token_hash BLOB NOT NULL UNIQUE CHECK (length(token_hash) = 32),
    -- Unix time in milliseconds.
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL CHECK (expires_at > created_at),
    last_used_at INTEGER
) STRICT;

CREATE UNIQUE INDEX api_tokens_name_once ON api_tokens (user_id, name);
CREATE INDEX api_tokens_project ON api_tokens (project_id);
