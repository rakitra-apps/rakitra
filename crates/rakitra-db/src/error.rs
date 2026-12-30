//! Errors of the database layer.

use std::io;
use std::path::PathBuf;

use thiserror::Error;

/// Why a database operation failed. Messages name paths and limits, never
/// stored values, so they are safe to log.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum DbError {
    /// A file-system call failed.
    #[error("{action} {path}")]
    Io {
        /// What was being done, such as "creating".
        action: &'static str,
        /// The path it was done to.
        path: PathBuf,
        /// The operating system's error.
        #[source]
        source: io::Error,
    },
    /// A database file or directory is not one only Rakitra can touch.
    #[error("{path} {problem}")]
    UnsafePath {
        /// The path in question.
        path: PathBuf,
        /// What is wrong with it.
        problem: String,
    },
    /// Another process has the data directory open.
    #[error("{path} is held by another process")]
    Locked {
        /// The lock file.
        path: PathBuf,
    },
    /// SQLite refused a statement or could not open the database.
    #[error("sqlite failed")]
    Sqlite(#[from] rusqlite::Error),
    /// The database was written by a newer Rakitra.
    #[error("database schema version {found} is newer than the {known} this build knows")]
    NewerSchema {
        /// `user_version` in the file.
        found: i64,
        /// The last migration of this build.
        known: i64,
    },
    /// A migration failed; it was rolled back as a whole.
    #[error("migration {version} failed")]
    Migration {
        /// The migration's version.
        version: i64,
        /// SQLite's error.
        #[source]
        source: rusqlite::Error,
    },
    /// A setting did not keep its value.
    #[error("pragma {name} is {actual}, expected {expected}")]
    Pragma {
        /// The pragma's name.
        name: &'static str,
        /// What it should be.
        expected: &'static str,
        /// What SQLite reports.
        actual: String,
    },
    /// An argument broke a rule; the message names the rule, not the value.
    #[error("invalid {what}: {rule}")]
    Invalid {
        /// Which argument.
        what: &'static str,
        /// The rule it broke.
        rule: &'static str,
    },
    /// The row an operation names does not exist.
    #[error("{what} not found")]
    NotFound {
        /// What was looked for, such as "project".
        what: &'static str,
    },
    /// A name or host that must be unique is already taken.
    #[error("{what} already exists")]
    Duplicate {
        /// What is taken, such as "project name".
        what: &'static str,
    },
    /// A row cannot be deleted while other rows still belong to it.
    #[error("{what} still has {by}")]
    InUse {
        /// What was to be deleted, such as "project".
        what: &'static str,
        /// What still belongs to it, such as "environments".
        by: &'static str,
    },
    /// A row cannot get another child: it has as many as allowed.
    #[error("{what} already has {max} {of}, the most allowed")]
    Full {
        /// What is full, such as "app".
        what: &'static str,
        /// What it has too many of, such as "env vars".
        of: &'static str,
        /// The most allowed.
        max: usize,
    },
    /// A write would make a row's children hold more bytes than allowed.
    #[error("{what} may hold at most {max} bytes of {of}")]
    TooLarge {
        /// What would hold too much, such as "app".
        what: &'static str,
        /// What it would hold too much of, such as "env vars".
        of: &'static str,
        /// The most bytes allowed.
        max: usize,
    },
    /// A Git token was given for a source URL whose origin is no longer
    /// the one stored: the source was pointed at another server meanwhile.
    #[error("the Git source now points to another server")]
    GitOriginChanged,
    /// A container app was asked for something only a native app can do:
    /// it has no Git source or upload.
    #[error("a container app is deployed from its image")]
    ContainerApp,
    /// An image was deployed to a container app that is built from its
    /// source.
    #[error("the app is built from its source")]
    BuiltFromSource,
    /// A native app was asked for something only a container app has.
    #[error("the app does not run in a container")]
    NotContainerApp,
    /// A change to a user's own credentials came from a session that, by
    /// the time it was written, was gone or no longer in sudo mode.
    #[error("the session making the change is no longer in sudo mode")]
    SudoEnded,
    /// An owner or admin tried to remove the last second factor the public
    /// panel accepts from them (ADR 0061).
    #[error("the last second factor of an owner or admin stays while the panel is public")]
    SecondFactorKept,
    /// Sealing or opening a secret failed: a missing key, a value changed
    /// outside Rakitra, or the system's random source. The message never
    /// holds a key, value or sealed byte.
    #[error("sealing or opening a secret failed")]
    Crypto(#[from] rakitra_crypto::CryptoError),
    /// A stored row does not decode, so the file was changed outside Rakitra.
    #[error("stored {what} does not decode; the database was changed outside Rakitra")]
    Corrupt {
        /// What did not decode.
        what: &'static str,
    },
    /// The schema version in the file is not the one this process migrated
    /// it to, so something else changed the file while it was open.
    #[error(
        "the schema version is {found}, not {expected}; the database was changed outside Rakitra"
    )]
    SchemaChanged {
        /// The version found in the file.
        found: i64,
        /// The version this build migrates to.
        expected: u32,
    },
    /// The database was closed, or its writer thread is gone, so nothing
    /// more can be written.
    #[error("the database writer has stopped")]
    WriterStopped,
    /// The database was closed with [`crate::Database::close`].
    #[error("the database is closed")]
    Closed,
    /// A read could not run. A panicking query reports this in builds that
    /// unwind; release builds abort the process instead.
    #[error("a database reader failed")]
    ReaderFailed,
}

impl DbError {
    /// A closure turning an I/O error into [`DbError::Io`] for `path`.
    pub(crate) fn io(
        action: &'static str,
        path: &std::path::Path,
    ) -> impl FnOnce(io::Error) -> Self {
        let path = path.to_owned();
        move |source| Self::Io {
            action,
            path,
            source,
        }
    }
}
