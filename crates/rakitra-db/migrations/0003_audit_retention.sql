-- 0003: audit log retention (ADR 0007).
-- A released migration never changes; corrections go in a new one.
--
-- An event may now be deleted, but only when it is at least 90 days old by
-- the database's clock AND it is the oldest event left: history is cut from
-- the start, never with holes. Retention policy (how old is too old) lives
-- in rakitrad; these triggers are the floor no query can go below.

DROP TRIGGER audit_log_no_delete;

-- 7776000000 ms = 90 days.
CREATE TRIGGER audit_log_delete_old_only BEFORE DELETE ON audit_log
WHEN OLD.at > CAST(unixepoch('subsec') * 1000 AS INTEGER) - 7776000000
BEGIN
    SELECT RAISE(ABORT, 'audit_log keeps events for at least 90 days');
END;

CREATE TRIGGER audit_log_delete_oldest_first BEFORE DELETE ON audit_log
WHEN OLD.seq <> (SELECT min(seq) FROM audit_log)
BEGIN
    SELECT RAISE(ABORT, 'audit_log is only cut from its oldest event');
END;

-- Without this, INSERT OR REPLACE could delete an old event (now allowed)
-- and put a forged one in its place under the same seq or id.
CREATE TRIGGER audit_log_no_replace BEFORE INSERT ON audit_log
WHEN EXISTS (SELECT 1 FROM audit_log WHERE seq = NEW.seq OR id = NEW.id)
BEGIN
    SELECT RAISE(ABORT, 'audit_log is append-only');
END;
