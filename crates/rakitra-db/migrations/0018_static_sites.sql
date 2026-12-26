-- Static sites (ADR 0020): a release can be a folder the proxy serves
-- instead of a program that listens on a port.

-- The releases that are folders, and the folder of the source each came
-- from (NULL: the source itself). The release row itself says
-- `index.html`, the one thing every site has.
CREATE TABLE site_releases (
    release_id TEXT PRIMARY KEY NOT NULL REFERENCES releases (id) ON DELETE CASCADE,
    dir TEXT CHECK (
        dir IS NULL OR (
            length(CAST(dir AS BLOB)) BETWEEN 1 AND 1024
            AND instr(CAST(dir AS BLOB), x'00') = 0
            AND dir NOT GLOB '/*'
            AND dir NOT GLOB '*/'
            AND instr(dir, '//') = 0
            AND dir NOT IN ('.', '..')
            AND dir NOT GLOB './*' AND dir NOT GLOB '../*'
            AND dir NOT GLOB '*/.' AND dir NOT GLOB '*/..'
            AND instr(dir, '/./') = 0 AND instr(dir, '/../') = 0
        )
    )
) STRICT;

-- The release each static app serves now: the counterpart of the live
-- instance of a program. An app has a row here or a live instance, never
-- both.
CREATE TABLE sites (
    app_id TEXT PRIMARY KEY NOT NULL REFERENCES apps (id) ON DELETE RESTRICT,
    release_id TEXT NOT NULL REFERENCES site_releases (release_id) ON DELETE RESTRICT,
    -- Unix time in milliseconds.
    switched_at INTEGER NOT NULL
) STRICT;
