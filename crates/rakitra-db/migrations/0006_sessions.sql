-- 0006: server-side sessions (step 2.2).
-- A released migration never changes; corrections go in a new one.
--
-- A session is found by the SHA-256 of its token under rakitra-auth's
-- label, never by the token itself: reading this table opens no session.
-- `id` names a session to list and revoke it, and is no secret. Times are
-- Unix milliseconds. A session is good while now is before `expires_at`
-- (the absolute timeout) and within the idle timeout of `last_seen_at`;
-- rakitrad holds both limits. `sudo_until` ends the re-authenticated
-- window in which sensitive actions are allowed. Revoking deletes the row.

CREATE TABLE sessions (
    id TEXT PRIMARY KEY NOT NULL CHECK (
        length(CAST(id AS BLOB)) = 36
        AND id GLOB '????????-????-7???-[89ab]???-????????????'
        AND id NOT GLOB '*[^0-9a-f-]*'
        AND length(id) - length(replace(id, '-', '')) = 4
    ),
    user_id TEXT NOT NULL REFERENCES users (id) ON DELETE RESTRICT,
    token_hash BLOB NOT NULL UNIQUE CHECK (length(token_hash) = 32),
    created_at INTEGER NOT NULL,
    last_seen_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    sudo_until INTEGER,
    -- Where it signed in from, as in the audit log.
    source TEXT NOT NULL CHECK (length(CAST(source AS BLOB)) BETWEEN 1 AND 256),
    -- The client's User-Agent, printable ASCII only, to tell sessions apart.
    user_agent TEXT CHECK (
        user_agent IS NULL OR (
            length(CAST(user_agent AS BLOB)) BETWEEN 1 AND 256
            AND user_agent NOT GLOB '*[^ -~]*'
        )
    ),
    CHECK (
        last_seen_at >= created_at
        AND expires_at > created_at
        AND (sudo_until IS NULL OR (sudo_until > created_at AND sudo_until <= expires_at))
    )
) STRICT;

CREATE INDEX sessions_user ON sessions (user_id, last_seen_at);
CREATE INDEX sessions_expiry ON sessions (expires_at);

-- At most 16 sessions per user: signing in again drops the oldest first.
CREATE TRIGGER sessions_at_most_16 BEFORE INSERT ON sessions
WHEN (SELECT count(*) FROM sessions WHERE user_id = NEW.user_id) >= 16
BEGIN
    SELECT RAISE(ABORT, 'a user has at most 16 sessions');
END;

-- A session keeps its id, user, token and start for life; only its last
-- use and its sudo window move, and the last use never goes back.
CREATE TRIGGER sessions_stay_put BEFORE UPDATE ON sessions
WHEN NEW.id IS NOT OLD.id
    OR NEW.user_id IS NOT OLD.user_id
    OR NEW.token_hash IS NOT OLD.token_hash
    OR NEW.created_at IS NOT OLD.created_at
    OR NEW.expires_at IS NOT OLD.expires_at
    OR NEW.source IS NOT OLD.source
    OR NEW.user_agent IS NOT OLD.user_agent
    OR NEW.last_seen_at < OLD.last_seen_at
BEGIN
    SELECT RAISE(ABORT, 'a session only moves its last use forward and its sudo window');
END;
