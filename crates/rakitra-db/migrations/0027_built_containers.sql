-- 0027: a container app without an image is built from its source (ADR 0045,
-- amendment 1.4). A released migration never changes; corrections go in a
-- new one.
--
-- The check of 0025 asked for an image on every container app. It belongs to
-- the column, so the column is replaced, which keeps the table and every
-- reference to it.

ALTER TABLE apps
    ADD COLUMN pulled_image TEXT
    CHECK (pulled_image IS NULL
        OR (runtime <> 'native'
            AND length(CAST(pulled_image AS BLOB)) BETWEEN 1 AND 255));

UPDATE apps SET pulled_image = image;

ALTER TABLE apps DROP COLUMN image;

ALTER TABLE apps RENAME COLUMN pulled_image TO image;
