-- 0024: where a deleted app ran, so that its cleanup reaches that server
-- and not only the main one (ADR 0043).
-- A released migration never changes; corrections go in a new one.
--
-- NULL only for a row written before this migration.

ALTER TABLE app_cleanups
    ADD COLUMN server_id TEXT REFERENCES servers (id) ON DELETE RESTRICT;
