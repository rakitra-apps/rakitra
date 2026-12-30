//! Dumps of managed databases (ADR 0063), made with each engine's own tool.
//!
//! The tool's output goes to a file in a directory only root writes, which
//! `rakitrad` reads through its group. What runs is fixed per engine; a
//! request names the database, its engine and where it runs, nothing else.

use std::fs::{DirBuilder, OpenOptions, Permissions};
use std::io::ErrorKind;
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _, PermissionsExt as _, fchown};
use std::path::{Path, PathBuf};

use rakitra_core::{DatabaseEngine, DatabaseName, DatabaseRuntime};
use rakitra_ipc::helper::{DUMP_TIME_LIMIT, HelperFailure, database_dump_file};

use crate::containers::{self, Places};
use crate::databases::{
    INNER_NAME, container_name, identity, native_name, require_postgres, require_systemd,
};
use crate::runner::{Runner, SYSTEMD_RUN, SystemCommand};
use crate::system::{Failure, System, blocking, remove_if_present, user_name};
use crate::users;

/// The memory of the `podman` that hands the output over and of the tool it
/// runs, which stay in the cgroup of their own unit.
const EXEC_MEMORY: u64 = 256 << 20;

/// The mode of the directory: root writes, `rakitrad`'s group reads.
const DIR_MODE: u32 = 0o750;

/// The mode of a dump: the same.
const FILE_MODE: u32 = 0o640;

/// What runs in the container of an engine. The scripts are fixed; the
/// passwords are read from the container's own environment, and none is an
/// argument of the tool.
fn container_dump(engine: DatabaseEngine) -> Vec<String> {
    let words: Vec<String> = match engine {
        DatabaseEngine::Postgres => ["pg_dump", "-U", INNER_NAME, "-Fc", INNER_NAME]
            .map(str::to_owned)
            .to_vec(),
        DatabaseEngine::Mariadb => vec![
            "sh".to_owned(),
            "-c".to_owned(),
            format!(
                "MYSQL_PWD=\"$MARIADB_PASSWORD\" exec mariadb-dump --user={INNER_NAME} \
                 --single-transaction --routines --triggers {INNER_NAME}"
            ),
        ],
        DatabaseEngine::Valkey => vec![
            "sh".to_owned(),
            "-c".to_owned(),
            // Through a file: `valkey-cli --rdb -` writes its progress
            // messages into the dump.
            "set -e\n\
             trap 'rm -f /data/backup.rdb' EXIT\n\
             REDISCLI_AUTH=\"$RAKITRA_DB_PASSWORD\" valkey-cli --rdb /data/backup.rdb >&2\n\
             cat /data/backup.rdb"
                .to_owned(),
        ],
        DatabaseEngine::Mongodb => vec![
            "sh".to_owned(),
            "-c".to_owned(),
            format!(
                "umask 077 && printf 'password: \"%s\"\\n' \"$MONGO_INITDB_ROOT_PASSWORD\" \
                 > /tmp/dump.yaml && exec mongodump --config=/tmp/dump.yaml \
                 --username={INNER_NAME} --authenticationDatabase=admin --archive --gzip"
            ),
        ],
    };
    words
}

/// Makes the directory, if need be, and an empty dump file in it.
fn prepare(dir: &Path, path: &Path, group: u32) -> Result<(), Failure> {
    match DirBuilder::new().mode(DIR_MODE).create(dir) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
        Err(error) => return Err(Failure::io_with("creating", dir)(error)),
    }
    let handle = std::fs::File::open(dir).map_err(Failure::io_with("opening", dir))?;
    fchown(&handle, None, Some(group)).map_err(Failure::io_with("changing the group of", dir))?;
    handle
        .set_permissions(Permissions::from_mode(DIR_MODE))
        .map_err(Failure::io_with("setting the mode of", dir))?;
    remove_if_present(path)?;
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(FILE_MODE)
        .open(path)
        .map_err(Failure::io_with("creating", path))?;
    fchown(&file, None, Some(group)).map_err(Failure::io_with("changing the group of", path))?;
    // The umask may have taken the group's bit.
    file.set_permissions(Permissions::from_mode(FILE_MODE))
        .map_err(Failure::io_with("setting the mode of", path))
}

fn dump_path<R>(system: &System<R>, name: &DatabaseName) -> PathBuf {
    system.paths.dumps.join(database_dump_file(name))
}

/// Dumps the database `name`; nothing is left when it fails.
pub(crate) async fn dump<R: Runner>(
    system: &System<R>,
    name: &DatabaseName,
    engine: DatabaseEngine,
    runtime: DatabaseRuntime,
) -> Result<(), Failure> {
    require_systemd(system)?;
    let identity = identity(name)?;
    let path = dump_path(system, name);
    let command = match runtime {
        DatabaseRuntime::Native => {
            if engine != DatabaseEngine::Postgres {
                return Err(Failure::new(
                    HelperFailure::NotInstalled,
                    format!("{engine} runs in a container only"),
                ));
            }
            require_postgres(system)?;
            native_command(system, name, &path)
        }
        DatabaseRuntime::Container => {
            users::require_ours(system, &identity).await?;
            containers::require_podman(system)?;
            let version = containers::systemd_version(system).await?;
            let mut args = vec!["exec".to_owned(), container_name(name)];
            args.extend(container_dump(engine));
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            containers::transient_to(
                &user_name(&identity),
                &Places::of(system, &identity),
                version,
                &crate::build::unit_name(&identity),
                &args,
                (EXEC_MEMORY, DUMP_TIME_LIMIT),
                Some(containers::Redirect::Output(&path)),
            )
        }
    };
    let (dir, file, group) = (
        system.paths.dumps.clone(),
        path.clone(),
        system.rakitrad.gid,
    );
    blocking(move || prepare(&dir, &file, group)).await?;
    let outcome = system.runner.run(&command).await;
    match outcome {
        Ok(()) => Ok(()),
        Err(error) => {
            remove(system, name).await?;
            Err(Failure::run("dumping the database", &error))
        }
    }
}

/// `pg_dump` as the `postgres` user, over its local socket.
fn native_command<R>(system: &System<R>, name: &DatabaseName, path: &Path) -> SystemCommand {
    let pg_dump = system.paths.psql.with_file_name("pg_dump");
    let limit = DUMP_TIME_LIMIT.as_secs();
    let words = [
        "--quiet".to_owned(),
        "--wait".to_owned(),
        "--collect".to_owned(),
        "--no-ask-password".to_owned(),
        "--service-type=exec".to_owned(),
        "--property=User=postgres".to_owned(),
        "--property=PrivateNetwork=yes".to_owned(),
        "--property=ProtectSystem=strict".to_owned(),
        format!("--property=RuntimeMaxSec={limit}"),
        format!("--property=StandardOutput=file:{}", path.display()),
        // Not into the dump, where standard error goes unless told otherwise.
        "--property=StandardError=journal".to_owned(),
        "--".to_owned(),
        pg_dump.display().to_string(),
        "--format=custom".to_owned(),
        "--no-password".to_owned(),
        native_name(name),
    ];
    SystemCommand::new(SYSTEMD_RUN, words).with_timeout(DUMP_TIME_LIMIT)
}

/// Removes the dump of `name`, if there is one.
pub(crate) async fn remove<R: Runner>(
    system: &System<R>,
    name: &DatabaseName,
) -> Result<(), Failure> {
    let path = dump_path(system, name);
    blocking(move || remove_if_present(&path)).await
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::os::unix::fs::MetadataExt as _;

    use super::*;

    #[test]
    fn a_native_dump_keeps_messages_out_of_the_file() {
        let system = crate::system::tests::Fixture::new().system;
        let name: DatabaseName = "shop".parse().unwrap();

        let command = native_command(&system, &name, Path::new("/srv/x.dump"));

        let words: Vec<_> = command
            .args
            .iter()
            .map(|arg| arg.to_string_lossy())
            .collect();
        let words = words.join(" ");
        assert!(words.contains("--property=StandardOutput=file:/srv/x.dump"));
        assert!(words.contains("--property=StandardError=journal"));
    }

    #[test]
    fn no_dump_command_holds_a_password_or_a_name_from_a_request() {
        for engine in DatabaseEngine::ALL {
            let words = container_dump(engine).join(" ");

            assert!(!words.contains("--password="), "{engine}: {words}");
            assert!(!words.contains("main"), "{engine}: {words}");
        }
    }

    #[test]
    fn a_valkey_dump_holds_nothing_but_the_file_the_tool_wrote() {
        let words = container_dump(DatabaseEngine::Valkey).join(" ");

        assert!(words.contains("--rdb /data/backup.rdb >&2\n"), "{words}");
        assert!(words.ends_with("cat /data/backup.rdb"), "{words}");
    }

    #[test]
    fn a_dump_file_is_made_anew_and_read_by_the_group_only() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("dumps");
        let path = dir.join("main.dump");
        let group = std::fs::metadata(temp.path()).unwrap().gid();
        std::fs::create_dir(&dir).unwrap();
        // A link left in its place is removed, not written through.
        let elsewhere = temp.path().join("elsewhere");
        std::os::unix::fs::symlink(&elsewhere, &path).unwrap();

        prepare(&dir, &path, group).unwrap();

        let made = path.symlink_metadata().unwrap();
        assert!(made.is_file());
        assert_eq!(made.mode() & 0o7777, FILE_MODE);
        assert_eq!(std::fs::metadata(&dir).unwrap().mode() & 0o7777, DIR_MODE);
        assert!(!elsewhere.exists());
    }
}
