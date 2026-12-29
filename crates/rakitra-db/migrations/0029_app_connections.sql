-- 0029: connections between apps and the strict flag (ADR 0049).
-- A released migration never changes; corrections go in a new one.

ALTER TABLE apps ADD COLUMN strict INTEGER NOT NULL DEFAULT 0 CHECK (strict IN (0, 1));

-- A connection points at an app or at an address, never both.
CREATE TABLE connections (
    source_app_id  TEXT    NOT NULL REFERENCES apps (id),
    name           TEXT    NOT NULL CHECK (length(name) BETWEEN 1 AND 32),
    target_app_id  TEXT    REFERENCES apps (id),
    target_address TEXT    CHECK (length(target_address) BETWEEN 9 AND 21),
    port           INTEGER NOT NULL UNIQUE CHECK (port BETWEEN 30000 AND 30999),
    created_at     INTEGER NOT NULL CHECK (created_at >= 0),
    PRIMARY KEY (source_app_id, name),
    CHECK ((target_app_id IS NULL) <> (target_address IS NULL))
) STRICT;

CREATE INDEX connections_by_target ON connections (target_app_id);
