-- 0026: deploying a container app (ADR 0045, amendment 1.3).
-- A released migration never changes; corrections go in a new one.
--
-- A deployment can have the kind 'image', which SQLite can only add by
-- rebuilding the table (foreign keys off, which the runner arranges for
-- this version and checks before the commit).

CREATE TABLE deployments_new (
    id TEXT PRIMARY KEY NOT NULL CHECK (
        length(CAST(id AS BLOB)) = 36
        AND id GLOB '????????-????-7???-[89ab]???-????????????'
        AND id NOT GLOB '*[^0-9a-f-]*'
        AND length(id) - length(replace(id, '-', '')) = 4
    ),
    app_id TEXT NOT NULL REFERENCES apps (id) ON DELETE RESTRICT,
    release_id TEXT REFERENCES releases (id) ON DELETE SET NULL,
    kind TEXT NOT NULL CHECK (kind IN ('rollback', 'upload', 'git', 'image')),
    state TEXT NOT NULL CHECK (
        state IN ('queued', 'building', 'starting', 'switching', 'live', 'failed')
    ),
    failure TEXT CHECK (
        failure IN ('interrupted', 'build_failed', 'start_failed', 'helper_failed')
    ),
    -- Who asked for it, as the audit log names them; the audit text rules
    -- beyond its length and NUL are Rust's (Actor::new).
    actor TEXT NOT NULL CHECK (
        length(CAST(actor AS BLOB)) BETWEEN 1 AND 256
        AND instr(CAST(actor AS BLOB), x'00') = 0
    ),
    created_at INTEGER NOT NULL,
    finished_at INTEGER,
    -- What an image deployment asked for, as the app named it then.
    image TEXT CHECK (
        (image IS NULL) = (kind <> 'image')
        AND (image IS NULL OR length(CAST(image AS BLOB)) BETWEEN 1 AND 255)
    ),
    -- A failure says why, and only a failed deployment has one.
    CHECK ((state = 'failed') = (failure IS NOT NULL)),
    -- Only a finished deployment has finished.
    CHECK ((state IN ('live', 'failed')) = (finished_at IS NOT NULL)),
    -- A rollback names its release from the start.
    CHECK (kind <> 'rollback' OR release_id IS NOT NULL OR state IN ('live', 'failed'))
) STRICT;

INSERT INTO deployments_new
    (id, app_id, release_id, kind, state, failure, actor, created_at, finished_at)
    SELECT id, app_id, release_id, kind, state, failure, actor, created_at, finished_at
    FROM deployments;

-- It reads deployments, so renaming the new table would fail while it exists.
DROP TRIGGER receiving_uploads_queued;
DROP TABLE deployments;
ALTER TABLE deployments_new RENAME TO deployments;


CREATE INDEX deployments_app ON deployments (app_id, id);

-- One deployment at work per app; the others wait in the queue.
CREATE UNIQUE INDEX deployments_one_at_work ON deployments (app_id)
WHERE state IN ('building', 'starting', 'switching');

-- At most 10 deployments wait per app.
CREATE TRIGGER deployments_queue_at_most_10 BEFORE INSERT ON deployments
WHEN NEW.state = 'queued'
    AND (SELECT count(*) FROM deployments
         WHERE app_id = NEW.app_id AND state = 'queued') >= 10
BEGIN
    SELECT RAISE(ABORT, 'an app has at most 10 queued deployments');
END;

-- Only a queued upload is received.
CREATE TRIGGER receiving_uploads_queued BEFORE INSERT ON receiving_uploads
WHEN NOT EXISTS (SELECT 1 FROM deployments
                 WHERE id = NEW.deployment_id AND kind = 'upload' AND state = 'queued')
BEGIN
    SELECT RAISE(ABORT, 'only a queued upload is received');
END;

-- A deployment leaves the queue only once its upload is received.
CREATE TRIGGER receiving_uploads_stay_queued BEFORE UPDATE OF state ON deployments
WHEN OLD.state = 'queued' AND NEW.state <> 'queued'
    AND EXISTS (SELECT 1 FROM receiving_uploads WHERE deployment_id = OLD.id)
BEGIN
    SELECT RAISE(ABORT, 'an upload being received stays queued');
END;

-- The releases that are images. The release row itself says `image`; it has
-- no program.
CREATE TABLE image_releases (
    release_id TEXT PRIMARY KEY NOT NULL REFERENCES releases (id) ON DELETE CASCADE,
    image TEXT NOT NULL CHECK (
        length(CAST(image AS BLOB)) BETWEEN 1 AND 327
        AND image GLOB '*?/?*@sha256:*'
    )
) STRICT;

-- What relaxes the defaults of a container app. Capabilities are a list
-- separated by commas, in Rust's order; empty for none.
ALTER TABLE apps
    ADD COLUMN writable_root INTEGER NOT NULL DEFAULT 0
    CHECK (writable_root IN (0, 1) AND (writable_root = 0 OR runtime <> 'native'));

ALTER TABLE apps
    ADD COLUMN capabilities TEXT NOT NULL DEFAULT ''
    CHECK (length(CAST(capabilities AS BLOB)) <= 64
        AND capabilities NOT GLOB '*[^A-Z_,]*'
        AND (capabilities = '' OR runtime <> 'native'));
