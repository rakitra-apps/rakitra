//! Where backups go, their schedules and their records (migration 0036,
//! ADR 0063).

use rakitra_core::{
    AccessKeyId, BACKUP_INTERVAL_HOURS, BACKUP_KEEP, BackupBucket, BackupId, BackupPrefix,
    BackupRegion, DatabaseEngine, DatabaseId, S3Endpoint,
};
use rakitra_crypto::{KeyId, Keyring, sealed_key_id};
use rusqlite::{Connection, params};
use secrecy::SecretString;

use crate::Rekeyed;
use crate::database::now_unix_ms;
use crate::model::Actor;
use crate::repository::{change, find, one, refuse_if, rows};
use crate::sealed::stored_key_id;
use crate::workload::{parse, target};
use crate::{Database, DbError, sql};

/// The name of Rakitra's own database as a subject of backups.
const OWN: &str = "rakitra";

/// The most bytes of an error kept with a failed backup.
const MAX_ERROR_LEN: usize = 1024;

/// The most records of failed backups kept for one subject.
const KEPT_FAILURES: u32 = 20;

/// The most backups listed at once, newest first.
const MAX_LISTED: u32 = 1000;

/// The storage backups go to, without its secret key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupTarget {
    /// Its HTTPS address.
    pub endpoint: S3Endpoint,
    /// The region requests are signed for.
    pub region: BackupRegion,
    /// The bucket.
    pub bucket: BackupBucket,
    /// What object names start with.
    pub prefix: BackupPrefix,
    /// The id of the key that signs requests.
    pub access_key: AccessKeyId,
}

/// What is backed up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackupSubject {
    /// A managed database.
    Database(DatabaseId),
    /// Rakitra's own database.
    Rakitra,
}

impl BackupSubject {
    /// The text it is stored as.
    fn key(self) -> String {
        match self {
            Self::Database(id) => id.to_string(),
            Self::Rakitra => OWN.to_owned(),
        }
    }

    /// The database it is, if it is a managed one.
    #[must_use]
    pub const fn database(self) -> Option<DatabaseId> {
        match self {
            Self::Database(id) => Some(id),
            Self::Rakitra => None,
        }
    }

    fn parse(text: &str) -> Result<Self, DbError> {
        if text == OWN {
            Ok(Self::Rakitra)
        } else {
            parse(text, "backup subject").map(Self::Database)
        }
    }
}

/// When a subject is backed up and how many backups stay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackupSchedule {
    /// The hours from one backup to the next.
    pub interval_hours: u32,
    /// How many stored backups stay.
    pub keep: u32,
}

/// Where a backup stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackupState {
    /// Being made or sent.
    Running,
    /// In storage.
    Stored,
    /// Not in storage.
    Failed,
}

impl BackupState {
    /// The text it is stored as.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Stored => "stored",
            Self::Failed => "failed",
        }
    }
}

/// The record of a backup.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Backup {
    /// Its id.
    pub id: BackupId,
    /// The database it is of; `None` for Rakitra's own.
    pub database_id: Option<DatabaseId>,
    /// The database's name when it was made.
    pub name: String,
    /// The database's engine; `None` for Rakitra's own.
    pub engine: Option<DatabaseEngine>,
    /// Where it stands.
    pub state: BackupState,
    /// Its name in storage.
    pub object_key: String,
    /// Its size in storage.
    pub size_bytes: Option<u64>,
    /// Why it failed.
    pub error: Option<String>,
    /// When it started, in Unix milliseconds.
    pub created_at_unix_ms: i64,
    /// When it ended, in Unix milliseconds.
    pub finished_at_unix_ms: Option<i64>,
}

/// Where the last restore into a database stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestoreState {
    /// Still being done.
    Running,
    /// The database holds what the backup held.
    Done,
    /// It failed.
    Failed,
}

impl RestoreState {
    /// The text it is stored as.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Done => "done",
            Self::Failed => "failed",
        }
    }
}

/// The record of the last restore into a database.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Restore {
    /// The backup it restores.
    pub backup_id: BackupId,
    /// Where it stands.
    pub state: RestoreState,
    /// Why it failed.
    pub error: Option<String>,
    /// When it started, in Unix milliseconds.
    pub started_at_unix_ms: i64,
    /// When it ended, in Unix milliseconds.
    pub finished_at_unix_ms: Option<i64>,
}

type RestoreRow = (String, String, Option<String>, i64, Option<i64>);

fn decode_restore(
    (backup, state, error, started, finished): RestoreRow,
) -> Result<Restore, DbError> {
    Ok(Restore {
        backup_id: parse(&backup, "restore backup id")?,
        state: match state.as_str() {
            "running" => RestoreState::Running,
            "done" => RestoreState::Done,
            "failed" => RestoreState::Failed,
            _ => return Err(DbError::Corrupt { what: "restore" }),
        },
        error,
        started_at_unix_ms: started,
        finished_at_unix_ms: finished,
    })
}

/// The columns of a backup, in the order of the queries.
type Row = (
    String,
    Option<String>,
    String,
    Option<String>,
    String,
    String,
    Option<i64>,
    Option<String>,
    i64,
    Option<i64>,
);

fn decode(
    (id, database, name, engine, state, object_key, size, error, created, finished): Row,
) -> Result<Backup, DbError> {
    let corrupt = || DbError::Corrupt { what: "backup" };
    Ok(Backup {
        id: parse(&id, "backup id")?,
        database_id: database
            .map(|id| parse(&id, "backup database id"))
            .transpose()?,
        name,
        engine: engine
            .map(|engine| parse(&engine, "backup engine"))
            .transpose()?,
        state: match state.as_str() {
            "running" => BackupState::Running,
            "stored" => BackupState::Stored,
            "failed" => BackupState::Failed,
            _ => return Err(corrupt()),
        },
        object_key,
        size_bytes: size
            .map(|size| u64::try_from(size).map_err(|_| corrupt()))
            .transpose()?,
        error,
        created_at_unix_ms: created,
        finished_at_unix_ms: finished,
    })
}

type TargetRow = (String, String, String, String, String);

fn decode_target(
    (endpoint, region, bucket, prefix, access_key): TargetRow,
) -> Result<BackupTarget, DbError> {
    Ok(BackupTarget {
        endpoint: parse(&endpoint, "backup endpoint")?,
        region: parse(&region, "backup region")?,
        bucket: parse(&bucket, "backup bucket")?,
        prefix: parse(&prefix, "backup prefix")?,
        access_key: parse(&access_key, "backup access key")?,
    })
}

fn configured(conn: &Connection) -> Result<Option<BackupTarget>, DbError> {
    one(conn, sql::BACKUP_TARGET, [], decode_target)
}

fn sealed_secret(conn: &Connection) -> Result<Option<(KeyId, Vec<u8>)>, DbError> {
    let found = one(
        conn,
        sql::BACKUP_TARGET_SEALED,
        [],
        |row: (i64, Vec<u8>)| Ok(row),
    )?;
    found
        .map(|(key_id, sealed)| {
            let key_id = stored_key_id(key_id, "backup target key id")?;
            if sealed_key_id(&sealed).ok() != Some(key_id) {
                return Err(DbError::Corrupt {
                    what: "backup secret key",
                });
            }
            Ok((key_id, sealed))
        })
        .transpose()
}

impl Database {
    /// Sets the storage backups go to (audit `backup.target`).
    ///
    /// # Errors
    ///
    /// The errors of sealing and writing.
    pub async fn set_backup_target(
        &self,
        actor: &Actor,
        keyring: &Keyring,
        new: &BackupTarget,
        secret: &SecretString,
    ) -> Result<(), DbError> {
        let sealed = keyring.seal_backup_secret(secret)?;
        let key_id = keyring.active().get();
        let (actor, new, now) = (actor.clone(), new.clone(), now_unix_ms());
        self.write(move |conn| {
            change(conn, &actor, "backup.target", now, |tx| {
                tx.execute(
                    sql::SET_BACKUP_TARGET,
                    params![
                        new.endpoint.to_string(),
                        new.region.as_str(),
                        new.bucket.as_str(),
                        new.prefix.as_str(),
                        new.access_key.as_str(),
                        sealed,
                        key_id,
                        now
                    ],
                )?;
                let text = format!("{} {}", new.endpoint, new.bucket);
                Ok(((), text))
            })
        })
        .await
    }

    /// The storage backups go to, if one is set.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] for a row that does not decode, and the errors
    /// of reading.
    pub async fn backup_target(&self) -> Result<Option<BackupTarget>, DbError> {
        self.read(configured).await
    }

    /// The secret key of the storage, opened.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] when no storage is set, [`DbError::Corrupt`],
    /// [`DbError::Crypto`] and the errors of reading.
    pub async fn backup_secret(&self, keyring: &Keyring) -> Result<SecretString, DbError> {
        let (_, sealed) = self.read(sealed_secret).await?.ok_or(DbError::NotFound {
            what: "backup storage",
        })?;
        Ok(keyring.open_backup_secret(&sealed)?)
    }

    /// Forgets the storage (audit `backup.target-remove`). The schedules
    /// stay and fail until a storage is set again.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] when none is set, and the errors of writing.
    pub async fn remove_backup_target(&self, actor: &Actor) -> Result<(), DbError> {
        let (actor, now) = (actor.clone(), now_unix_ms());
        self.write(move |conn| {
            change(conn, &actor, "backup.target-remove", now, |tx| {
                let found = configured(tx)?.ok_or(DbError::NotFound {
                    what: "backup storage",
                })?;
                tx.execute(sql::DELETE_BACKUP_TARGET, [])?;
                Ok(((), found.bucket.to_string()))
            })
        })
        .await
    }

    /// The key that seals the secret of the storage, with a count of one.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] and the errors of reading.
    pub async fn backup_target_key_counts(&self) -> Result<Vec<(KeyId, u64)>, DbError> {
        let sealed = self.read(sealed_secret).await?;
        Ok(sealed.map(|(key_id, _)| (key_id, 1)).into_iter().collect())
    }

    /// The key of the secret of the storage, when it does not open it.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] and the errors of reading.
    pub async fn backup_target_keys_that_fail(
        &self,
        keyring: &Keyring,
    ) -> Result<Vec<KeyId>, DbError> {
        let sealed = self.read(sealed_secret).await?;
        Ok(sealed
            .filter(|(_, sealed)| keyring.open_backup_secret(sealed).is_err())
            .map(|(key_id, _)| key_id)
            .into_iter()
            .collect())
    }

    /// Seals the secret of the storage with the active key if another one
    /// sealed it (audit `backup.rekey`).
    ///
    /// # Errors
    ///
    /// [`DbError::Crypto`] when it cannot be sealed again, and the errors of
    /// reading and writing.
    pub async fn rekey_backup_target(&self, keyring: &Keyring) -> Result<Rekeyed, DbError> {
        let done = |resealed, unopened| Rekeyed {
            resealed,
            unopened,
            complete: true,
        };
        let Some((key_id, sealed)) = self.read(sealed_secret).await? else {
            return Ok(done(0, 0));
        };
        if key_id == keyring.active() {
            return Ok(done(0, 0));
        }
        let Ok(secret) = keyring.open_backup_secret(&sealed) else {
            return Ok(done(0, 1));
        };
        let resealed = keyring.seal_backup_secret(&secret)?;
        let active = keyring.active().get();
        let now = now_unix_ms();
        let changed = self
            .write(move |conn| {
                let actor = Actor::new("rakitrad", "key-rotation")?;
                change(conn, &actor, "backup.rekey", now, |tx| {
                    // Only the value that was read: a newer one stays.
                    let changed =
                        tx.execute(sql::REKEY_BACKUP_TARGET, params![resealed, active, sealed])?;
                    Ok((changed, "backup storage".to_owned()))
                })
            })
            .await?;
        Ok(done(changed, 0))
    }

    /// Sets or, with `None`, removes the schedule of `subject` (audit
    /// `backup.schedule`).
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown database, [`DbError::Invalid`]
    /// for an interval or a number to keep out of range, and the errors of
    /// writing.
    pub async fn set_backup_schedule(
        &self,
        actor: &Actor,
        subject: BackupSubject,
        schedule: Option<BackupSchedule>,
    ) -> Result<(), DbError> {
        if let Some(schedule) = schedule
            && !(BACKUP_INTERVAL_HOURS.contains(&schedule.interval_hours)
                && BACKUP_KEEP.contains(&schedule.keep))
        {
            return Err(DbError::Invalid {
                what: "backup schedule",
                rule: "every 1 to 720 hours, keeping 1 to 365 backups",
            });
        }
        let (actor, now) = (actor.clone(), now_unix_ms());
        self.write(move |conn| {
            change(conn, &actor, "backup.schedule", now, |tx| {
                let (name, _) = named(tx, subject)?;
                let key = subject.key();
                match schedule {
                    Some(schedule) => tx.execute(
                        sql::SET_BACKUP_SCHEDULE,
                        params![key, schedule.interval_hours, schedule.keep],
                    )?,
                    None => tx.execute(sql::DELETE_BACKUP_SCHEDULE, [&key])?,
                };
                let text = match schedule {
                    Some(schedule) => format!(
                        "{name} every {}h keep {}",
                        schedule.interval_hours, schedule.keep
                    ),
                    None => format!("{name} off"),
                };
                Ok(((), text))
            })
        })
        .await
    }

    /// The schedule of `subject`, if it has one.
    ///
    /// # Errors
    ///
    /// The errors of reading.
    pub async fn backup_schedule(
        &self,
        subject: BackupSubject,
    ) -> Result<Option<BackupSchedule>, DbError> {
        let key = subject.key();
        self.read(move |conn| {
            one(
                conn,
                sql::BACKUP_SCHEDULE,
                [key],
                |(interval_hours, keep): (u32, u32)| {
                    Ok(BackupSchedule {
                        interval_hours,
                        keep,
                    })
                },
            )
        })
        .await
    }

    /// The subjects whose next backup is due at `now`.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] and the errors of reading.
    pub async fn due_backups(&self, now: i64) -> Result<Vec<BackupSubject>, DbError> {
        self.read(move |conn| {
            rows(conn, sql::DUE_BACKUPS, [now], |(subject,): (String,)| {
                BackupSubject::parse(&subject)
            })
        })
        .await
    }

    /// Records that a backup of `subject` has started and gives its name in
    /// storage (audit `backup.start`).
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] when no storage is set or for an unknown
    /// database, [`DbError::InUse`] while one of the subject is running, and
    /// the errors of writing.
    pub async fn start_backup(
        &self,
        actor: &Actor,
        subject: BackupSubject,
    ) -> Result<Backup, DbError> {
        let (actor, now) = (actor.clone(), now_unix_ms());
        let id = BackupId::generate();
        self.write(move |conn| {
            change(conn, &actor, "backup.start", now, |tx| {
                let (name, engine) = named(tx, subject)?;
                let storage = configured(tx)?.ok_or(DbError::NotFound {
                    what: "backup storage",
                })?;
                let key = subject.key();
                let database = subject.database().map(|id| id.to_string());
                let running = DbError::InUse {
                    what: "backup",
                    by: "a backup that is running",
                };
                refuse_if(tx, sql::BACKUP_RUNNING, [&database], running)?;
                let prefix = storage.prefix.as_str();
                let slash = if prefix.is_empty() { "" } else { "/" };
                // Rakitra's own has a directory no database name can take.
                let directory = match subject {
                    BackupSubject::Database(_) => name.clone(),
                    BackupSubject::Rakitra => "_rakitra".to_owned(),
                };
                let object_key = format!("{prefix}{slash}{directory}/{id}.rkbk");
                tx.execute(
                    sql::INSERT_BACKUP,
                    params![
                        id.to_string(),
                        database,
                        name,
                        engine.map(DatabaseEngine::as_str),
                        object_key,
                        now
                    ],
                )?;
                tx.execute(sql::MARK_BACKUP_SCHEDULE, params![key, now])?;
                tx.execute(sql::PRUNE_FAILED_BACKUPS, params![database, KEPT_FAILURES])?;
                Ok((backup_of(tx, id)?, target(&name, &id)))
            })
        })
        .await
    }

    /// Records how the backup `id` ended: its size in storage, or why it
    /// failed (audit `backup.finish`).
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for a backup that is not running, and the
    /// errors of writing.
    pub async fn finish_backup(
        &self,
        actor: &Actor,
        id: BackupId,
        outcome: Result<u64, String>,
    ) -> Result<(), DbError> {
        let (actor, now) = (actor.clone(), now_unix_ms());
        self.write(move |conn| {
            change(conn, &actor, "backup.finish", now, |tx| {
                let found = backup_of(tx, id)?;
                let (state, size, error) = match outcome {
                    Ok(size) => (
                        BackupState::Stored,
                        Some(i64::try_from(size).unwrap_or(i64::MAX)),
                        None,
                    ),
                    Err(mut error) => {
                        error.truncate(error.floor_char_boundary(MAX_ERROR_LEN));
                        (BackupState::Failed, None, Some(error))
                    }
                };
                let changed = tx.execute(
                    sql::FINISH_BACKUP,
                    params![id.to_string(), state.as_str(), size, error, now],
                )?;
                if changed == 0 {
                    return Err(DbError::NotFound {
                        what: "running backup",
                    });
                }
                let text = format!("{} {}", target(&found.name, &id), state.as_str());
                Ok(((), text))
            })
        })
        .await
    }

    /// Marks every running backup failed: none survives a restart. Returns
    /// how many there were.
    ///
    /// # Errors
    ///
    /// The errors of writing.
    pub async fn fail_running_backups(&self) -> Result<usize, DbError> {
        let now = now_unix_ms();
        self.write(move |conn| Ok(conn.execute(sql::FAIL_RUNNING_BACKUPS, [now])?))
            .await
    }

    /// Records that the backup `backup` is being restored into the database
    /// `into` (audit `database.restore`), and returns the backup.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown database or a backup that is not
    /// stored, [`DbError::Invalid`] for a backup of another engine,
    /// [`DbError::InUse`] while a restore into the database is running, and
    /// the errors of writing.
    pub async fn start_restore(
        &self,
        actor: &Actor,
        into: DatabaseId,
        backup: BackupId,
    ) -> Result<Backup, DbError> {
        let (actor, now) = (actor.clone(), now_unix_ms());
        self.write(move |conn| {
            change(conn, &actor, "database.restore", now, |tx| {
                let (name, engine) = named(tx, BackupSubject::Database(into))?;
                let found = backup_of(tx, backup)?;
                if found.state != BackupState::Stored {
                    return Err(DbError::NotFound {
                        what: "stored backup",
                    });
                }
                if found.engine != engine {
                    return Err(DbError::Invalid {
                        what: "backup",
                        rule: "made by the engine of the database it is restored into",
                    });
                }
                let key = into.to_string();
                let running = DbError::InUse {
                    what: "database",
                    by: "a restore that is running",
                };
                refuse_if(tx, sql::RESTORE_RUNNING, [&key], running)?;
                tx.execute(sql::START_RESTORE, params![key, backup.to_string(), now])?;
                let text = format!("{} from {}", target(&name, &into), backup);
                Ok((found, text))
            })
        })
        .await
    }

    /// Records how the restore into the database `into` ended (audit
    /// `database.restored`).
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] when none is running, and the errors of writing.
    pub async fn finish_restore(
        &self,
        actor: &Actor,
        into: DatabaseId,
        outcome: Result<(), String>,
    ) -> Result<(), DbError> {
        let (actor, now) = (actor.clone(), now_unix_ms());
        self.write(move |conn| {
            change(conn, &actor, "database.restored", now, |tx| {
                let (name, _) = named(tx, BackupSubject::Database(into))?;
                let (state, error) = match outcome {
                    Ok(()) => (RestoreState::Done, None),
                    Err(mut error) => {
                        error.truncate(error.floor_char_boundary(MAX_ERROR_LEN));
                        (RestoreState::Failed, Some(error))
                    }
                };
                let changed = tx.execute(
                    sql::FINISH_RESTORE,
                    params![into.to_string(), state.as_str(), error, now],
                )?;
                if changed == 0 {
                    return Err(DbError::NotFound {
                        what: "running restore",
                    });
                }
                let text = format!("{} {}", target(&name, &into), state.as_str());
                Ok(((), text))
            })
        })
        .await
    }

    /// Marks every running restore failed: none survives a restart. Returns
    /// how many there were.
    ///
    /// # Errors
    ///
    /// The errors of writing.
    pub async fn fail_running_restores(&self) -> Result<usize, DbError> {
        let now = now_unix_ms();
        self.write(move |conn| Ok(conn.execute(sql::FAIL_RUNNING_RESTORES, [now])?))
            .await
    }

    /// The last restore into the database `id`, or `None`.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] and the errors of reading.
    pub async fn restore_of(&self, id: DatabaseId) -> Result<Option<Restore>, DbError> {
        let key = id.to_string();
        self.read(move |conn| one(conn, sql::RESTORE, [key], decode_restore))
            .await
    }

    /// The backup `id`, or `None`.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] and the errors of reading.
    pub async fn backup_record(&self, id: BackupId) -> Result<Option<Backup>, DbError> {
        let key = id.to_string();
        self.read(move |conn| one(conn, sql::BACKUP_RECORD, [key], decode))
            .await
    }

    /// The backups, newest first, at most a thousand.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] and the errors of reading.
    pub async fn backup_records(&self) -> Result<Vec<Backup>, DbError> {
        self.read(|conn| rows(conn, sql::BACKUP_RECORDS, [MAX_LISTED], decode))
            .await
    }

    /// The backups of `subject`, newest first, at most a thousand.
    ///
    /// # Errors
    ///
    /// As [`Database::backup_records`].
    pub async fn backups_of(&self, subject: BackupSubject) -> Result<Vec<Backup>, DbError> {
        let database = subject.database().map(|id| id.to_string());
        self.read(move |conn| {
            rows(
                conn,
                sql::DATABASE_BACKUP_RECORDS,
                params![database, MAX_LISTED],
                decode,
            )
        })
        .await
    }

    /// The stored backups of `subject` beyond the newest `keep`.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] and the errors of reading.
    pub async fn expired_backups(
        &self,
        subject: BackupSubject,
        keep: u32,
    ) -> Result<Vec<Backup>, DbError> {
        let database = subject.database().map(|id| id.to_string());
        self.read(move |conn| rows(conn, sql::EXPIRED_BACKUPS, params![database, keep], decode))
            .await
    }

    /// Removes the record of the backup `id` (audit `backup.delete`). What
    /// is in storage has to be gone first.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown backup, [`DbError::InUse`] for a
    /// running one, and the errors of writing.
    pub async fn delete_backup_record(&self, actor: &Actor, id: BackupId) -> Result<(), DbError> {
        let (actor, now) = (actor.clone(), now_unix_ms());
        self.write(move |conn| {
            change(conn, &actor, "backup.delete", now, |tx| {
                let found = backup_of(tx, id)?;
                if found.state == BackupState::Running {
                    return Err(DbError::InUse {
                        what: "backup",
                        by: "its own upload",
                    });
                }
                tx.execute(sql::DELETE_BACKUP_RECORD, [id.to_string()])?;
                Ok(((), target(&found.name, &id)))
            })
        })
        .await
    }
}

fn backup_of(conn: &Connection, id: BackupId) -> Result<Backup, DbError> {
    find(conn, sql::BACKUP_RECORD, [id.to_string()], decode, "backup")
}

/// The name and engine of `subject`.
fn named(
    conn: &Connection,
    subject: BackupSubject,
) -> Result<(String, Option<DatabaseEngine>), DbError> {
    match subject {
        BackupSubject::Rakitra => Ok((OWN.to_owned(), None)),
        BackupSubject::Database(id) => {
            let (name, engine) = find(
                conn,
                sql::DATABASE_NAME_AND_ENGINE,
                [id.to_string()],
                |row: (String, String)| Ok(row),
                "database",
            )?;
            Ok((name, Some(parse(&engine, "database engine")?)))
        }
    }
}
