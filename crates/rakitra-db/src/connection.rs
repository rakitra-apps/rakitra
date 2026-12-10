//! Opening hardened connections: one writer, read-only readers.

use std::path::Path;
use std::time::Duration;

use rusqlite::config::DbConfig;
use rusqlite::{Connection, OpenFlags};

use crate::DbError;

/// How long a connection waits for a lock before giving up.
pub(crate) const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// Flags for every connection: no link anywhere in the path, and no
/// creating the file (it is created first with mode 0600).
///
/// The bundled SQLite reads `file:` names as URIs whatever the flags say;
/// paths are absolute, so they never start with `file:`.
fn flags(access: OpenFlags) -> OpenFlags {
    access
        .union(OpenFlags::SQLITE_OPEN_NO_MUTEX)
        .union(OpenFlags::SQLITE_OPEN_NOFOLLOW)
}

/// Opens the one connection that writes.
///
/// WAL lets readers work during a write; `synchronous=NORMAL` is durable
/// in WAL mode except for the last commits on power loss.
pub(crate) fn open_writer(path: &Path) -> Result<Connection, DbError> {
    let conn = Connection::open_with_flags(path, flags(OpenFlags::SQLITE_OPEN_READ_WRITE))?;
    harden(&conn)?;
    let mode: String =
        conn.pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get(0))?;
    expect("journal_mode", "wal", &mode)?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "foreign_keys", true)?;
    // Freed pages are overwritten, so deleted data does not linger.
    conn.pragma_update(None, "secure_delete", true)?;
    // Deletes made by INSERT OR REPLACE fire delete triggers too, which
    // keeps audit_log append-only.
    conn.pragma_update(None, "recursive_triggers", true)?;
    Ok(conn)
}

/// Opens a connection that can only read.
pub(crate) fn open_reader(path: &Path) -> Result<Connection, DbError> {
    let conn = Connection::open_with_flags(path, flags(OpenFlags::SQLITE_OPEN_READ_ONLY))?;
    harden(&conn)?;
    conn.pragma_update(None, "query_only", true)?;
    Ok(conn)
}

/// Settings every connection needs, whatever it does.
fn harden(conn: &Connection) -> Result<(), DbError> {
    // No writes to the schema or file header through SQL, even by mistake.
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)?;
    // "text" is an identifier, never a string: typos fail instead of
    // silently comparing with a constant.
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_DQS_DML, false)?;
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_DQS_DDL, false)?;
    // Functions in the schema (triggers, views) cannot reach anything
    // outside the database.
    conn.pragma_update(None, "trusted_schema", false)?;
    conn.busy_timeout(BUSY_TIMEOUT)?;
    Ok(())
}

/// Fails unless a pragma reports the value it was set to.
pub(crate) fn expect(
    name: &'static str,
    expected: &'static str,
    actual: &str,
) -> Result<(), DbError> {
    if actual.eq_ignore_ascii_case(expected) {
        Ok(())
    } else {
        Err(DbError::Pragma {
            name,
            expected,
            actual: actual.to_owned(),
        })
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;
    use crate::files;

    fn database() -> (tempfile::TempDir, std::path::PathBuf) {
        let parent = tempfile::tempdir().unwrap();
        let path = files::prepare(&parent.path().join("data"), files::own_uid().unwrap())
            .unwrap()
            .database;
        (parent, path)
    }

    fn pragma(conn: &Connection, name: &str) -> String {
        conn.pragma_query_value(None, name, |row| row.get::<_, rusqlite::types::Value>(0))
            .map(|value| match value {
                rusqlite::types::Value::Integer(n) => n.to_string(),
                rusqlite::types::Value::Text(t) => t,
                other => format!("{other:?}"),
            })
            .unwrap()
    }

    #[test]
    fn writer_is_hardened_and_in_wal_mode() {
        let (_parent, path) = database();

        let conn = open_writer(&path).unwrap();

        for (name, value) in [
            ("journal_mode", "wal"),
            ("synchronous", "1"),
            ("foreign_keys", "1"),
            ("secure_delete", "1"),
            ("recursive_triggers", "1"),
            ("trusted_schema", "0"),
            ("busy_timeout", "5000"),
            ("query_only", "0"),
        ] {
            assert_eq!(pragma(&conn, name), value, "{name}");
        }
        assert!(conn.db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE).unwrap());
    }

    #[test]
    fn double_quoted_strings_are_identifiers_only() {
        let (_parent, path) = database();
        let conn = open_writer(&path).unwrap();

        let error = conn.query_row("SELECT \"nope\"", [], |row| row.get::<_, String>(0));

        assert!(error.unwrap_err().to_string().contains("no such column"));
    }

    #[test]
    fn defensive_mode_blocks_schema_writes() {
        let (_parent, path) = database();
        let conn = open_writer(&path).unwrap();

        conn.execute_batch("CREATE TABLE t (x)").unwrap();
        let error = conn.execute_batch("PRAGMA writable_schema = ON; DELETE FROM sqlite_schema;");

        assert!(error.is_err());
        assert_eq!(
            conn.query_row("SELECT count(*) FROM sqlite_schema", [], |row| row
                .get::<_, i64>(0))
                .unwrap(),
            1
        );
    }

    #[test]
    fn reader_is_hardened_and_cannot_write() {
        let (_parent, path) = database();
        let writer = open_writer(&path).unwrap();
        writer.execute_batch("CREATE TABLE t (x)").unwrap();

        let reader = open_reader(&path).unwrap();

        assert_eq!(pragma(&reader, "query_only"), "1");
        assert_eq!(pragma(&reader, "trusted_schema"), "0");
        assert_eq!(pragma(&reader, "busy_timeout"), "5000");
        assert!(reader.execute("INSERT INTO t VALUES (1)", []).is_err());
    }

    #[test]
    fn links_are_not_opened() {
        let (parent, path) = database();
        let link = parent.path().join("link.db");
        symlink(&path, &link).unwrap();

        assert!(matches!(open_writer(&link), Err(DbError::Sqlite(_))));
        assert!(matches!(open_reader(&link), Err(DbError::Sqlite(_))));
    }

    #[test]
    fn missing_files_are_not_created() {
        let (parent, _path) = database();
        let missing = parent.path().join("data/missing.db");

        assert!(open_writer(&missing).is_err());
        assert!(!missing.exists());
    }

    #[test]
    fn a_file_that_is_not_a_database_is_refused() {
        let (_parent, path) = database();
        std::fs::write(&path, vec![b'x'; 4096]).unwrap();

        assert!(matches!(open_writer(&path), Err(DbError::Sqlite(_))));
    }

    #[test]
    fn pragma_values_are_compared_without_case() {
        assert!(expect("journal_mode", "wal", "WAL").is_ok());

        let error = expect("journal_mode", "wal", "delete").unwrap_err();

        assert_eq!(
            error.to_string(),
            "pragma journal_mode is delete, expected wal"
        );
    }
}
