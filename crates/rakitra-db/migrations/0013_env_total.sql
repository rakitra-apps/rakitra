-- 0013: at most 1 MiB of env vars per app (ADR 0015).
-- A released migration never changes; corrections go in a new one.
--
-- A variable counts as a process environment holds it: its name, `=`, its
-- value and a closing NUL. The value's length is the sealed value's less
-- the 45 bytes around it (version, key id, nonce and tag), so the total is
-- `length(name) + length(value) - 43` per row, found without opening any
-- value. The env file written from these is never more than twice the
-- total, so it fits in the helper's 2 MiB.
--
-- Rows stored before this migration are left as they are: the triggers
-- only refuse a write that would end over the limit.

CREATE TRIGGER env_vars_total_on_insert BEFORE INSERT ON env_vars
WHEN (
    SELECT coalesce(sum(length(CAST(name AS BLOB)) + length(value) - 43), 0)
    FROM env_vars WHERE app_id = NEW.app_id
) + length(CAST(NEW.name AS BLOB)) + length(NEW.value) - 43 > 1048576
BEGIN
    SELECT RAISE(ABORT, 'an app holds at most 1 MiB of env vars');
END;

CREATE TRIGGER env_vars_total_on_update BEFORE UPDATE OF value ON env_vars
WHEN length(NEW.value) > length(OLD.value) AND (
    SELECT coalesce(sum(length(CAST(name AS BLOB)) + length(value) - 43), 0)
    FROM env_vars WHERE app_id = NEW.app_id AND name <> NEW.name
) + length(CAST(NEW.name AS BLOB)) + length(NEW.value) - 43 > 1048576
BEGIN
    SELECT RAISE(ABORT, 'an app holds at most 1 MiB of env vars');
END;
