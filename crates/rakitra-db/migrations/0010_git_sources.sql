-- 0010: each app's Git source (ADR 0011, amendment 3.5c).
-- A released migration never changes; corrections go in a new one.
--
-- rakitrad checks the URL and the branch against the rules of GitUrl and
-- GitBranch before it writes them; the CHECKs keep what a row can hold
-- close to those rules. The row goes with its app, in the transaction
-- that deletes the app.

CREATE TABLE git_sources (
    app_id TEXT PRIMARY KEY NOT NULL REFERENCES apps (id) ON DELETE RESTRICT,
    -- https://<host>/<path>, ASCII, at most 512 characters.
    url TEXT NOT NULL CHECK (
        length(CAST(url AS BLOB)) BETWEEN 13 AND 512
        AND length(url) = length(CAST(url AS BLOB))
        AND url GLOB 'https://?*/?*'
    ),
    -- ASCII, 1 to 255 characters.
    branch TEXT NOT NULL CHECK (
        length(CAST(branch AS BLOB)) BETWEEN 1 AND 255
        AND length(branch) = length(CAST(branch AS BLOB))
    ),
    -- Unix time in milliseconds.
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
) STRICT;
