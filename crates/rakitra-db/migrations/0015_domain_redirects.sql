-- 0015: domains that only redirect to another domain (ADR 0018).
-- A released migration never changes; corrections go in a new one.
--
-- `redirect_to` is the domain whose host visitors are sent to. That the
-- target is a hostname, not a wildcard, of the same app, and does not
-- redirect itself is checked by the writer when the domain is added:
-- none of the three can change afterwards. A domain others redirect to
-- cannot be deleted.

ALTER TABLE domains ADD COLUMN redirect_to TEXT
    REFERENCES domains (id) ON DELETE RESTRICT
    CHECK (redirect_to <> id);

CREATE INDEX domains_redirect_to ON domains (redirect_to) WHERE redirect_to IS NOT NULL;
