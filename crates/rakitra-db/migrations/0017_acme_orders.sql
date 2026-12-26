-- When each ACME order started, to keep to the cap on new orders (ADR 0019).
-- The log is bookkeeping of this server alone: no audit entry, no key.
CREATE TABLE acme_orders (
    -- Unix time in milliseconds.
    started_at INTEGER NOT NULL
) STRICT;

CREATE INDEX acme_orders_started_at ON acme_orders (started_at);
