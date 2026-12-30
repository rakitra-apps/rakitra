//! Backups (ADR 0063): the dump, its sealing, the upload, what is kept, and
//! the schedules. What is stored about them is in `rakitra-db`; the API asks
//! for the permit before it calls anything here.

use std::fs::{DirBuilder, File};
use std::io::ErrorKind;
use std::os::unix::fs::DirBuilderExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, anyhow, bail};
use clap::{Arg, ArgMatches, Command, value_parser};
use rakitra_crypto::Keyring;
use rakitra_db::{Actor, Backup, BackupSubject, Database, DbError, ManagedDatabase};
use rakitra_ipc::helper::{
    DATABASE_DUMPS_DIR, HelperRequest, database_dump_file, database_restore_file,
};
use rakitra_runtime::HelperClient;
use tokio::sync::Semaphore;
use tracing::{info, warn};

use crate::databases::{Busy, DatabaseHost};
use crate::keys::{self, KeyDir};
use crate::socket;

pub(crate) mod file;
pub(crate) mod s3;
mod sigv4;

use s3::{S3, S3Error};

/// How often the schedules are looked at.
const SCHEDULE_PACE: Duration = Duration::from_secs(60);

/// `rakitrad open-backup`: opens a downloaded backup with a copy of the
/// master key, without a running server. It is how Rakitra's own database
/// comes back ([ADR 0063](../../../docs/adr/0063-backups.md)).
pub(crate) fn open_command() -> Command {
    let path = |name: &'static str, help: &'static str| {
        Arg::new(name)
            .required(true)
            .value_parser(value_parser!(PathBuf))
            .help(help)
    };
    Command::new("rakitrad open-backup")
        .about("Open a backup file with a copy of the master key")
        .arg(
            Arg::new("key-dir")
                .long("key-dir")
                .value_name("DIR")
                .required(true)
                .help("directory of master-<id>.key files: absolute, without . or ..")
                .value_parser(|text: &str| KeyDir::given(Path::new(text))),
        )
        .arg(path("file", "the backup, as downloaded from the storage").value_name("FILE"))
        .arg(path("output", "the new file to write, mode 0600").value_name("OUTPUT"))
}

/// Runs `rakitrad open-backup` with what [`open_command`] read.
pub(crate) fn open_backup(matches: &ArgMatches) -> anyhow::Result<()> {
    let key_dir = matches
        .get_one::<KeyDir>("key-dir")
        .context("no key directory")?;
    let file_at = |name: &str| {
        matches
            .get_one::<PathBuf>(name)
            .with_context(|| format!("no {name}"))
    };
    let keyring = keys::load(key_dir, socket::own_uid()?)?;
    file::open(&keyring, file_at("file")?, file_at("output")?)
}

/// What backups work with.
#[derive(Clone)]
pub(crate) struct Backups {
    pub(crate) database: Database,
    pub(crate) keyring: Arc<Keyring>,
    pub(crate) helper: HelperClient,
    pub(crate) databases: DatabaseHost,
    pub(crate) spool: Spool,
}

/// Where backups are put together, and whose turn it is.
#[derive(Debug, Clone)]
pub(crate) struct Spool {
    /// `rakitrad`'s own directory, mode `0700`; `None` when there is none,
    /// and then no backup can be made.
    dir: Option<Arc<Path>>,
    /// Where the helper leaves dumps.
    dumps: Arc<Path>,
    /// One backup or restore at a time: each takes disk and memory.
    turn: Arc<Semaphore>,
}

impl Default for Spool {
    fn default() -> Self {
        Self {
            dir: None,
            dumps: Path::new(DATABASE_DUMPS_DIR).into(),
            turn: Arc::new(Semaphore::new(1)),
        }
    }
}

impl Spool {
    /// An empty directory under `data_dir`: what a stop left is removed.
    pub(crate) fn installed(data_dir: &Path) -> anyhow::Result<Self> {
        let dir = data_dir.join("backup-spool");
        match std::fs::remove_dir_all(&dir) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("emptying {}", dir.display()));
            }
        }
        DirBuilder::new()
            .mode(0o700)
            .create(&dir)
            .with_context(|| format!("creating {}", dir.display()))?;
        Ok(Self {
            dir: Some(dir.into()),
            ..Self::default()
        })
    }

    /// No turn is given from now on, as when the server is stopping.
    #[cfg(test)]
    pub(crate) fn close(&self) {
        self.turn.close();
    }

    /// Backups put together in `dir` from the dumps left in `dumps`.
    #[cfg(test)]
    pub(crate) fn at(dir: &Path, dumps: &Path) -> Self {
        Self {
            dir: Some(dir.into()),
            dumps: dumps.into(),
            ..Self::default()
        }
    }

    /// Whether backups can be made here.
    pub(crate) const fn can_back_up(&self) -> bool {
        self.dir.is_some()
    }
}

/// A file of the spool, removed when dropped.
struct Spooled(PathBuf);

impl Drop for Spooled {
    fn drop(&mut self) {
        match std::fs::remove_file(&self.0) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => warn!(
                path = %self.0.display(),
                %error,
                "removing a file of a backup failed; the next start removes it"
            ),
        }
    }
}

/// The actor of what `rakitrad` does by itself.
fn actor(label: &str) -> Result<Actor, DbError> {
    Actor::new("rakitrad", label)
}

impl Backups {
    /// The storage as it is set now.
    pub(crate) async fn storage(&self) -> anyhow::Result<S3> {
        let target = self
            .database
            .backup_target()
            .await?
            .context("no backup storage is set")?;
        let secret = self.database.backup_secret(&self.keyring).await?;
        Ok(S3::new(target, secret)?)
    }

    /// Makes the backup of `record`, which [`Database::start_backup`]
    /// started, records how it went and removes what the schedule no longer
    /// keeps.
    pub(crate) async fn carry_out(&self, record: Backup) {
        let subject = record
            .database_id
            .map_or(BackupSubject::Rakitra, BackupSubject::Database);
        let outcome = match self.spool.turn.acquire().await {
            Ok(_turn) => self.make(&record).await,
            Err(_) => Err(anyhow!("backups have stopped")),
        };
        let outcome = outcome.map_err(|error| format!("{error:#}"));
        match &outcome {
            Ok(size) => info!(backup = %record.id, name = %record.name, size, "backup stored"),
            Err(error) => {
                warn!(backup = %record.id, name = %record.name, error, "a backup failed");
            }
        }
        let stored = outcome.is_ok();
        let recorded = async {
            self.database
                .finish_backup(&actor("backup")?, record.id, outcome)
                .await
        };
        if let Err(cause) = recorded.await {
            warn!(backup = %record.id, error = %cause, "recording a backup failed");
            return;
        }
        if stored && let Err(error) = self.expire(subject).await {
            warn!(
                error = format!("{error:#}"),
                "removing old backups failed; the next backup tries again"
            );
        }
    }

    /// Dumps, seals and uploads; returns the size in storage.
    async fn make(&self, record: &Backup) -> anyhow::Result<u64> {
        let dir = self
            .spool
            .dir
            .as_deref()
            .context("no place to put a backup together")?;
        let storage = self.storage().await?;
        let sealed = Spooled(dir.join(format!("{}.rkbk", record.id)));
        let (size, hash) = if let Some(id) = record.database_id {
            let found = self
                .database
                .managed_database(id)
                .await?
                .context("the database was deleted")?;
            if !found.ready {
                bail!("the database never started");
            }
            let _held = self
                .databases
                .hold(id)
                .context("the server is working on the database")?;
            let name = found.name.clone();
            self.helper
                .carry_out(HelperRequest::DumpDatabase {
                    name: name.clone(),
                    engine: found.engine,
                    runtime: found.runtime,
                })
                .await?;
            let dump = self.spool.dumps.join(database_dump_file(&name));
            let outcome = self.seal(&dump, &sealed.0).await;
            self.helper
                .carry_out(HelperRequest::RemoveDatabaseDump { name })
                .await?;
            outcome?
        } else {
            let copy = Spooled(dir.join(format!("{}.db", record.id)));
            self.database.backup(&copy.0).await?;
            self.seal(&copy.0, &sealed.0).await?
        };
        let file = File::open(&sealed.0).context("opening the sealed backup")?;
        storage
            .put(&record.object_key, file, size, &hash)
            .await
            .context("uploading the backup")?;
        Ok(size)
    }

    async fn seal(&self, from: &Path, to: &Path) -> anyhow::Result<(u64, String)> {
        let keyring = Arc::clone(&self.keyring);
        let (from, to) = (from.to_owned(), to.to_owned());
        tokio::task::spawn_blocking(move || file::seal(&keyring, &from, &to))
            .await
            .context("sealing the backup")?
    }

    /// Puts what `record` holds in place of what `into` holds, and records
    /// how it went. [`Database::start_restore`] has to have started it, and
    /// `held` keeps the database from anything else meanwhile.
    pub(crate) async fn restore(self, into: ManagedDatabase, record: Backup, held: Busy) {
        let outcome = match self.spool.turn.acquire().await {
            Ok(_turn) => self.apply(&into, &record).await,
            Err(_) => Err(anyhow!("backups have stopped")),
        };
        drop(held);
        let outcome = outcome.map_err(|error| format!("{error:#}"));
        match &outcome {
            Ok(()) => info!(backup = %record.id, name = %into.name, "database restored"),
            Err(error) => {
                warn!(backup = %record.id, name = %into.name, error, "a restore failed");
            }
        }
        let recorded = async {
            self.database
                .finish_restore(&actor("restore")?, into.id, outcome)
                .await
        };
        if let Err(cause) = recorded.await {
            warn!(name = %into.name, error = %cause, "recording a restore failed");
        }
    }

    /// Downloads, opens and hands the dump to the helper.
    async fn apply(&self, into: &ManagedDatabase, record: &Backup) -> anyhow::Result<()> {
        let dir = self
            .spool
            .dir
            .as_deref()
            .context("no place to put a restore together")?;
        let storage = self.storage().await?;
        let sealed = Spooled(dir.join(format!("{}.restore.rkbk", record.id)));
        storage
            .get(&record.object_key, &sealed.0)
            .await
            .context("downloading the backup")?;
        let staged = Spooled(dir.join(database_restore_file(&into.name)));
        let keyring = Arc::clone(&self.keyring);
        let (from, to) = (sealed.0.clone(), staged.0.clone());
        // Every chunk is authenticated, and the last one marks the end, so
        // nothing changed or cut short reaches the database.
        tokio::task::spawn_blocking(move || file::open(&keyring, &from, &to))
            .await
            .context("opening the backup")??;
        self.helper
            .carry_out(HelperRequest::RestoreDatabase {
                name: into.name.clone(),
                engine: into.engine,
                runtime: into.runtime,
            })
            .await?;
        Ok(())
    }

    /// Removes, from storage first, the backups of `subject` its schedule no
    /// longer keeps.
    async fn expire(&self, subject: BackupSubject) -> anyhow::Result<()> {
        let Some(schedule) = self.database.backup_schedule(subject).await? else {
            return Ok(());
        };
        let expired = self
            .database
            .expired_backups(subject, schedule.keep)
            .await?;
        if expired.is_empty() {
            return Ok(());
        }
        let storage = self.storage().await?;
        for record in expired {
            self.remove(&storage, &record, &actor("backup-retention")?)
                .await?;
        }
        Ok(())
    }

    /// Removes a backup from storage and then its record.
    pub(crate) async fn remove(
        &self,
        storage: &S3,
        record: &Backup,
        actor: &Actor,
    ) -> anyhow::Result<()> {
        match storage.delete(&record.object_key).await {
            Ok(()) => {}
            // A backup that failed may never have reached the storage.
            Err(S3Error::Status(_)) if record.size_bytes.is_none() => {}
            Err(error) => return Err(error).context("removing a backup from storage"),
        }
        self.database.delete_backup_record(actor, record.id).await?;
        Ok(())
    }

    /// Makes every backup that is due, one after the other.
    pub(crate) async fn run_due(&self, now_ms: i64) -> anyhow::Result<()> {
        // Without a storage nothing can be made: the schedules wait.
        if self.database.backup_target().await?.is_none() {
            return Ok(());
        }
        for subject in self.database.due_backups(now_ms).await? {
            match self
                .database
                .start_backup(&actor("backup-schedule")?, subject)
                .await
            {
                Ok(record) => self.carry_out(record).await,
                // One asked for by hand is running: the next look tries.
                Err(DbError::InUse { .. }) => {}
                Err(cause) => warn!(error = %cause, "starting a scheduled backup failed"),
            }
        }
        Ok(())
    }

    /// Follows the schedules until the task is stopped. Backups a stop cut
    /// short are failed first.
    pub(crate) async fn keep(self, clock: rakitra_db::Clock) {
        match self.database.fail_running_backups().await {
            Ok(0) => {}
            Ok(count) => warn!(count, "backups a stop cut short are marked failed"),
            Err(cause) => warn!(error = %cause, "failing interrupted backups failed"),
        }
        match self.database.fail_running_restores().await {
            Ok(0) => {}
            Ok(count) => warn!(count, "restores a stop cut short are marked failed"),
            Err(cause) => warn!(error = %cause, "failing interrupted restores failed"),
        }
        loop {
            tokio::time::sleep(SCHEDULE_PACE).await;
            if let Err(error) = self.run_due((*clock)()).await {
                warn!(
                    error = format!("{error:#}"),
                    "following backup schedules failed"
                );
            }
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::ffi::OsString;

    use super::*;
    use crate::keys::tests::key_dir;

    fn run(keys: &Path, file: &Path, output: &Path) -> anyhow::Result<()> {
        let args: [OsString; 5] = [
            "open-backup".into(),
            "--key-dir".into(),
            keys.into(),
            file.into(),
            output.into(),
        ];
        open_backup(&open_command().try_get_matches_from(args)?)
    }

    /// Key directories are refused below one that others may change, which a
    /// temporary directory is under a umask of 002.
    fn owner_only(dir: &std::path::Path) {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    }

    #[test]
    fn a_backup_opens_offline_with_a_copy_of_its_key_only() {
        rakitra_testkit::log::init();
        let dir = tempfile::tempdir().unwrap();
        owner_only(dir.path());
        let keys = key_dir(dir.path(), &[1]);
        let owner = socket::own_uid().unwrap();
        let keyring = keys::load(&KeyDir::given(&keys).unwrap(), owner).unwrap();
        let plain = dir.path().join("plain");
        let sealed = dir.path().join("sealed.rkbk");
        std::fs::write(&plain, b"rows").unwrap();
        file::seal(&keyring, &plain, &sealed).unwrap();

        let opened = dir.path().join("opened");
        run(&keys, &sealed, &opened).unwrap();
        assert_eq!(std::fs::read(&opened).unwrap(), b"rows");

        // An existing file is never overwritten.
        std::fs::write(&opened, b"kept").unwrap();
        assert!(run(&keys, &sealed, &opened).is_err());
        assert_eq!(std::fs::read(&opened).unwrap(), b"kept");

        let other = tempfile::tempdir().unwrap();
        owner_only(other.path());
        let wrong = key_dir(other.path(), &[2]);
        let refused = other.path().join("refused");
        assert!(run(&wrong, &sealed, &refused).is_err());
        assert!(!refused.exists());
    }

    #[test]
    fn a_spool_that_cannot_be_emptied_or_tidied_says_so() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("backup-spool"), b"a file").unwrap();
        let error = Spool::installed(dir.path()).unwrap_err();
        assert!(format!("{error:#}").starts_with("emptying "), "{error:#}");

        let held = dir.path().join("held");
        std::fs::create_dir(&held).unwrap();
        let log = rakitra_testkit::log::capture();
        drop(Spooled(held));
        assert!(log.text().contains("removing a file of a backup failed"));
    }
}
