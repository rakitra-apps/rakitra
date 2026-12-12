-- 0007: releases, deployments and instances (ADR 0011).
-- A released migration never changes; corrections go in a new one.
--
-- CHECKs spell the rules rakitra_core parses with where SQL can say them:
-- ids are canonical UUIDv7 text, a port is in the app range. A release's
-- program and arguments are held to their shape here (a relative path
-- without empty, `.` or `..` components or NUL; at most 64 arguments of 1
-- to 4096 bytes without NUL), and to the rest of ReleasePath and CommandArg
-- (control characters, a component's length) by Rust, when they are
-- written and again when they are read.
--
-- Deleting stays RESTRICT, with one exception: a deployment outlives the
-- release it ran, which retention may prune, and then names none.

CREATE TABLE releases (
    id TEXT PRIMARY KEY NOT NULL CHECK (
        length(CAST(id AS BLOB)) = 36
        AND id GLOB '????????-????-7???-[89ab]???-????????????'
        AND id NOT GLOB '*[^0-9a-f-]*'
        AND length(id) - length(replace(id, '-', '')) = 4
    ),
    app_id TEXT NOT NULL REFERENCES apps (id) ON DELETE RESTRICT,
    program_kind TEXT NOT NULL CHECK (program_kind IN ('release', 'toolchain')),
    program TEXT NOT NULL CHECK (
        length(CAST(program AS BLOB)) BETWEEN 1 AND 1024
        AND instr(CAST(program AS BLOB), x'00') = 0
        AND program NOT GLOB '/*'
        AND program NOT GLOB '*/'
        AND instr(program, '//') = 0
        AND program NOT IN ('.', '..')
        AND program NOT GLOB './*' AND program NOT GLOB '../*'
        AND program NOT GLOB '*/.' AND program NOT GLOB '*/..'
        AND instr(program, '/./') = 0 AND instr(program, '/../') = 0
    ),
    -- Unix time in milliseconds; live_at once it first went live.
    created_at INTEGER NOT NULL,
    live_at INTEGER
) STRICT;

CREATE INDEX releases_app ON releases (app_id, created_at);

-- A release's start arguments, in order from position 0.
CREATE TABLE release_args (
    release_id TEXT NOT NULL REFERENCES releases (id) ON DELETE RESTRICT,
    position INTEGER NOT NULL CHECK (position BETWEEN 0 AND 63),
    arg TEXT NOT NULL CHECK (
        length(CAST(arg AS BLOB)) BETWEEN 1 AND 4096
        AND instr(CAST(arg AS BLOB), x'00') = 0
    ),
    PRIMARY KEY (release_id, position)
) STRICT;

CREATE TABLE deployments (
    id TEXT PRIMARY KEY NOT NULL CHECK (
        length(CAST(id AS BLOB)) = 36
        AND id GLOB '????????-????-7???-[89ab]???-????????????'
        AND id NOT GLOB '*[^0-9a-f-]*'
        AND length(id) - length(replace(id, '-', '')) = 4
    ),
    app_id TEXT NOT NULL REFERENCES apps (id) ON DELETE RESTRICT,
    release_id TEXT REFERENCES releases (id) ON DELETE SET NULL,
    kind TEXT NOT NULL CHECK (kind IN ('rollback', 'upload', 'git')),
    state TEXT NOT NULL CHECK (
        state IN ('queued', 'building', 'starting', 'switching', 'live', 'failed')
    ),
    failure TEXT CHECK (
        failure IN ('interrupted', 'build_failed', 'start_failed', 'helper_failed')
    ),
    -- Who asked for it, as the audit log names them; the audit text rules
    -- beyond its length and NUL are Rust's (Actor::new).
    actor TEXT NOT NULL CHECK (
        length(CAST(actor AS BLOB)) BETWEEN 1 AND 256
        AND instr(CAST(actor AS BLOB), x'00') = 0
    ),
    created_at INTEGER NOT NULL,
    finished_at INTEGER,
    -- A failure says why, and only a failed deployment has one.
    CHECK ((state = 'failed') = (failure IS NOT NULL)),
    -- Only a finished deployment has finished.
    CHECK ((state IN ('live', 'failed')) = (finished_at IS NOT NULL)),
    -- A rollback names its release from the start.
    CHECK (kind <> 'rollback' OR release_id IS NOT NULL OR state IN ('live', 'failed'))
) STRICT;

CREATE INDEX deployments_app ON deployments (app_id, id);

-- One deployment at work per app; the others wait in the queue.
CREATE UNIQUE INDEX deployments_one_at_work ON deployments (app_id)
WHERE state IN ('building', 'starting', 'switching');

-- At most 10 deployments wait per app.
CREATE TRIGGER deployments_queue_at_most_10 BEFORE INSERT ON deployments
WHEN NEW.state = 'queued'
    AND (SELECT count(*) FROM deployments
         WHERE app_id = NEW.app_id AND state = 'queued') >= 10
BEGIN
    SELECT RAISE(ABORT, 'an app has at most 10 queued deployments');
END;

CREATE TABLE instances (
    port INTEGER PRIMARY KEY NOT NULL CHECK (port BETWEEN 20000 AND 29999),
    app_id TEXT NOT NULL REFERENCES apps (id) ON DELETE RESTRICT,
    release_id TEXT NOT NULL REFERENCES releases (id) ON DELETE RESTRICT,
    role TEXT NOT NULL CHECK (role IN ('live', 'next')),
    created_at INTEGER NOT NULL
) STRICT;

-- At most one live and one next instance per app.
CREATE UNIQUE INDEX instances_one_per_role ON instances (app_id, role);
