//! Every SQL statement Rakitra runs, as constants with `?N` parameters.
//!
//! Values only ever travel as bound parameters. A test prepares each of
//! these against the migrated schema, which stands in for compile-time
//! checked queries (ADR 0003).

pub(crate) const SET_SETTING: &str = "INSERT INTO settings (key, value, updated_at) VALUES (?1, ?2, ?3) \
     ON CONFLICT (key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at";

pub(crate) const GET_SETTING: &str = "SELECT value FROM settings WHERE key = ?1";

pub(crate) const APPEND_AUDIT: &str = "INSERT INTO audit_log (id, at, actor, action, target, source) \
     VALUES (?1, ?2, ?3, ?4, ?5, ?6)";

pub(crate) const AUDIT_AFTER: &str = "SELECT seq, id, at, actor, action, target, source FROM audit_log \
     WHERE seq > ?1 ORDER BY seq LIMIT ?2";

// Retention (migration 0003). Among the ?2 oldest events, those before the
// first one younger than ?1 milliseconds: count, first and last seq. Age
// uses the same clock expression as migration 0003's trigger. Only that
// window is read, so a batch costs the same however long the log is, and
// stopping at the first young event never leaves a hole even when the clock
// once went back.
pub(crate) const AUDIT_PURGE_RANGE: &str = "WITH head AS ( \
         SELECT seq, at FROM audit_log ORDER BY seq LIMIT ?2) \
     SELECT count(*), min(seq), max(seq) FROM head \
     WHERE seq < coalesce( \
         (SELECT min(seq) FROM head \
          WHERE at > CAST(unixepoch('subsec') * 1000 AS INTEGER) - ?1), \
         9223372036854775807)";

pub(crate) const AUDIT_PURGE: &str = "DELETE FROM audit_log WHERE seq BETWEEN ?1 AND ?2";

pub(crate) const BACKUP: &str = "VACUUM INTO ?1";

pub(crate) const SCHEMA_VERSION: &str = "PRAGMA user_version";

// Workload (migration 0002). Each SELECT lists the columns the matching
// decoder in `workload.rs` reads, in its order.

pub(crate) const INSERT_SERVER: &str =
    "INSERT INTO servers (id, name, role, created_at) VALUES (?1, ?2, ?3, ?4)";

pub(crate) const SERVER: &str = "SELECT id, name, role, created_at FROM servers WHERE id = ?1";

pub(crate) const SERVERS: &str = "SELECT id, name, role, created_at FROM servers ORDER BY name";

pub(crate) const SERVER_NAME_TAKEN: &str = "SELECT EXISTS (SELECT 1 FROM servers WHERE name = ?1)";

pub(crate) const MAIN_SERVER_EXISTS: &str =
    "SELECT EXISTS (SELECT 1 FROM servers WHERE role = 'main')";

pub(crate) const SERVER_HAS_APPS: &str = "SELECT EXISTS (SELECT 1 FROM apps WHERE server_id = ?1)";

pub(crate) const DELETE_SERVER: &str = "DELETE FROM servers WHERE id = ?1";

pub(crate) const INSERT_PROJECT: &str =
    "INSERT INTO projects (id, name, created_at) VALUES (?1, ?2, ?3)";

pub(crate) const PROJECT: &str = "SELECT id, name, created_at FROM projects WHERE id = ?1";

pub(crate) const PROJECTS: &str = "SELECT id, name, created_at FROM projects ORDER BY name";

pub(crate) const PROJECT_NAME_TAKEN: &str =
    "SELECT EXISTS (SELECT 1 FROM projects WHERE name = ?1)";

pub(crate) const PROJECT_HAS_ENVIRONMENTS: &str =
    "SELECT EXISTS (SELECT 1 FROM environments WHERE project_id = ?1)";

pub(crate) const DELETE_PROJECT: &str = "DELETE FROM projects WHERE id = ?1";

pub(crate) const INSERT_ENVIRONMENT: &str =
    "INSERT INTO environments (id, project_id, name, created_at) VALUES (?1, ?2, ?3, ?4)";

pub(crate) const ENVIRONMENT: &str =
    "SELECT id, project_id, name, created_at FROM environments WHERE id = ?1";

pub(crate) const ENVIRONMENTS: &str = "SELECT id, project_id, name, created_at FROM environments \
     WHERE project_id = ?1 ORDER BY name";

pub(crate) const ENVIRONMENT_NAME_TAKEN: &str =
    "SELECT EXISTS (SELECT 1 FROM environments WHERE project_id = ?1 AND name = ?2)";

pub(crate) const ENVIRONMENT_HAS_APPS: &str =
    "SELECT EXISTS (SELECT 1 FROM apps WHERE environment_id = ?1)";

pub(crate) const DELETE_ENVIRONMENT: &str = "DELETE FROM environments WHERE id = ?1";

pub(crate) const INSERT_APP: &str = "INSERT INTO apps \
     (id, environment_id, server_id, name, memory_bytes, cpu_percent, created_at) \
     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)";

pub(crate) const APP: &str = "SELECT id, environment_id, server_id, name, memory_bytes, \
     cpu_percent, created_at FROM apps WHERE id = ?1";

pub(crate) const APP_BY_NAME: &str = "SELECT id, environment_id, server_id, name, memory_bytes, \
     cpu_percent, created_at FROM apps WHERE name = ?1";

pub(crate) const APPS: &str = "SELECT id, environment_id, server_id, name, memory_bytes, \
     cpu_percent, created_at FROM apps WHERE environment_id = ?1 ORDER BY name";

pub(crate) const APP_NAME_TAKEN: &str = "SELECT EXISTS (SELECT 1 FROM apps WHERE name = ?1)";

pub(crate) const APP_HAS_DOMAINS: &str = "SELECT EXISTS (SELECT 1 FROM domains WHERE app_id = ?1)";

pub(crate) const DELETE_APP: &str = "DELETE FROM apps WHERE id = ?1";

pub(crate) const INSERT_DOMAIN: &str =
    "INSERT INTO domains (id, app_id, host, wildcard, created_at) VALUES (?1, ?2, ?3, ?4, ?5)";

pub(crate) const DOMAIN: &str =
    "SELECT id, app_id, host, wildcard, created_at FROM domains WHERE id = ?1";

pub(crate) const DOMAINS: &str = "SELECT id, app_id, host, wildcard, created_at FROM domains \
     WHERE app_id = ?1 ORDER BY host, wildcard";

pub(crate) const DOMAIN_TAKEN: &str =
    "SELECT EXISTS (SELECT 1 FROM domains WHERE host = ?1 AND wildcard = ?2)";

pub(crate) const DELETE_DOMAIN: &str = "DELETE FROM domains WHERE id = ?1";

/// The statements the writer runs.
#[cfg(test)]
pub(crate) const WRITES: &[&str] = &[
    SET_SETTING,
    APPEND_AUDIT,
    AUDIT_PURGE_RANGE,
    AUDIT_PURGE,
    BACKUP,
    INSERT_SERVER,
    SERVER,
    SERVER_NAME_TAKEN,
    MAIN_SERVER_EXISTS,
    SERVER_HAS_APPS,
    DELETE_SERVER,
    INSERT_PROJECT,
    PROJECT,
    PROJECT_NAME_TAKEN,
    PROJECT_HAS_ENVIRONMENTS,
    DELETE_PROJECT,
    INSERT_ENVIRONMENT,
    ENVIRONMENT,
    ENVIRONMENT_NAME_TAKEN,
    ENVIRONMENT_HAS_APPS,
    DELETE_ENVIRONMENT,
    INSERT_APP,
    APP,
    APP_NAME_TAKEN,
    APP_HAS_DOMAINS,
    DELETE_APP,
    INSERT_DOMAIN,
    DOMAIN,
    DOMAIN_TAKEN,
    DELETE_DOMAIN,
];

/// The statements the readers run.
#[cfg(test)]
pub(crate) const READS: &[&str] = &[
    GET_SETTING,
    AUDIT_AFTER,
    SCHEMA_VERSION,
    SERVER,
    SERVERS,
    PROJECT,
    PROJECTS,
    ENVIRONMENT,
    ENVIRONMENTS,
    APP,
    APP_BY_NAME,
    APPS,
    DOMAIN,
    DOMAINS,
];
