//! The error paths no real failure can be provoked for, reached through the
//! failpoints (docs/dev/testing.md#fault-injection). Failpoints are global
//! to the process, so these tests have this binary to themselves and each
//! holds `failpoint::serial()`.

#![cfg(feature = "failpoints")]

use rakitra_core::failpoint;
use rakitra_db::{Database, DbError};
use support::{assert_io, assert_sqlite, block_on, open_failing};

#[cfg(test)]
mod support {
    use std::error::Error as _;
    use std::future::Future;

    use rakitra_core::failpoint;
    use rakitra_db::{Database, DbError};

    /// Runs `test` to completion on a runtime of its own, so the caller can
    /// hold `failpoint::serial()` around it without holding it across an
    /// await.
    pub(crate) fn block_on<F: Future>(test: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(test)
    }

    /// Opens a fresh database with the failpoint `name` armed and returns the
    /// error, with the directory it was opened in.
    pub(crate) fn open_failing(name: &'static str) -> (DbError, rakitra_testkit::PrivateDir) {
        let parent = rakitra_testkit::private_dir().unwrap();
        let _armed = failpoint::arm(name);
        let error = Database::open(&parent.path().join("data")).unwrap_err();
        (error, parent)
    }

    /// The injected I/O error, under `action` on `path` in `parent`.
    pub(crate) fn assert_io(error: &DbError, action: &str, path: &std::path::Path) {
        assert_eq!(
            error.to_string(),
            format!("{action} {}", path.display()),
            "{error:?}"
        );
        assert_eq!(
            error.source().map(ToString::to_string).as_deref(),
            Some("injected failure")
        );
    }

    /// The injected SQLite error.
    pub(crate) fn assert_sqlite(error: &DbError) {
        assert!(
            matches!(error, DbError::Sqlite(rusqlite::Error::InvalidQuery)),
            "{error:?}"
        );
    }
}

#[test]
fn an_unreadable_proc_entry_stops_the_open() {
    let _serial = failpoint::serial();
    let (error, _parent) = open_failing("db.files.proc");

    assert_io(&error, "reading", std::path::Path::new("/proc/self"));
}

#[test]
fn unreadable_directory_and_file_entries_stop_the_open() {
    let _serial = failpoint::serial();
    let (error, parent) = open_failing("db.files.dir");
    assert_io(&error, "reading", &parent.path().join("data"));

    let (error, parent) = open_failing("db.files.file");
    assert_io(&error, "reading", &parent.path().join("data/rakitra.db"));
}

#[test]
fn an_unreadable_or_unlockable_lock_file_stops_the_open() {
    let _serial = failpoint::serial();
    block_on(async {
        // A new lock file, then one an earlier open left behind.
        let (error, parent) = open_failing("db.files.lock_metadata");
        assert_io(&error, "reading", &parent.path().join("data/rakitra.lock"));
        let parent = rakitra_testkit::private_dir().unwrap();
        let dir = parent.path().join("data");
        Database::open(&dir).unwrap().close().await.unwrap();
        {
            let _armed = failpoint::arm("db.files.lock_metadata");
            let error = Database::open(&dir).unwrap_err();
            assert_io(&error, "reading", &dir.join("rakitra.lock"));
        }

        let (error, parent) = open_failing("db.files.lock");
        assert_io(&error, "locking", &parent.path().join("data/rakitra.lock"));
    });
}

#[test]
fn a_connection_that_cannot_be_opened_or_set_up_stops_the_open() {
    let _serial = failpoint::serial();
    for name in [
        "db.writer.open",
        "db.writer.setup",
        "db.writer.wal",
        "db.reader.open",
        "db.reader.setup",
    ] {
        let (error, _parent) = open_failing(name);
        assert_sqlite(&error);
    }
}

#[test]
fn a_migration_that_cannot_start_or_commit_stops_the_open() {
    let _serial = failpoint::serial();
    let (error, _parent) = open_failing("db.migrate.version");
    assert_sqlite(&error);

    for name in ["db.migrate.begin", "db.migrate.commit"] {
        let (error, _parent) = open_failing(name);
        assert!(
            matches!(
                &error,
                DbError::Migration {
                    version: 1,
                    source: rusqlite::Error::InvalidQuery
                }
            ),
            "{name}: {error:?}"
        );
    }
}

#[test]
fn a_writer_thread_that_cannot_start_stops_the_open() {
    let _serial = failpoint::serial();
    let (error, parent) = open_failing("db.writer.thread");

    assert_io(
        &error,
        "starting the writer thread for",
        &parent.path().join("data/rakitra.db"),
    );
}

#[test]
fn a_close_that_fails_is_reported_and_still_releases_the_lock() {
    let _serial = failpoint::serial();
    block_on(async {
        let parent = rakitra_testkit::private_dir().unwrap();
        let dir = parent.path().join("data");
        let database = Database::open(&dir).unwrap();

        let closed = {
            let _armed = failpoint::arm("db.close");
            database.close().await
        };

        assert_sqlite(&closed.unwrap_err());
        // The directory's lock went with the writer, so it opens again.
        Database::open(&dir).unwrap().close().await.unwrap();
    });
}

#[test]
fn an_audit_row_that_does_not_decode_fails_the_page() {
    let _serial = failpoint::serial();
    block_on(async {
        let parent = rakitra_testkit::private_dir().unwrap();
        let database = Database::open(&parent.path().join("data")).unwrap();
        let event =
            rakitra_db::NewAuditEvent::new("owner", "settings.update", None, "socket").unwrap();
        database.append_audit(event).await.unwrap();

        let page = {
            let _armed = failpoint::arm("db.audit.row");
            database.audit_events(0, 10).await
        };

        assert_sqlite(&page.unwrap_err());
        assert_eq!(database.audit_events(0, 10).await.unwrap().len(), 1);
        database.close().await.unwrap();
    });
}
