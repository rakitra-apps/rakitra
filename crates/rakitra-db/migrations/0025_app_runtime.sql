-- 0025: how an app runs (ADR 0045, amendment 1.2)
-- A released migration never changes; corrections go in a new one.
--
-- A native app has no image and no container port; a container app has
-- both. 'docker' is accepted from the start, because adding it later would
-- rebuild a table that other tables point at.

ALTER TABLE apps
    ADD COLUMN runtime TEXT NOT NULL DEFAULT 'native'
    CHECK (runtime IN ('native', 'podman', 'docker'));

ALTER TABLE apps
    ADD COLUMN image TEXT
    CHECK ((image IS NULL) = (runtime = 'native')
        AND (image IS NULL OR length(CAST(image AS BLOB)) BETWEEN 1 AND 255));

ALTER TABLE apps
    ADD COLUMN container_port INTEGER
    CHECK ((container_port IS NULL) = (runtime = 'native')
        AND (container_port IS NULL OR container_port BETWEEN 1 AND 65535));
