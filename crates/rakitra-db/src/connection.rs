//! Opening hardened connections: one writer, read-only readers.

use std::path::Path;
use std::time::Duration;

use rusqlite::config::DbConfig;
use rusqlite::{Connection, OpenFlags};

use rakitra_core::failpoint;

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

/// One step in setting a connection up.
type Step = fn(&Connection) -> rusqlite::Result<()>;

/// Settings every connection needs, whatever it does.
const HARDENING: [Step; 5] = [
    // No writes to the schema or file header through SQL, even by mistake.
    |conn| {
        conn.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)
            .map(drop)
    },
    // "text" is an identifier, never a string: typos fail instead of
    // silently comparing with a constant.
    |conn| {
        conn.set_db_config(DbConfig::SQLITE_DBCONFIG_DQS_DML, false)
            .map(drop)
    },
    |conn| {
        conn.set_db_config(DbConfig::SQLITE_DBCONFIG_DQS_DDL, false)
            .map(drop)
    },
    // Functions in the schema (triggers, views) cannot reach anything
    // outside the database.
    |conn| conn.pragma_update(None, "trusted_schema", false),
    |conn| conn.busy_timeout(BUSY_TIMEOUT),
];

/// What the writer also sets, once it is in WAL mode. `synchronous=NORMAL`
/// is durable in WAL mode except for the last commits on power loss.
const WRITER: [Step; 4] = [
    |conn| conn.pragma_update(None, "synchronous", "NORMAL"),
    |conn| conn.pragma_update(None, "foreign_keys", true),
    // Freed pages are overwritten, so deleted data does not linger.
    |conn| conn.pragma_update(None, "secure_delete", true),
    // Deletes made by INSERT OR REPLACE fire delete triggers too, which
    // keeps audit_log append-only.
    |conn| conn.pragma_update(None, "recursive_triggers", true),
];

/// What a reader also sets.
const READER: [Step; 1] = [|conn| conn.pragma_update(None, "query_only", true)];

/// Opens a connection to `path` with `access` and applies `steps` after the
/// hardening. Each part has a failpoint, `<name>.open` and `<name>.setup`.
fn open(
    path: &Path,
    access: OpenFlags,
    name: [&'static str; 2],
    steps: &[Step],
) -> Result<Connection, DbError> {
    let [opening, setting_up] = name;
    let conn = failpoint::inject(
        opening,
        Connection::open_with_flags(path, flags(access)),
        || rusqlite::Error::InvalidQuery,
    )?;
    for step in HARDENING.iter().chain(steps) {
        failpoint::inject(setting_up, step(&conn), || rusqlite::Error::InvalidQuery)?;
    }
    Ok(conn)
}

/// Opens the one connection that writes, in WAL mode so readers work
/// during a write.
pub(crate) fn open_writer(path: &Path) -> Result<Connection, DbError> {
    let conn = open(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE,
        ["db.writer.open", "db.writer.setup"],
        &[],
    )?;
    let mode: String = failpoint::inject(
        "db.writer.wal",
        conn.pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get(0)),
        || rusqlite::Error::InvalidQuery,
    )?;
    expect("journal_mode", "wal", &mode)?;
    for step in WRITER {
        failpoint::inject("db.writer.setup", step(&conn), || {
            rusqlite::Error::InvalidQuery
        })?;
    }
    Ok(conn)
}

/// Opens a connection that can only read.
pub(crate) fn open_reader(path: &Path) -> Result<Connection, DbError> {
    open(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY,
        ["db.reader.open", "db.reader.setup"],
        &READER,
    )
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
        assert_hardened(&conn);
    }

    /// Every step of `HARDENING` that `pragma` cannot show.
    fn assert_hardened(conn: &Connection) {
        assert!(conn.db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE).unwrap());
        assert!(!conn.db_config(DbConfig::SQLITE_DBCONFIG_DQS_DML).unwrap());
        assert!(!conn.db_config(DbConfig::SQLITE_DBCONFIG_DQS_DDL).unwrap());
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
        assert_hardened(&reader);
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
