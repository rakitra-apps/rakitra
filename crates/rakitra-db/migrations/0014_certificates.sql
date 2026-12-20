-- 0014: the certificate of each domain, with its private key (ADR 0018).
-- A released migration never changes; corrections go in a new one.
--
-- The private key is stored only as rakitra-crypto seals it (format
-- version 1, key `rakitra certificate-key v1`, the domain id in its AAD),
-- so a key moved to another row does not open. `key_id` repeats the id in
-- the sealed header, as for the other secrets, so a rotation finds the rows
-- on an old key from the index.
--
-- A certificate belongs to its domain: it goes first, in the transaction
-- that removes the domain.

CREATE TABLE certificates (
    domain_id TEXT PRIMARY KEY NOT NULL REFERENCES domains (id) ON DELETE RESTRICT,
    -- Which certificate it is: a new one for the domain gets a new id.
    certificate_id TEXT NOT NULL UNIQUE CHECK (
        length(CAST(certificate_id AS BLOB)) = 36
        AND certificate_id GLOB '????????-????-7???-[89ab]???-????????????'
        AND certificate_id NOT GLOB '*[^0-9a-f-]*'
        AND length(certificate_id) - length(replace(certificate_id, '-', '')) = 4
    ),
    -- The chain as PEM, the domain's own certificate first.
    chain TEXT NOT NULL CHECK (length(CAST(chain AS BLOB)) BETWEEN 1 AND 65536),
    -- 0x01, the key id, a 24-byte nonce, the private key (1 to 16384 bytes)
    -- and a 16-byte tag.
    sealed BLOB NOT NULL CHECK (
        typeof(sealed) = 'blob'
        AND length(sealed) BETWEEN 46 AND 16429
        AND substr(sealed, 1, 1) = x'01'
        AND hex(substr(sealed, 2, 4)) = printf('%08X', key_id)
    ),
    key_id INTEGER NOT NULL CHECK (key_id BETWEEN 1 AND 4294967295),
    -- The certificate's validity, and when it was stored: Unix time in
    -- milliseconds.
    not_before INTEGER NOT NULL,
    not_after INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    CHECK (not_before < not_after)
) STRICT;

CREATE INDEX certificates_key ON certificates (key_id);
