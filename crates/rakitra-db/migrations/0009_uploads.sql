-- 0009: uploads still being received (ADR 0011, amendment 3.5a).
-- A released migration never changes; corrections go in a new one.
--
-- An upload is queued before its archive is read, so that nothing removes
-- the source it writes, and a row here keeps the deploy engine from taking
-- it until the source is complete. The row goes when the source is in
-- place, in the transaction that fails the upload, or at the next start,
-- which fails every upload left here.

CREATE TABLE receiving_uploads (
    deployment_id TEXT PRIMARY KEY NOT NULL
        REFERENCES deployments (id) ON DELETE RESTRICT
) STRICT;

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
