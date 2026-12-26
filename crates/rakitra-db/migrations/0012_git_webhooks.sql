-- 0012: the webhook of an app's Git source and the deliveries it took
-- (ADR 0014).
-- A released migration never changes; corrections go in a new one.
--
-- The secret is stored only as rakitra-crypto seals it (format version 1,
-- key `rakitra webhook v1`, the app id in its AAD), so a secret moved to
-- another row does not open. `key_id` repeats the id in the sealed header,
-- as for env vars and Git tokens, so a rotation finds the rows on an old
-- key from the index.
--
-- A webhook belongs to its Git source: it goes first, in the transaction
-- that deletes the source or the app, and in the one that points the
-- source at another repository, whose old host still holds the secret.

CREATE TABLE git_webhooks (
    app_id TEXT PRIMARY KEY NOT NULL REFERENCES git_sources (app_id) ON DELETE RESTRICT,
    -- 0x01, the key id, a 24-byte nonce, the 32-byte secret and a 16-byte
    -- tag: 77 bytes.
    sealed BLOB NOT NULL CHECK (
        typeof(sealed) = 'blob'
        AND length(sealed) = 77
        AND substr(sealed, 1, 1) = x'01'
        AND hex(substr(sealed, 2, 4)) = printf('%08X', key_id)
    ),
    key_id INTEGER NOT NULL CHECK (key_id BETWEEN 1 AND 4294967295),
    -- Unix time in milliseconds.
    created_at INTEGER NOT NULL
) STRICT;

CREATE INDEX git_webhooks_key ON git_webhooks (key_id);

-- The deliveries an app's webhook took, kept 7 days so that one sent again
-- deploys only once. Rows of an app go in the transaction that deletes it.
CREATE TABLE webhook_deliveries (
    app_id TEXT NOT NULL REFERENCES apps (id) ON DELETE RESTRICT,
    provider TEXT NOT NULL CHECK (provider IN ('github', 'gitlab')),
    -- WebhookDelivery: 1 to 64 of A-Z a-z 0-9 -.
    delivery TEXT NOT NULL CHECK (
        length(CAST(delivery AS BLOB)) BETWEEN 1 AND 64
        AND length(delivery) = length(CAST(delivery AS BLOB))
        AND delivery NOT GLOB '*[^A-Za-z0-9-]*'
    ),
    -- Unix time in milliseconds.
    received_at INTEGER NOT NULL,
    PRIMARY KEY (app_id, provider, delivery)
) STRICT, WITHOUT ROWID;

CREATE INDEX webhook_deliveries_received ON webhook_deliveries (received_at);
