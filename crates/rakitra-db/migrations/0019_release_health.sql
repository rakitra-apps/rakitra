-- The path each release's HTTP health check asks for (ADR 0021). A release
-- without a row is healthy once its port takes a connection.
CREATE TABLE release_health (
    release_id TEXT PRIMARY KEY NOT NULL REFERENCES releases (id) ON DELETE CASCADE,
    path TEXT NOT NULL CHECK (
        length(CAST(path AS BLOB)) BETWEEN 1 AND 256
        AND path GLOB '/*'
        AND path NOT GLOB '*[^A-Za-z0-9/._~-]*'
    )
) STRICT;
