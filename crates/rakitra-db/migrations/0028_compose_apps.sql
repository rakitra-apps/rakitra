-- 0028: an app of several services read from the Compose file of its source
-- (ADR 0046). A released migration never changes; corrections go in a new
-- one.

ALTER TABLE apps
    ADD COLUMN compose INTEGER NOT NULL DEFAULT 0
    CHECK (compose IN (0, 1)
        AND (compose = 0 OR (runtime <> 'native' AND image IS NULL)));

-- The releases that are the services of a Compose app, as JSON with every
-- image by digest, so that a rollback runs exactly what ran before.
CREATE TABLE compose_releases (
    release_id TEXT PRIMARY KEY NOT NULL REFERENCES releases (id) ON DELETE CASCADE,
    services TEXT NOT NULL CHECK (length(CAST(services AS BLOB)) BETWEEN 2 AND 1048576)
) STRICT;
