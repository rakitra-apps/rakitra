-- 0002: servers, projects, environments, apps and their domains.
-- A released migration never changes; corrections go in a new one.
--
-- Every CHECK spells in SQL the rule rakitra_core parses with, so the
-- database refuses what Rust refuses even past a bug; a test holds the two
-- to the same answers. `length(x) = length(CAST(x AS BLOB))` means ASCII
-- without NUL: length() counts characters up to the first NUL, the blob
-- length counts every byte. Ids are canonical UUIDv7 text.
--
-- Deleting is RESTRICT everywhere: a project with environments, an
-- environment with apps, an app with domains or a server with apps cannot
-- be deleted until they are gone. Nothing is ever deleted in a cascade.

CREATE TABLE servers (
    id TEXT PRIMARY KEY NOT NULL CHECK (
        length(CAST(id AS BLOB)) = 36
        AND id GLOB '????????-????-7???-[89ab]???-????????????'
        AND id NOT GLOB '*[^0-9a-f-]*'
        AND length(id) - length(replace(id, '-', '')) = 4
    ),
    name TEXT NOT NULL UNIQUE CHECK (
        length(CAST(name AS BLOB)) BETWEEN 1 AND 63
        AND length(name) = length(CAST(name AS BLOB))
        AND name GLOB '[a-z]*'
        AND name NOT GLOB '*[^a-z0-9-]*'
        AND name NOT GLOB '*-'
        AND instr(name, '--') = 0
    ),
    role TEXT NOT NULL CHECK (role IN ('main', 'worker')),
    -- Unix time in milliseconds.
    created_at INTEGER NOT NULL
) STRICT;

-- Exactly one main server: this allows at most one, and setup adds it.
CREATE UNIQUE INDEX servers_one_main ON servers (role) WHERE role = 'main';

CREATE TABLE projects (
    id TEXT PRIMARY KEY NOT NULL CHECK (
        length(CAST(id AS BLOB)) = 36
        AND id GLOB '????????-????-7???-[89ab]???-????????????'
        AND id NOT GLOB '*[^0-9a-f-]*'
        AND length(id) - length(replace(id, '-', '')) = 4
    ),
    name TEXT NOT NULL UNIQUE CHECK (
        length(CAST(name AS BLOB)) BETWEEN 1 AND 63
        AND length(name) = length(CAST(name AS BLOB))
        AND name GLOB '[a-z]*'
        AND name NOT GLOB '*[^a-z0-9-]*'
        AND name NOT GLOB '*-'
        AND instr(name, '--') = 0
    ),
    created_at INTEGER NOT NULL
) STRICT;

CREATE TABLE environments (
    id TEXT PRIMARY KEY NOT NULL CHECK (
        length(CAST(id AS BLOB)) = 36
        AND id GLOB '????????-????-7???-[89ab]???-????????????'
        AND id NOT GLOB '*[^0-9a-f-]*'
        AND length(id) - length(replace(id, '-', '')) = 4
    ),
    project_id TEXT NOT NULL REFERENCES projects (id) ON DELETE RESTRICT,
    name TEXT NOT NULL CHECK (
        length(CAST(name AS BLOB)) BETWEEN 1 AND 63
        AND length(name) = length(CAST(name AS BLOB))
        AND name GLOB '[a-z]*'
        AND name NOT GLOB '*[^a-z0-9-]*'
        AND name NOT GLOB '*-'
        AND instr(name, '--') = 0
    ),
    created_at INTEGER NOT NULL,
    UNIQUE (project_id, name)
) STRICT;

CREATE TABLE apps (
    id TEXT PRIMARY KEY NOT NULL CHECK (
        length(CAST(id AS BLOB)) = 36
        AND id GLOB '????????-????-7???-[89ab]???-????????????'
        AND id NOT GLOB '*[^0-9a-f-]*'
        AND length(id) - length(replace(id, '-', '')) = 4
    ),
    environment_id TEXT NOT NULL REFERENCES environments (id) ON DELETE RESTRICT,
    server_id TEXT NOT NULL REFERENCES servers (id) ON DELETE RESTRICT,
    -- Unique across the installation: the app runs as the Linux user
    -- rk-<name>, whichever server it is on. At most 29 characters, so that
    -- user name stays within 32.
    name TEXT NOT NULL UNIQUE CHECK (
        length(CAST(name AS BLOB)) BETWEEN 1 AND 29
        AND length(name) = length(CAST(name AS BLOB))
        AND name GLOB '[a-z]*'
        AND name NOT GLOB '*[^a-z0-9-]*'
        AND name NOT GLOB '*-'
        AND instr(name, '--') = 0
    ),
    -- NULL: no limit of its own. Whole KiB from 16 MiB to 1 TiB.
    memory_bytes INTEGER CHECK (
        memory_bytes IS NULL
        OR (memory_bytes BETWEEN 16777216 AND 1099511627776 AND memory_bytes % 1024 = 0)
    ),
    -- NULL: no limit of its own. Percent of one core.
    cpu_percent INTEGER CHECK (cpu_percent IS NULL OR cpu_percent BETWEEN 1 AND 10000),
    created_at INTEGER NOT NULL
) STRICT;

CREATE INDEX apps_environment ON apps (environment_id);
CREATE INDEX apps_server ON apps (server_id);

CREATE TABLE domains (
    id TEXT PRIMARY KEY NOT NULL CHECK (
        length(CAST(id AS BLOB)) = 36
        AND id GLOB '????????-????-7???-[89ab]???-????????????'
        AND id NOT GLOB '*[^0-9a-f-]*'
        AND length(id) - length(replace(id, '-', '')) = 4
    ),
    app_id TEXT NOT NULL REFERENCES apps (id) ON DELETE RESTRICT,
    -- The hostname, or for a wildcard the hostname under its `*.`.
    host TEXT NOT NULL,
    wildcard INTEGER NOT NULL CHECK (wildcard IN (0, 1)),
    created_at INTEGER NOT NULL,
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
) STRICT;

CREATE INDEX domains_app ON domains (app_id);
