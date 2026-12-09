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

pub(crate) const BACKUP: &str = "VACUUM INTO ?1";

pub(crate) const SCHEMA_VERSION: &str = "PRAGMA user_version";

/// The statements the writer runs.
#[cfg(test)]
pub(crate) const WRITES: &[&str] = &[SET_SETTING, APPEND_AUDIT, BACKUP];

/// The statements the readers run.
#[cfg(test)]
pub(crate) const READS: &[&str] = &[GET_SETTING, AUDIT_AFTER, SCHEMA_VERSION];
