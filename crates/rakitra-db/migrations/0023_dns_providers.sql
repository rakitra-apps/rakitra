-- 0023: the credentials of DNS providers, for DNS-01 (ADR 0042). A released
-- migration never changes; corrections go in a new one.
--
-- `config` holds what is not secret (a zone, an endpoint) as JSON the
-- provider's code reads. `sealed` holds the secret (a token, a TSIG key)
-- only as rakitra-crypto seals it (format version 1, key `rakitra
-- dns-provider v1`, the id in its AAD), so credentials moved to another
-- row do not open. `key_id` repeats the id in the sealed header, as for the
-- other secrets, so a rotation finds the rows on an old key from the index.

CREATE TABLE dns_providers (
    id TEXT PRIMARY KEY NOT NULL CHECK (
        length(CAST(id AS BLOB)) = 36
        AND id GLOB '????????-????-7???-[89ab]???-????????????'
        AND id NOT GLOB '*[^0-9a-f-]*'
        AND length(id) - length(replace(id, '-', '')) = 4
    ),
    -- What the owner calls it: lowercase letters, digits and hyphens.
    name TEXT NOT NULL UNIQUE CHECK (
        length(CAST(name AS BLOB)) BETWEEN 1 AND 63
        AND name NOT GLOB '*[^a-z0-9-]*'
        AND name NOT GLOB '-*'
        AND name NOT GLOB '*-'
    ),
    -- Which provider's code reads it, such as `cloudflare` or `rfc2136`.
    kind TEXT NOT NULL CHECK (
        length(CAST(kind AS BLOB)) BETWEEN 1 AND 32
        AND kind NOT GLOB '*[^a-z0-9-]*'
    ),
    config TEXT NOT NULL CHECK (
        length(CAST(config AS BLOB)) <= 2048
        AND json_valid(config)
        AND json_type(config) = 'object'
    ),
    -- 0x01, the key id, a 24-byte nonce, the credentials (1 to 4096 bytes)
    -- and a 16-byte tag.
    sealed BLOB NOT NULL CHECK (
        typeof(sealed) = 'blob'
        AND length(sealed) BETWEEN 46 AND 4141
        AND substr(sealed, 1, 1) = x'01'
        AND hex(substr(sealed, 2, 4)) = printf('%08X', key_id)
    ),
    key_id INTEGER NOT NULL CHECK (key_id BETWEEN 1 AND 4294967295),
    -- Unix time in milliseconds.
    created_at INTEGER NOT NULL
) STRICT;
