//! The database handle: one writer thread fed by a bounded channel, and a
//! small pool of read-only connections used from blocking tasks.
//!
//! A write runs to the end once it is queued: dropping its future stops
//! the wait for the answer, not the write.

use std::fs::File;
use std::path::Path;
use std::str::FromStr;
use std::sync::{Arc, Mutex, PoisonError, TryLockError};
use std::time::{Duration, SystemTime};

use rakitra_core::{AuditEventId, failpoint};
use rusqlite::{Connection, OptionalExtension, params};
use tokio::sync::{Semaphore, mpsc, oneshot};

use crate::faults::Faults;
use crate::migrate::SCHEMA_VERSION;
use crate::model::{AuditEvent, MAX_SETTING_VALUE_LEN, NewAuditEvent, SettingKey};
use crate::{DbError, backups, connection, files, migrate, sql};

/// Writes that may wait for the writer before callers have to wait too.
pub(crate) const WRITE_QUEUE: usize = 64;

/// Read-only connections kept open.
pub(crate) const READERS: u32 = 4;

/// The most audit events one call returns.
pub const MAX_AUDIT_PAGE: u32 = 1000;

/// A unit of work for the writer thread.
type Job = Box<dyn FnOnce(&mut Connection) + Send>;

/// What the writer thread is asked to do.
enum Message {
    /// Run a job.
    Run(Job),
    /// Finish the queued jobs, close the connection, release the lock, and
    /// say how closing went.
    Close(oneshot::Sender<Result<(), DbError>>),
}

/// Rakitra's SQLite database. Cloning is cheap and shares the writer and
/// the readers.
///
/// Call [`Database::close`] to shut down at a known point. Without it the
/// writer closes in the background once every clone is dropped.
#[derive(Debug, Clone)]
pub struct Database {
    writer: mpsc::Sender<Message>,
    readers: Arc<Readers>,
    /// What went wrong removing old pre-migration copies when opening.
    backup_problems: Arc<[DbError]>,
    /// Which call fails, in tests of other crates.
    faults: Faults,
}

#[derive(Debug)]
struct Readers {
    /// `None` once the database is closed.
    connections: Vec<Mutex<Option<Connection>>>,
    /// One per connection, so waiting reads queue here instead of each
    /// holding a blocking thread.
    permits: Arc<Semaphore>,
}

/// One `audit_log` row as `sql::AUDIT_AFTER` selects it: seq, id, time,
/// actor, action, target and source.
type AuditRow = (i64, String, i64, String, String, Option<String>, String);

impl Database {
    /// Opens (creating if needed) the database in `dir`, which must be an
    /// absolute path without links, and migrates it to this build's schema.
    /// Before migrating a database that has data, it copies it to
    /// `rakitra-v<version>-<unix ms>.db` in `dir`. After the migration
    /// succeeds, that copy and the newest 2 others stay; what went wrong
    /// removing the rest is in [`Database::backup_problems`].
    ///
    /// `dir` becomes mode `0700` and the files `0600`; existing ones must
    /// already be like that, belong to this process, and not be links. The
    /// directory stays locked to this process until [`Database::close`].
    ///
    /// This blocks on file I/O and, before a migration, on the copy.
    ///
    /// # Errors
    ///
    /// [`DbError::UnsafePath`] for a path anyone else could reach or that
    /// goes through a link, [`DbError::Locked`] when another process has
    /// it open, [`DbError::NewerSchema`] for a database from a newer build,
    /// [`DbError::Migration`] when a migration fails, and the I/O and
    /// SQLite errors of opening.
    pub fn open(dir: &Path) -> Result<Self, DbError> {
        Self::open_as(dir, files::own_uid()?, migrate::MIGRATIONS)
    }

    /// [`Database::open`] for a process running as `owner`, with
    /// `migrations` as the schema.
    pub(crate) fn open_as(
        dir: &Path,
        owner: u32,
        migrations: &[migrate::Migration],
    ) -> Result<Self, DbError> {
        let files::Prepared { database, lock } = files::prepare(dir, owner)?;
        let mut writer = connection::open_writer(&database)?;
        let mut copied = None;
        migrate::run(&mut writer, migrations, |conn, found| {
            let path = dir.join(backups::upgrade_backup_name(found, now_unix_ms()));
            copy_into(conn, &path)?;
            copied = Some(path);
            Ok(())
        })?;
        // Only after a migration that succeeded: a failed one may need any
        // of the copies.
        let backup_problems = copied.map_or_else(Vec::new, |fresh| {
            backups::rotate(dir, owner, backups::KEEP_UPGRADE_BACKUPS, &fresh)
        });
        let connections = (0..READERS)
            .map(|_| connection::open_reader(&database).map(|conn| Mutex::new(Some(conn))))
            .collect::<Result<Vec<_>, _>>()?;
        let permits = Arc::new(Semaphore::new(connections.len()));
        let (send, messages) = mpsc::channel(WRITE_QUEUE);
        let spawned = std::thread::Builder::new()
            .name("rakitra-db-writer".to_owned())
            .spawn(move || serve(writer, lock, messages));
        failpoint::inject("db.writer.thread", spawned, || {
            std::io::Error::other("injected failure")
        })
        .map_err(DbError::io("starting the writer thread for", &database))?;
        Ok(Self {
            writer: send,
            readers: Arc::new(Readers {
                connections,
                permits,
            }),
            backup_problems: backup_problems.into(),
            faults: Faults::new(),
        })
    }

    /// Makes the call numbered `n` from now on (0 is the next read or
    /// write) fail with [`DbError::WriterStopped`], once. For tests that
    /// walk an operation call by call; see `docs/dev/testing.md`. Only with
    /// the `testing` feature, which a release build never has.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn fail_call(&self, n: u64) {
        self.faults.arm(n);
    }

    /// How many reads and writes were made since [`Database::fail_call`]
    /// (or since opening). A test that arms call `n` and finds this at most
    /// `n` afterwards has walked the whole operation.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    #[must_use]
    pub fn calls_made(&self) -> u64 {
        self.faults.made()
    }

    /// What went wrong, when this database was opened, removing the
    /// older pre-migration copies: a file named like a copy
    /// that is not a private regular file of this process (kept), or one
    /// that could not be removed. Empty when there was no migration. None
    /// of it stops the database from working; callers log it.
    #[must_use]
    pub fn backup_problems(&self) -> &[DbError] {
        &self.backup_problems
    }

    /// Waits for the reads in progress and closes the readers, runs the
    /// writes already queued, closes the writer, and only then releases the
    /// directory's lock. Through any clone, reads then fail with
    /// [`DbError::Closed`] and writes with [`DbError::WriterStopped`].
    ///
    /// When several clones close at once, each waits for the writer to
    /// close, and SQLite's error, if any, goes to the first.
    ///
    /// # Errors
    ///
    /// [`DbError::WriterStopped`] when the writer had already stopped, and
    /// SQLite's error when closing fails.
    pub async fn close(self) -> Result<(), DbError> {
        // Holding every permit means no read is running; closing the
        // semaphore makes later reads fail. A second closer finds it
        // closed and goes on to wait for the writer.
        if let Ok(all) = self.readers.permits.acquire_many(READERS).await {
            self.readers.permits.close();
            for reader in &self.readers.connections {
                drop(reader.lock().unwrap_or_else(PoisonError::into_inner).take());
            }
            drop(all);
        }
        let (reply, answer) = oneshot::channel();
        self.writer
            .send(Message::Close(reply))
            .await
            .map_err(|_| DbError::WriterStopped)?;
        answer.await.map_err(|_| DbError::WriterStopped)?
    }

    /// Runs `work` on the writer thread, after the writes queued before it.
    pub(crate) async fn write<T, F>(&self, work: F) -> Result<T, DbError>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T, DbError> + Send + 'static,
    {
        self.faults.check()?;
        let (reply, answer) = oneshot::channel();
        let job: Job = Box::new(move |conn| {
            // The caller may have given up waiting; the work is done anyway.
            let _ = reply.send(work(conn));
        });
        self.writer
            .send(Message::Run(job))
            .await
            .map_err(|_| DbError::WriterStopped)?;
        answer.await.map_err(|_| DbError::WriterStopped)?
    }

    /// Runs `work` on a free read-only connection, waiting for one first.
    pub(crate) async fn read<T, F>(&self, work: F) -> Result<T, DbError>
    where
        T: Send + 'static,
        F: FnOnce(&Connection) -> Result<T, DbError> + Send + 'static,
    {
        self.faults.check()?;
        let permit = Arc::clone(&self.readers.permits)
            .acquire_owned()
            .await
            .map_err(|_| DbError::Closed)?;
        let readers = Arc::clone(&self.readers);
        tokio::task::spawn_blocking(move || {
            // Declared first, so dropped after the connection's guard: with
            // a permit, at most READERS - 1 other reads hold a connection.
            let _permit = permit;
            let guard = readers
                .connections
                .iter()
                .find_map(|reader| match reader.try_lock() {
                    Ok(conn) => Some(conn),
                    // Only builds that unwind get here (release aborts on
                    // panic); the connection itself is still usable.
                    Err(TryLockError::Poisoned(poisoned)) => Some(poisoned.into_inner()),
                    Err(TryLockError::WouldBlock) => None,
                })
                .ok_or(DbError::ReaderFailed)?;
            // Close takes every permit before emptying the slots.
            let conn = guard.as_ref().ok_or(DbError::Closed)?;
            work(conn)
        })
        .await
        .map_err(|_| DbError::ReaderFailed)?
    }

    /// Stores `value` under `key`, replacing an earlier value.
    ///
    /// Settings are not for secrets: they are stored in plain text.
    ///
    /// # Errors
    ///
    /// [`DbError::Invalid`] for a value over 64 KiB, and the errors of
    /// writing.
    pub async fn set_setting(&self, key: &SettingKey, value: &str) -> Result<(), DbError> {
        if value.len() > MAX_SETTING_VALUE_LEN {
            return Err(DbError::Invalid {
                what: "setting value",
                rule: "must be at most 64 KiB",
            });
        }
        let (key, value, now) = (key.as_str().to_owned(), value.to_owned(), now_unix_ms());
        self.write(move |conn| {
            conn.execute(sql::SET_SETTING, params![key, value, now])?;
            Ok(())
        })
        .await
    }

    /// The value stored under `key`, if any.
    ///
    /// # Errors
    ///
    /// The errors of reading.
    pub async fn setting(&self, key: &SettingKey) -> Result<Option<String>, DbError> {
        let key = key.as_str().to_owned();
        self.read(move |conn| {
            Ok(conn
                .query_row(sql::GET_SETTING, [key], |row| row.get(0))
                .optional()?)
        })
        .await
    }

    /// Records `event` at the current time and returns its new id.
    ///
    /// # Errors
    ///
    /// The errors of writing.
    pub async fn append_audit(&self, event: NewAuditEvent) -> Result<AuditEventId, DbError> {
        self.append_audit_dated(event, now_unix_ms()).await
    }

    /// [`Database::append_audit`] dated `at_unix_ms` instead of now, for
    /// tests of code that reads the audit log's dates (retention). Only
    /// with the `testing` feature, which a release build never has.
    ///
    /// # Errors
    ///
    /// The errors of writing.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub async fn append_audit_at(
        &self,
        event: NewAuditEvent,
        at_unix_ms: i64,
    ) -> Result<AuditEventId, DbError> {
        self.append_audit_dated(event, at_unix_ms).await
    }

    async fn append_audit_dated(
        &self,
        event: NewAuditEvent,
        now: i64,
    ) -> Result<AuditEventId, DbError> {
        let id = AuditEventId::generate();
        self.write(move |conn| {
            conn.execute(
                sql::APPEND_AUDIT,
                params![
                    id.to_string(),
                    now,
                    event.actor,
                    event.action,
                    event.target,
                    event.source
                ],
            )?;
            Ok(id)
        })
        .await
    }

    /// Up to `limit` audit events recorded after the one numbered `after`
    /// (0 for the start), oldest first.
    ///
    /// # Errors
    ///
    /// [`DbError::Invalid`] for a `limit` of 0 or over [`MAX_AUDIT_PAGE`],
    /// [`DbError::Corrupt`] for a stored id that does not parse, and the
    /// errors of reading.
    pub async fn audit_events(&self, after: i64, limit: u32) -> Result<Vec<AuditEvent>, DbError> {
        if limit == 0 || limit > MAX_AUDIT_PAGE {
            return Err(DbError::Invalid {
                what: "audit page size",
                rule: "must be 1 to 1000",
            });
        }
        self.read(move |conn| {
            let mut statement = conn.prepare(sql::AUDIT_AFTER)?;
            // The tables are STRICT, so a row only fails to decode when the
            // file was changed outside SQLite.
            let rows = statement.query_map(params![after, limit], |row| {
                failpoint::inject("db.audit.row", AuditRow::try_from(row), || {
                    rusqlite::Error::InvalidQuery
                })
            })?;
            rows.map(|row| {
                let (seq, id, at_unix_ms, actor, action, target, source) = row?;
                let id = AuditEventId::from_str(&id).map_err(|_| DbError::Corrupt {
                    what: "audit event id",
                })?;
                Ok(AuditEvent {
                    seq,
                    id,
                    at_unix_ms,
                    actor,
                    action,
                    target,
                    source,
                })
            })
            .collect()
        })
        .await
    }

    /// Reads the schema version through a read-only connection, which shows
    /// that the database can still be read and is the one this process
    /// migrated. Health checks call this.
    ///
    /// # Errors
    ///
    /// [`DbError::SchemaChanged`] when the file holds another schema
    /// version, and the errors of reading.
    pub async fn check(&self) -> Result<(), DbError> {
        let found: i64 = self
            .read(|conn| Ok(conn.query_row(sql::SCHEMA_VERSION, [], |row| row.get(0))?))
            .await?;
        if found == i64::from(SCHEMA_VERSION) {
            Ok(())
        } else {
            Err(DbError::SchemaChanged {
                found,
                expected: SCHEMA_VERSION,
            })
        }
    }

    /// Writes a consistent copy of the database to `target`, a new file
    /// with mode `0600`. Writes wait while the copy is made.
    ///
    /// # Errors
    ///
    /// [`DbError::Invalid`] for a relative or non-UTF-8 path, an I/O error
    /// when `target` exists or cannot be created, and the errors of SQLite.
    pub async fn backup(&self, target: &Path) -> Result<(), DbError> {
        let target = target.to_owned();
        self.write(move |conn| copy_into(conn, &target)).await
    }
}

/// The writer thread: runs jobs in order until told to close or until
/// every handle is gone, then closes the connection and the lock.
fn serve(mut conn: Connection, lock: File, mut messages: mpsc::Receiver<Message>) {
    let mut closers = Vec::new();
    while let Some(message) = messages.blocking_recv() {
        match message {
            Message::Run(job) => job(&mut conn),
            Message::Close(reply) => {
                // Later sends fail; jobs already queued still run.
                messages.close();
                closers.push(reply);
            }
        }
    }
    let mut closed = failpoint::inject(
        "db.close",
        conn.close().map_err(|(_, error)| DbError::from(error)),
        || DbError::Sqlite(rusqlite::Error::InvalidQuery),
    );
    drop(lock);
    for reply in closers {
        // A closer that stopped waiting needs no answer.
        let _ = reply.send(std::mem::replace(&mut closed, Ok(())));
    }
}

/// Copies the database behind `conn` into `target`, a new file with mode
/// `0600`, and removes that file again if the copy fails.
fn copy_into(conn: &Connection, target: &Path) -> Result<(), DbError> {
    // Absolute, so SQLite never reads it as a `file:` URI.
    let text = target
        .to_str()
        .filter(|_| target.is_absolute())
        .ok_or(DbError::Invalid {
            what: "backup path",
            rule: "must be an absolute UTF-8 path",
        })?;
    files::create_private(target)?;
    let copied = conn.execute(sql::BACKUP, [text]);
    if copied.is_err() {
        // The file is ours and incomplete; the copy error is what matters.
        let _ = std::fs::remove_file(target);
    }
    copied.map(drop).map_err(DbError::from)
}

/// The current time in Unix milliseconds; 0 if the clock is before 1970.
pub(crate) fn now_unix_ms() -> i64 {
    let since = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or(Duration::ZERO);
    i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::error::Error as _;
    use std::fs::{self, Permissions};
    use std::future::Future;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::path::PathBuf;
    use std::pin::Pin;
    use std::sync::mpsc as std_mpsc;
    use std::task::{Context, Poll, Waker};

    use super::*;
    use crate::migrate::Migration;
    use crate::model::{MAX_AUDIT_TEXT_LEN, MAX_SETTING_KEY_LEN};

    type Pending<'a> = Pin<Box<dyn Future<Output = Result<(), DbError>> + 'a>>;

    struct Fixture {
        parent: tempfile::TempDir,
        dir: PathBuf,
        db: Database,
    }

    fn fixture() -> Fixture {
        let parent = tempfile::tempdir().unwrap();
        let dir = parent.path().join("data");
        let db = Database::open(&dir).unwrap();
        Fixture { parent, dir, db }
    }

    fn key(text: &str) -> SettingKey {
        text.parse().unwrap()
    }

    fn event(actor: &str, target: Option<&str>) -> NewAuditEvent {
        NewAuditEvent::new(actor, "settings.update", target, "socket").unwrap()
    }

    fn private_dir(parent: &Path, name: &str) -> PathBuf {
        let dir = parent.join(name);
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, Permissions::from_mode(0o700)).unwrap();
        dir
    }

    /// Polls `future` once, so it runs up to its first wait.
    fn poll_once<F: Future + ?Sized>(future: Pin<&mut F>) -> Poll<F::Output> {
        future.poll(&mut Context::from_waker(Waker::noop()))
    }

    /// Holds the writer until the returned sender is used or dropped.
    async fn block_writer(db: &Database) -> std_mpsc::Sender<()> {
        let (started, has_started) = std_mpsc::channel();
        let (release, gate) = std_mpsc::channel::<()>();
        let job: Job = Box::new(move |_| {
            started.send(()).unwrap();
            let _ = gate.recv();
        });
        db.writer.send(Message::Run(job)).await.unwrap();
        has_started.recv().unwrap();
        release
    }

    async fn raw_write(db: &Database, sql: &'static str) -> Result<usize, DbError> {
        db.write(move |conn| Ok(conn.execute(sql, [])?)).await
    }

    #[test]
    fn handles_can_move_between_threads() {
        fn shared<T: Send + Sync + Clone>() {}
        shared::<Database>();
    }

    #[tokio::test]
    async fn every_statement_prepares_against_the_schema() {
        let f = fixture();

        f.db.write(|conn| {
            for statement in sql::WRITES {
                conn.prepare(statement)?;
            }
            Ok(())
        })
        .await
        .unwrap();
        f.db.read(|conn| {
            for statement in sql::READS {
                conn.prepare(statement)?;
            }
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn check_passes_on_a_migrated_database() {
        let f = fixture();

        f.db.check().await.unwrap();
    }

    #[tokio::test]
    async fn check_fails_when_the_schema_version_was_changed() {
        let f = fixture();
        let expected = SCHEMA_VERSION;
        let next = i64::from(expected).checked_add(1).unwrap();
        for found in [0, next, -1] {
            f.db.write(move |conn| {
                conn.pragma_update(None, "user_version", found)?;
                Ok(())
            })
            .await
            .unwrap();

            let error = f.db.check().await.unwrap_err();

            assert!(
                matches!(error, DbError::SchemaChanged { found: f, expected: e } if f == found && e == expected),
                "{error:?}"
            );
        }
        assert_eq!(
            DbError::SchemaChanged {
                found: 2,
                expected: 1
            }
            .to_string(),
            "the schema version is 2, not 1; the database was changed outside Rakitra"
        );
    }

    #[tokio::test]
    async fn check_fails_once_the_database_is_closed() {
        let f = fixture();
        let handle = f.db.clone();
        f.db.close().await.unwrap();

        assert!(matches!(handle.check().await, Err(DbError::Closed)));
    }

    #[tokio::test]
    async fn settings_are_stored_replaced_and_read_back() {
        let f = fixture();
        let before = now_unix_ms();

        assert_eq!(f.db.setting(&key("panel.mode")).await.unwrap(), None);
        f.db.set_setting(&key("panel.mode"), "dark").await.unwrap();
        f.db.set_setting(&key("panel.mode"), "light").await.unwrap();
        f.db.set_setting(&key("other"), "").await.unwrap();

        assert_eq!(
            f.db.setting(&key("panel.mode")).await.unwrap().as_deref(),
            Some("light")
        );
        assert_eq!(
            f.db.setting(&key("other")).await.unwrap().as_deref(),
            Some("")
        );
        let stamped: i64 =
            f.db.read(|conn| {
                Ok(conn.query_row(
                    "SELECT updated_at FROM settings WHERE key = 'panel.mode'",
                    [],
                    |row| row.get(0),
                )?)
            })
            .await
            .unwrap();
        assert!((before..=now_unix_ms()).contains(&stamped));
    }

    #[tokio::test]
    async fn setting_values_are_limited_to_64_kib() {
        let f = fixture();
        let largest = "é".repeat(MAX_SETTING_VALUE_LEN / 2);

        f.db.set_setting(&key("big"), &largest).await.unwrap();
        let error =
            f.db.set_setting(&key("big"), &format!("{largest}x"))
                .await
                .unwrap_err();

        assert_eq!(
            error.to_string(),
            "invalid setting value: must be at most 64 KiB"
        );
        assert_eq!(f.db.setting(&key("big")).await.unwrap(), Some(largest));
    }

    #[tokio::test]
    async fn the_schema_and_the_code_agree_on_limits() {
        let f = fixture();
        let insert = |key: String, value: usize, actor: usize| {
            f.db.write(move |conn| {
                conn.execute(
                    "INSERT INTO settings VALUES (?1, CAST(zeroblob(?2) AS TEXT), 0)",
                    params![key, i64::try_from(value).unwrap()],
                )?;
                conn.execute(
                    "INSERT INTO audit_log (id, at, actor, action, source) \
                     VALUES (?1, 0, ?2, 'a', 's')",
                    params![AuditEventId::generate().to_string(), "a".repeat(actor)],
                )?;
                Ok(())
            })
        };
        let longest = || "k".repeat(MAX_SETTING_KEY_LEN);

        insert(longest(), MAX_SETTING_VALUE_LEN, MAX_AUDIT_TEXT_LEN)
            .await
            .unwrap();
        for (key, value, actor) in [
            (format!("{}k", longest()), 1, 1),
            ("v".to_owned(), MAX_SETTING_VALUE_LEN + 1, 1),
            ("a".to_owned(), 1, MAX_AUDIT_TEXT_LEN + 1),
        ] {
            assert!(insert(key, value, actor).await.is_err(), "{value} {actor}");
        }
    }

    #[tokio::test]
    async fn the_schema_enforces_the_limits_too() {
        let f = fixture();

        for sql in [
            "INSERT INTO settings VALUES ('k', zeroblob(65537), 0)",
            "INSERT INTO settings VALUES ('k', CAST(zeroblob(65537) AS TEXT), 0)",
            "INSERT INTO settings VALUES ('', 'v', 0)",
            "INSERT INTO settings VALUES ('k', 'v', 'not a number')",
            "INSERT INTO audit_log (id, at, actor, action, source) VALUES ('short', 0, 'a', 'a', 's')",
            "INSERT INTO audit_log (id, at, actor, action, source) \
             VALUES ('0190f5a4-7b2c-7d3e-8f00-112233445566', 0, '', 'a', 's')",
        ] {
            assert!(raw_write(&f.db, sql).await.is_err(), "{sql}");
        }
    }

    #[tokio::test]
    async fn audit_events_are_paged_oldest_first() {
        let f = fixture();
        let before = now_unix_ms();
        let first =
            f.db.append_audit(event("owner", Some("panel.mode")))
                .await
                .unwrap();
        let second = f.db.append_audit(event("admin", None)).await.unwrap();
        let third = f.db.append_audit(event("owner", None)).await.unwrap();

        let all = f.db.audit_events(0, MAX_AUDIT_PAGE).await.unwrap();
        let page = f.db.audit_events(all[0].seq, 1).await.unwrap();

        assert_eq!(
            all.iter().map(|e| e.id).collect::<Vec<_>>(),
            [first, second, third]
        );
        assert!(all.windows(2).all(|pair| pair[0].seq < pair[1].seq));
        assert_eq!(all[0].actor, "owner");
        assert_eq!(all[0].action, "settings.update");
        assert_eq!(all[0].target.as_deref(), Some("panel.mode"));
        assert_eq!(all[0].source, "socket");
        assert_eq!(all[1].target, None);
        assert!(
            all.iter()
                .all(|e| (before..=now_unix_ms()).contains(&e.at_unix_ms))
        );
        assert_eq!(page, [all[1].clone()]);
        assert_eq!(f.db.audit_events(all[2].seq, 10).await.unwrap(), []);
    }

    #[tokio::test]
    async fn audit_page_size_is_1_to_1000() {
        let f = fixture();

        for limit in [0, MAX_AUDIT_PAGE + 1, u32::MAX] {
            let error = f.db.audit_events(0, limit).await.unwrap_err();
            assert_eq!(
                error.to_string(),
                "invalid audit page size: must be 1 to 1000"
            );
        }
        f.db.append_audit(event("owner", None)).await.unwrap();
        f.db.append_audit(event("admin", None)).await.unwrap();
        let one = f.db.audit_events(-1, 1).await.unwrap();
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].actor, "owner");
        assert_eq!(f.db.audit_events(0, MAX_AUDIT_PAGE).await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn audit_events_cannot_be_changed_or_removed() {
        let f = fixture();
        f.db.append_audit(event("owner", None)).await.unwrap();
        let kept = f.db.audit_events(0, 10).await.unwrap();
        let replace: &'static str = "INSERT OR REPLACE INTO audit_log (seq, id, at, actor, action, source) \
             SELECT seq, id, at, 'forged', action, source FROM audit_log";

        for (sql, rule) in [
            ("UPDATE audit_log SET actor = 'forged'", "append-only"),
            ("DELETE FROM audit_log", "keeps events for at least 90 days"),
            (replace, "append-only"),
        ] {
            let error = raw_write(&f.db, sql).await.unwrap_err();
            assert!(format!("{error:?}").contains(rule), "{sql}: {error:?}");
        }

        assert_eq!(f.db.audit_events(0, 10).await.unwrap(), kept);
    }

    #[tokio::test]
    async fn an_audit_id_that_does_not_parse_is_corruption() {
        let f = fixture();
        raw_write(
            &f.db,
            "INSERT INTO audit_log (id, at, actor, action, source) \
             VALUES ('zzzzzzzz-zzzz-zzzz-zzzz-zzzzzzzzzzzz', 0, 'a', 'a', 's')",
        )
        .await
        .unwrap();

        let error = f.db.audit_events(0, 10).await.unwrap_err();

        assert!(matches!(
            error,
            DbError::Corrupt {
                what: "audit event id"
            }
        ));
    }

    #[tokio::test]
    async fn a_full_queue_makes_writers_wait_in_order() {
        let f = fixture();
        raw_write(&f.db, "CREATE TABLE seen (n INTEGER NOT NULL)")
            .await
            .unwrap();
        let release = block_writer(&f.db).await;
        let mut writes: Vec<Pending<'_>> = Vec::new();
        for n in 0..=WRITE_QUEUE {
            let n = i64::try_from(n).unwrap();
            writes.push(Box::pin(f.db.write(move |conn| {
                conn.execute("INSERT INTO seen VALUES (?1)", [n])?;
                Ok(())
            })));
        }

        for write in &mut writes {
            assert!(poll_once(write.as_mut()).is_pending());
        }
        assert_eq!(f.db.writer.capacity(), 0);
        release.send(()).unwrap();
        for write in writes {
            write.await.unwrap();
        }

        let seen: Vec<i64> =
            f.db.read(|conn| {
                let mut statement = conn.prepare("SELECT n FROM seen ORDER BY rowid")?;
                let rows = statement.query_map([], |row| row.get(0))?;
                Ok(rows.collect::<Result<_, _>>()?)
            })
            .await
            .unwrap();
        assert_eq!(
            seen,
            (0..=i64::try_from(WRITE_QUEUE).unwrap()).collect::<Vec<_>>()
        );
    }

    #[tokio::test]
    async fn statements_on_a_dropped_table_fail_with_sqlites_error() {
        let f = fixture();
        raw_write(&f.db, "DROP TABLE settings").await.unwrap();
        raw_write(&f.db, "DROP TABLE audit_log").await.unwrap();

        let set = f.db.set_setting(&key("a"), "b").await.unwrap_err();
        let get = f.db.setting(&key("a")).await.unwrap_err();
        let append = f.db.append_audit(event("owner", None)).await.unwrap_err();
        let list = f.db.audit_events(0, 10).await.unwrap_err();

        for error in [set, get, append, list] {
            assert!(
                matches!(&error, DbError::Sqlite(rusqlite::Error::SqliteFailure(..))),
                "{error:?}"
            );
            assert!(
                error
                    .source()
                    .unwrap()
                    .to_string()
                    .contains("no such table"),
                "{error:?}"
            );
        }
        // The database itself still works.
        f.db.check().await.unwrap();
    }

    #[tokio::test]
    async fn a_panicking_write_stops_the_writer_for_good() {
        let f = fixture();

        let error =
            f.db.write::<(), _>(|_| panic!("bug in a write"))
                .await
                .unwrap_err();
        let after = f.db.set_setting(&key("a"), "b").await.unwrap_err();

        assert!(matches!(error, DbError::WriterStopped));
        assert!(matches!(after, DbError::WriterStopped));
        assert_eq!(after.to_string(), "the database writer has stopped");
    }

    #[tokio::test]
    async fn a_panicking_read_fails_alone() {
        let f = fixture();
        f.db.set_setting(&key("a"), "b").await.unwrap();

        let error =
            f.db.read::<(), _>(|_| panic!("bug in a read"))
                .await
                .unwrap_err();

        assert!(matches!(error, DbError::ReaderFailed));
        assert_eq!(error.to_string(), "a database reader failed");
        for _ in 0..READERS * 2 {
            assert_eq!(f.db.setting(&key("a")).await.unwrap().as_deref(), Some("b"));
        }
    }

    #[cfg(feature = "testing")]
    #[tokio::test]
    async fn the_chosen_call_fails_once_and_the_calls_are_counted() {
        let f = fixture();
        f.db.fail_call(1);

        f.db.set_setting(&key("a"), "b").await.unwrap();
        let second = f.db.setting(&key("a")).await.unwrap_err();
        let third = f.db.setting(&key("a")).await.unwrap();

        assert!(matches!(second, DbError::WriterStopped));
        assert_eq!(third.as_deref(), Some("b"));
        assert_eq!(f.db.calls_made(), 3);
    }

    #[tokio::test]
    async fn readers_see_committed_writes_and_cannot_write() {
        let f = fixture();
        f.db.set_setting(&key("a"), "b").await.unwrap();

        let error =
            f.db.read(|conn| Ok(conn.execute("DELETE FROM settings", [])?))
                .await
                .unwrap_err();

        assert!(matches!(error, DbError::Sqlite(_)));
        assert_eq!(f.db.setting(&key("a")).await.unwrap().as_deref(), Some("b"));
    }

    #[tokio::test]
    async fn a_backup_opens_as_an_identical_database() {
        let f = fixture();
        f.db.set_setting(&key("panel.mode"), "dark").await.unwrap();
        f.db.append_audit(event("owner", Some("panel.mode")))
            .await
            .unwrap();
        let copy_dir = private_dir(f.parent.path(), "copy");
        let target = copy_dir.join("rakitra.db");

        f.db.backup(&target).await.unwrap();

        let meta = fs::metadata(&target).unwrap();
        assert_eq!(meta.mode() & 0o7777, 0o600);
        let copy = Database::open(&copy_dir).unwrap();
        assert_eq!(
            copy.setting(&key("panel.mode")).await.unwrap().as_deref(),
            Some("dark")
        );
        assert_eq!(
            copy.audit_events(0, 10).await.unwrap(),
            f.db.audit_events(0, 10).await.unwrap()
        );
        assert_eq!(
            copy.read(|conn| Ok(
                conn.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))?
            ))
            .await
            .unwrap(),
            migrate::latest(migrate::MIGRATIONS)
        );
    }

    #[tokio::test]
    async fn a_backup_never_overwrites_a_file() {
        let f = fixture();
        let target = f.parent.path().join("existing.db");
        fs::write(&target, "keep me").unwrap();

        let error = f.db.backup(&target).await.unwrap_err();

        assert!(matches!(
            error,
            DbError::Io {
                action: "creating",
                ..
            }
        ));
        assert_eq!(fs::read_to_string(&target).unwrap(), "keep me");
    }

    #[tokio::test]
    async fn a_backup_path_must_be_absolute_utf8() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        let f = fixture();
        let not_utf8 = f.parent.path().join(OsStr::from_bytes(b"\xff.db"));

        for target in [
            Path::new("file:copy.db?mode=rwc"),
            Path::new("copy.db"),
            &not_utf8,
        ] {
            let error = f.db.backup(target).await.unwrap_err();
            assert_eq!(
                error.to_string(),
                "invalid backup path: must be an absolute UTF-8 path"
            );
        }
        assert!(!not_utf8.exists());
    }

    #[test]
    fn a_failed_copy_leaves_no_file() {
        let parent = tempfile::tempdir().unwrap();
        let target = parent.path().join("copy.db");
        let conn = Connection::open_in_memory().unwrap();
        // SQLite cannot vacuum inside a transaction.
        conn.execute_batch("BEGIN; CREATE TABLE t (x);").unwrap();

        let error = copy_into(&conn, &target).unwrap_err();

        assert!(matches!(error, DbError::Sqlite(_)), "{error:?}");
        assert!(!target.exists());
    }

    #[tokio::test]
    async fn an_upgrade_keeps_a_private_copy_of_the_old_database() {
        let parent = tempfile::tempdir().unwrap();
        let dir = parent.path().join("data");
        let uid = files::own_uid().unwrap();
        let v1 = Migration {
            version: 1,
            sql: "CREATE TABLE t (x TEXT NOT NULL); INSERT INTO t VALUES ('old');",
        };
        let v2 = Migration {
            version: 2,
            sql: "DELETE FROM t;",
        };
        Database::open_as(&dir, uid, &[v1])
            .unwrap()
            .close()
            .await
            .unwrap();
        let before = now_unix_ms();

        for _ in 0..2 {
            let db = Database::open_as(&dir, uid, &[v1, v2]).unwrap();
            db.close().await.unwrap();
        }

        let copies: Vec<PathBuf> = fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.to_string_lossy().contains("rakitra-v"))
            .collect();
        assert_eq!(copies.len(), 1, "{copies:?}");
        let name = copies[0].file_name().unwrap().to_str().unwrap();
        let stamp: i64 = name
            .strip_prefix("rakitra-v1-")
            .and_then(|rest| rest.strip_suffix(".db"))
            .unwrap()
            .parse()
            .unwrap();
        assert!((before..=now_unix_ms()).contains(&stamp));
        assert_eq!(fs::metadata(&copies[0]).unwrap().mode() & 0o7777, 0o600);
        let copy = Connection::open(&copies[0]).unwrap();
        let old: String = copy
            .query_row("SELECT x FROM t", [], |row| row.get(0))
            .unwrap();
        assert_eq!(old, "old");
    }

    fn upgrade_copies(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|name| name.starts_with("rakitra-v"))
            .collect();
        names.sort();
        names
    }

    /// Migrations 1..=n, each adding a table.
    fn steps(n: i64) -> Vec<Migration> {
        const SQL: [&str; 5] = [
            "CREATE TABLE t1 (x);",
            "CREATE TABLE t2 (x);",
            "CREATE TABLE t3 (x);",
            "CREATE TABLE t4 (x);",
            "CREATE TABLE t5 (x);",
        ];
        (1..=n)
            .zip(SQL)
            .map(|(version, sql)| Migration { version, sql })
            .collect()
    }

    #[tokio::test]
    async fn upgrades_keep_only_the_newest_three_copies() {
        let parent = tempfile::tempdir().unwrap();
        let dir = parent.path().join("data");
        let uid = files::own_uid().unwrap();
        Database::open_as(&dir, uid, &steps(1))
            .unwrap()
            .close()
            .await
            .unwrap();
        let mut seen = Vec::new();

        for n in 2..=5 {
            let db = Database::open_as(&dir, uid, &steps(n)).unwrap();
            assert!(
                db.backup_problems().is_empty(),
                "{:?}",
                db.backup_problems()
            );
            db.close().await.unwrap();
            seen.push(upgrade_copies(&dir).len());
        }

        assert_eq!(seen, [1, 2, 3, 3]);
        let versions: Vec<String> = upgrade_copies(&dir)
            .iter()
            .map(|name| name.split('-').nth(1).unwrap().to_owned())
            .collect();
        assert_eq!(versions, ["v2", "v3", "v4"]);
    }

    #[tokio::test]
    async fn opening_without_a_migration_removes_no_copy() {
        let f = fixture();
        f.db.close().await.unwrap();
        for unix_ms in 1..=5 {
            files::create_private(&f.dir.join(format!("rakitra-v1-{unix_ms}.db"))).unwrap();
        }

        let db = Database::open(&f.dir).unwrap();

        assert!(db.backup_problems().is_empty());
        assert_eq!(upgrade_copies(&f.dir).len(), 5);
        db.close().await.unwrap();
    }

    #[tokio::test]
    async fn a_failed_migration_removes_no_copy() {
        let parent = tempfile::tempdir().unwrap();
        let dir = parent.path().join("data");
        let uid = files::own_uid().unwrap();
        Database::open_as(&dir, uid, &steps(1))
            .unwrap()
            .close()
            .await
            .unwrap();
        for unix_ms in 1..=4 {
            files::create_private(&dir.join(format!("rakitra-v1-{unix_ms}.db"))).unwrap();
        }
        let broken = [
            steps(1)[0],
            Migration {
                version: 2,
                sql: "CREATE TABLE t1 (x);",
            },
        ];

        let error = Database::open_as(&dir, uid, &broken).unwrap_err();

        assert!(
            matches!(error, DbError::Migration { version: 2, .. }),
            "{error:?}"
        );
        assert_eq!(
            upgrade_copies(&dir).len(),
            5,
            "the four old ones and the new one"
        );
    }

    #[tokio::test]
    async fn a_copy_that_is_not_ours_is_reported_after_an_upgrade() {
        let parent = tempfile::tempdir().unwrap();
        let dir = parent.path().join("data");
        let uid = files::own_uid().unwrap();
        Database::open_as(&dir, uid, &steps(1))
            .unwrap()
            .close()
            .await
            .unwrap();
        let planted = dir.join("rakitra-v1-1.db");
        std::os::unix::fs::symlink(parent.path(), &planted).unwrap();

        let db = Database::open_as(&dir, uid, &steps(2)).unwrap();

        assert!(
            matches!(db.backup_problems(), [DbError::UnsafePath { .. }]),
            "{:?}",
            db.backup_problems()
        );
        assert_eq!(db.clone().backup_problems().len(), 1, "clones share it");
        assert!(fs::symlink_metadata(&planted).is_ok());
        db.close().await.unwrap();
    }

    #[tokio::test]
    async fn an_upgrade_without_room_for_the_copy_does_not_migrate() {
        let parent = tempfile::tempdir().unwrap();
        let dir = parent.path().join("data");
        let uid = files::own_uid().unwrap();
        let v1 = Migration {
            version: 1,
            sql: "CREATE TABLE t (x);",
        };
        let v2 = Migration {
            version: 2,
            sql: "CREATE TABLE u (x);",
        };
        Database::open_as(&dir, uid, &[v1])
            .unwrap()
            .close()
            .await
            .unwrap();
        // SQLite may open its existing side files; the copy cannot be
        // created in the now read-only directory.
        for side in ["rakitra.db-wal", "rakitra.db-shm"] {
            files::create_private(&dir.join(side)).unwrap();
        }
        fs::set_permissions(&dir, Permissions::from_mode(0o500)).unwrap();

        let error = Database::open_as(&dir, uid, &[v1, v2]).unwrap_err();
        fs::set_permissions(&dir, Permissions::from_mode(0o700)).unwrap();

        assert!(
            matches!(
                error,
                DbError::Io {
                    action: "creating",
                    ..
                }
            ),
            "{error:?}"
        );
        let conn = Connection::open(dir.join("rakitra.db")).unwrap();
        let version: i64 = conn
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(version, 1);
    }

    #[tokio::test]
    async fn the_database_reopens_with_its_data() {
        let f = fixture();
        f.db.set_setting(&key("a"), "b").await.unwrap();
        let Fixture {
            parent: _parent,
            dir,
            db,
        } = f;
        db.close().await.unwrap();

        let again = Database::open(&dir).unwrap();

        assert_eq!(
            again.setting(&key("a")).await.unwrap().as_deref(),
            Some("b")
        );
    }

    #[test]
    fn a_directory_of_another_user_is_refused() {
        let parent = tempfile::tempdir().unwrap();
        let other = files::own_uid().unwrap().wrapping_add(1);

        let error =
            Database::open_as(&parent.path().join("data"), other, migrate::MIGRATIONS).unwrap_err();

        assert!(matches!(error, DbError::UnsafePath { .. }), "{error:?}");
    }

    #[test]
    fn a_file_that_is_not_a_database_is_refused() {
        let parent = tempfile::tempdir().unwrap();
        let dir = private_dir(parent.path(), "data");
        fs::write(dir.join("rakitra.db"), vec![b'x'; 8192]).unwrap();
        fs::set_permissions(dir.join("rakitra.db"), Permissions::from_mode(0o600)).unwrap();

        let error = Database::open(&dir).unwrap_err();

        assert!(matches!(error, DbError::Sqlite(_)), "{error:?}");
        assert_eq!(fs::read(dir.join("rakitra.db")).unwrap(), vec![b'x'; 8192]);
    }

    #[tokio::test]
    async fn a_database_from_a_newer_build_is_left_alone() {
        let parent = tempfile::tempdir().unwrap();
        let dir = parent.path().join("data");
        let known = migrate::latest(migrate::MIGRATIONS);
        let next = known.checked_add(1).unwrap();
        let mut newer = migrate::MIGRATIONS.to_vec();
        newer.push(Migration {
            version: next,
            sql: "CREATE TABLE later (x);",
        });
        let db = Database::open_as(&dir, files::own_uid().unwrap(), &newer).unwrap();
        db.close().await.unwrap();

        let error = Database::open(&dir).unwrap_err();

        assert!(
            matches!(error, DbError::NewerSchema { found, known: k } if found == next && k == known),
            "{error:?}"
        );
    }

    #[test]
    fn a_failed_migration_stops_the_open() {
        let parent = tempfile::tempdir().unwrap();
        let broken = [Migration {
            version: 1,
            sql: "CREATE TABLE t (x); SELECT * FROM missing;",
        }];

        let error = Database::open_as(
            &parent.path().join("data"),
            files::own_uid().unwrap(),
            &broken,
        )
        .unwrap_err();

        assert!(
            matches!(error, DbError::Migration { version: 1, .. }),
            "{error:?}"
        );
    }

    #[test]
    fn the_clock_reads_as_unix_milliseconds() {
        let now = now_unix_ms();
        // 2025-01-01 and 2100-01-01: milliseconds, not seconds or nanoseconds.
        assert!(
            (1_735_689_600_000..4_102_444_800_000).contains(&now),
            "{now}"
        );
    }

    #[tokio::test]
    async fn a_second_open_is_refused_until_close() {
        let f = fixture();

        let error = Database::open(&f.dir).unwrap_err();
        assert!(matches!(&error, DbError::Locked { path } if path.ends_with("rakitra.lock")));
        assert_eq!(
            error.to_string(),
            format!(
                "{} is held by another process",
                f.dir.join("rakitra.lock").display()
            )
        );
        f.db.close().await.unwrap();

        Database::open(&f.dir).unwrap().close().await.unwrap();
    }

    #[tokio::test]
    async fn close_runs_the_queued_writes_first_then_refuses_more() {
        let f = fixture();
        let other = f.db.clone();
        let release = block_writer(&f.db).await;
        let queued_key = key("queued");
        let mut queued = Box::pin(other.set_setting(&queued_key, "yes"));
        assert!(poll_once(queued.as_mut()).is_pending());
        let mut closing = Box::pin(f.db.clone().close());
        assert!(poll_once(closing.as_mut()).is_pending());
        release.send(()).unwrap();

        closing.await.unwrap();
        queued.await.unwrap();

        let late = other.set_setting(&key("late"), "no").await.unwrap_err();
        assert!(matches!(late, DbError::WriterStopped), "{late:?}");
        let read = other.setting(&key("queued")).await.unwrap_err();
        assert!(matches!(read, DbError::Closed), "{read:?}");
        assert_eq!(read.to_string(), "the database is closed");
        let again = other.clone().close().await.unwrap_err();
        assert!(matches!(again, DbError::WriterStopped), "{again:?}");
        drop((other, f.db));
        let reopened = Database::open(&f.dir).unwrap();
        assert_eq!(
            reopened.setting(&key("queued")).await.unwrap().as_deref(),
            Some("yes")
        );
        assert_eq!(reopened.setting(&key("late")).await.unwrap(), None);
    }

    #[tokio::test]
    async fn two_closes_at_once_both_succeed() {
        let f = fixture();
        let release = block_writer(&f.db).await;
        let mut first = Box::pin(f.db.clone().close());
        let mut second = Box::pin(f.db.clone().close());
        assert!(poll_once(first.as_mut()).is_pending());
        assert!(poll_once(second.as_mut()).is_pending());
        release.send(()).unwrap();

        first.await.unwrap();
        second.await.unwrap();
    }

    #[tokio::test]
    async fn reads_beyond_the_pool_wait_for_a_connection() {
        let f = fixture();
        let pool = usize::try_from(READERS).unwrap();
        let (started, mut has_started) = mpsc::channel(pool);
        let mut gates = Vec::new();
        let mut busy = Vec::new();
        for _ in 0..READERS {
            let (open, gate) = std_mpsc::channel::<()>();
            gates.push(open);
            let started = started.clone();
            let db = f.db.clone();
            busy.push(tokio::spawn(async move {
                db.read(move |_| {
                    started.blocking_send(()).unwrap();
                    let _ = gate.recv();
                    Ok(())
                })
                .await
            }));
        }
        for _ in 0..READERS {
            has_started.recv().await.unwrap();
        }

        let a = key("a");
        let mut extra = Box::pin(f.db.setting(&a));
        for _ in 0..3 {
            assert!(poll_once(extra.as_mut()).is_pending());
            tokio::task::yield_now().await;
        }
        assert_eq!(f.db.readers.permits.available_permits(), 0);
        drop(gates);

        assert_eq!(extra.await.unwrap(), None);
        for read in busy {
            read.await.unwrap().unwrap();
        }
        assert_eq!(f.db.readers.permits.available_permits(), pool);
    }

    #[tokio::test]
    async fn limits_count_bytes_in_the_schema_too() {
        let f = fixture();
        let insert = |actor: String| {
            f.db.write(move |conn| {
                conn.execute(
                    "INSERT INTO audit_log (id, at, actor, action, source) \
                     VALUES (?1, 0, ?2, 'a', 's')",
                    params![AuditEventId::generate().to_string(), actor],
                )?;
                Ok(())
            })
        };

        insert("é".repeat(MAX_AUDIT_TEXT_LEN / 2)).await.unwrap();
        assert!(
            insert("é".repeat(MAX_AUDIT_TEXT_LEN / 2 + 1))
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn close_waits_for_running_reads_and_frees_the_directory() {
        let f = fixture();
        let other = f.db.clone();
        let (started, mut has_started) = mpsc::channel(1);
        let (open, gate) = std_mpsc::channel::<()>();
        let reading = tokio::spawn({
            let db = f.db.clone();
            async move {
                db.read(move |conn| {
                    started.blocking_send(()).unwrap();
                    let _ = gate.recv();
                    Ok(conn.query_row("SELECT count(*) FROM settings", [], |row| {
                        row.get::<_, i64>(0)
                    })?)
                })
                .await
            }
        });
        has_started.recv().await.unwrap();
        let mut closing = Box::pin(f.db.clone().close());
        assert!(poll_once(closing.as_mut()).is_pending());
        drop(open);

        closing.await.unwrap();

        assert_eq!(reading.await.unwrap().unwrap(), 0);
        // A clone is still alive, yet the directory is free: nothing of
        // the old handle touches the files any more.
        let reopened = Database::open(&f.dir).unwrap();
        assert!(matches!(
            other.setting(&key("a")).await,
            Err(DbError::Closed)
        ));
        reopened.close().await.unwrap();
    }

    #[tokio::test]
    async fn many_concurrent_reads_all_get_a_connection() {
        let f = fixture();
        f.db.set_setting(&key("a"), "b").await.unwrap();
        let tasks: Vec<_> = (0..64)
            .map(|_| {
                let db = f.db.clone();
                tokio::spawn(async move {
                    for _ in 0..50 {
                        assert_eq!(db.setting(&key("a")).await.unwrap().as_deref(), Some("b"));
                    }
                })
            })
            .collect();

        for task in tasks {
            task.await.unwrap();
        }
    }
}
