-- 0020: the panel's own domain (ADR 0023). `domains.app_id` may be NULL for
-- it, so its certificate is issued and renewed like any domain's.
-- A released migration never changes; corrections go in a new one.
--
-- SQLite cannot drop NOT NULL, so the table is rebuilt (the procedure of
-- its documentation, with foreign keys off, which the runner arranges for
-- this version and checks before the commit).

CREATE TABLE domains_new (
    id TEXT PRIMARY KEY NOT NULL CHECK (
        length(CAST(id AS BLOB)) = 36
        AND id GLOB '????????-????-7???-[89ab]???-????????????'
        AND id NOT GLOB '*[^0-9a-f-]*'
        AND length(id) - length(replace(id, '-', '')) = 4
    ),
    -- NULL for the panel's own domain, of which there is at most one.
    app_id TEXT REFERENCES apps (id) ON DELETE RESTRICT,
    -- The hostname, or for a wildcard the hostname under its `*.`.
    host TEXT NOT NULL,
    wildcard INTEGER NOT NULL CHECK (wildcard IN (0, 1)),
    created_at INTEGER NOT NULL,
    redirect_to TEXT REFERENCES domains_new (id) ON DELETE RESTRICT
        CHECK (redirect_to <> id),
    -- A host belongs to one app. An exact host and a wildcard over it may
    -- both exist; the exact one wins when routing.
    UNIQUE (host, wildcard),
    -- A canonical hostname: lowercase ASCII letters, digits, `-` and `.`;
    -- at least two labels of 1 to 63 characters without `-` at either
    -- edge; `--` in a label's third and fourth characters only after `xn`;
    -- a last label that is not all digits; at most 253 characters with
    -- the `*.` of a wildcard.
    CHECK (
        length(CAST(host AS BLOB)) BETWEEN 1 AND 253 - 2 * wildcard
        AND length(host) = length(CAST(host AS BLOB))
        AND host NOT GLOB '*[^a-z0-9.-]*'
        AND instr(host, '.') > 0
        AND host NOT GLOB '.*'
        AND host NOT GLOB '*.'
        AND instr(host, '..') = 0
        AND host NOT GLOB '-*'
        AND host NOT GLOB '*-'
        AND instr(host, '.-') = 0
        AND instr(host, '-.') = 0
        AND host NOT GLOB '*[^.][^.][^.][^.][^.][^.][^.][^.][^.][^.][^.][^.][^.][^.][^.][^.][^.][^.][^.][^.][^.][^.][^.][^.][^.][^.][^.][^.][^.][^.][^.][^.][^.][^.][^.][^.][^.][^.][^.][^.][^.][^.][^.][^.][^.][^.][^.][^.][^.][^.][^.][^.][^.][^.][^.][^.][^.][^.][^.][^.][^.][^.][^.][^.]*'
        AND host NOT GLOB '[^x]?--*'
        AND host NOT GLOB '?[^n]--*'
        AND host NOT GLOB '*.[^x]?--*'
        AND host NOT GLOB '*.?[^n]--*'
        AND rtrim(host, '0123456789') NOT GLOB '*.'
    )
    ,
    -- The panel's domain is one exact host that redirects nowhere.
    CHECK (app_id IS NOT NULL OR (wildcard = 0 AND redirect_to IS NULL))
) STRICT;

INSERT INTO domains_new (id, app_id, host, wildcard, created_at, redirect_to)
    SELECT id, app_id, host, wildcard, created_at, redirect_to FROM domains;

DROP TABLE domains;
ALTER TABLE domains_new RENAME TO domains;

CREATE INDEX domains_app ON domains (app_id);
CREATE INDEX domains_redirect_to ON domains (redirect_to) WHERE redirect_to IS NOT NULL;
-- At most one domain has no app: the panel's.
CREATE UNIQUE INDEX domains_one_panel ON domains ((1)) WHERE app_id IS NULL;
