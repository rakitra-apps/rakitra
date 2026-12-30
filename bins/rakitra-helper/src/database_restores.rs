//! Restores of managed databases (ADR 0063), with each engine's own tool.
//!
//! `rakitrad` stages the decrypted dump in its own directory. It is copied
//! into a directory only root writes before anything reads it, so what runs
//! cannot be pointed at another file. A dump is what the database's own user
//! wrote, so it is never run with more rights than that database has: in its
//! container, or in the distribution's `PostgreSQL` as its own role.

use std::fs::{DirBuilder, File, OpenOptions};
use std::io::{ErrorKind, Read as _};
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};

use rakitra_core::{AppName, DatabaseEngine, DatabaseName, DatabaseRuntime, PASSWORD_VARIABLE};
use rakitra_ipc::helper::{DUMP_TIME_LIMIT, HelperFailure, ServiceAction, database_restore_file};
use zeroize::Zeroizing;

use crate::containers::{self, Places, Redirect};
use crate::databases::{
    INNER_NAME, container_name, identity, native_name, psql, read_password, require_postgres,
    require_systemd, service,
};
use crate::runner::{Runner, SYSTEMD_RUN, SystemCommand};
use crate::system::{Failure, System, blocking, remove_if_present, user_name, write_atomic};
use crate::users;

/// The memory of the `podman` that hands the dump over; the tool itself runs
/// within the database's own limit.
const EXEC_MEMORY: u64 = 256 << 20;

/// The largest dump that is restored: the largest that is uploaded.
const MAX_DUMP_LEN: u64 = 5 << 30;

/// Where `rakitrad` stages the dump, next to its env staging directory.
const SPOOL_DIR: &str = "backup-spool";

/// What runs in the container of an engine, reading the dump on its standard
/// input. The scripts are fixed; the passwords are read from the container's
/// own environment. `dump_len` is the length of the dump: a `podman exec`
/// that is killed ends the input early, and Valkey cannot tell by itself.
fn restore_script(engine: DatabaseEngine, dump_len: u64) -> String {
    match engine {
        // Into a new database, which takes the old one's place only when
        // the whole dump is in it.
        DatabaseEngine::Postgres => {
            let new = format!("{INNER_NAME}_restore");
            let psql = format!("psql -q -U {INNER_NAME} -d postgres -v ON_ERROR_STOP=1");
            format!(
                "set -e\n\
                 {psql} -c 'DROP DATABASE IF EXISTS {new} WITH (FORCE)' -c 'CREATE DATABASE {new}'\n\
                 pg_restore -U {INNER_NAME} -d {new} --no-owner --exit-on-error\n\
                 {psql} -c 'DROP DATABASE {INNER_NAME} WITH (FORCE)' \
                 -c 'ALTER DATABASE {new} RENAME TO {INNER_NAME}'"
            )
        }
        DatabaseEngine::Mariadb => format!(
            "set -e\n\
             export MYSQL_PWD=\"$MARIADB_PASSWORD\"\n\
             mariadb --user={INNER_NAME} \
             -e 'DROP DATABASE IF EXISTS {INNER_NAME}; CREATE DATABASE {INNER_NAME}'\n\
             exec mariadb --user={INNER_NAME} {INNER_NAME}"
        ),
        // A file the server could not load does not replace the data.
        // With no save points the server writes nothing when it stops, so
        // the restart that follows loads this file. A restore that fails
        // gets no restart, so it puts the save points back itself.
        DatabaseEngine::Valkey => format!(
            "set -e\n\
             umask 022\n\
             export REDISCLI_AUTH=\"${PASSWORD_VARIABLE}\"\n\
             trap 'rm -f /data/dump.rdb.new; valkey-cli CONFIG SET save \"60 1\" >/dev/null' EXIT\n\
             trap 'exit 1' HUP INT TERM\n\
             valkey-cli CONFIG SET save '' >/dev/null\n\
             cat > /data/dump.rdb.new\n\
             [ \"$(wc -c < /data/dump.rdb.new)\" -eq {dump_len} ]\n\
             valkey-check-rdb /data/dump.rdb.new >&2\n\
             mv /data/dump.rdb.new /data/dump.rdb\n\
             trap - EXIT"
        ),
        DatabaseEngine::Mongodb => format!(
            "set -e\n\
             umask 077\n\
             mongosh --quiet admin --eval \
             'db.auth(\"{INNER_NAME}\", process.env.MONGO_INITDB_ROOT_PASSWORD); \
             db.adminCommand(\"listDatabases\").databases\
             .filter(d => ![\"admin\", \"config\", \"local\"].includes(d.name))\
             .forEach(d => db.getSiblingDB(d.name).dropDatabase())' </dev/null >/dev/null\n\
             printf 'password: \"%s\"\\n' \"$MONGO_INITDB_ROOT_PASSWORD\" > /tmp/restore.yaml\n\
             exec mongorestore --config=/tmp/restore.yaml --username={INNER_NAME} \
             --authenticationDatabase=admin --archive --gzip --drop \
             --nsExclude='admin.*' --nsExclude='config.*'"
        ),
    }
}

/// Where `rakitrad` staged the dump of `name`.
fn staged_path<R>(system: &System<R>, name: &DatabaseName) -> PathBuf {
    system
        .paths
        .env_staging
        .with_file_name(SPOOL_DIR)
        .join(database_restore_file(name))
}

/// Copies the staged dump into the root-owned `target`, readable by root
/// alone. A link, a file of someone else or one with a second name is
/// refused.
fn take_staged(staged: &Path, dir: &Path, target: &Path, owner: u32) -> Result<(), Failure> {
    let refused = |what: &str| {
        Failure::new(
            HelperFailure::StagingRefused,
            format!("{} {what}", staged.display()),
        )
    };
    let source: File = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(staged)
        .map_err(Failure::io_with("opening", staged))?;
    let metadata = source
        .metadata()
        .map_err(Failure::io_with("looking at", staged))?;
    if !metadata.file_type().is_file() {
        return Err(refused("is not a regular file"));
    }
    if metadata.uid() != owner {
        return Err(refused("is not owned by rakitrad"));
    }
    if metadata.nlink() != 1 {
        return Err(refused("has more than one link"));
    }
    if metadata.len() > MAX_DUMP_LEN {
        return Err(refused("is too large"));
    }
    match DirBuilder::new().mode(0o750).create(dir) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
        Err(error) => return Err(Failure::io_with("creating", dir)(error)),
    }
    remove_if_present(target)?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(target)
        .map_err(Failure::io_with("creating", target))?;
    std::io::copy(&mut source.take(MAX_DUMP_LEN), &mut file)
        .map_err(Failure::io_with("copying into", target))?;
    Ok(())
}

/// Replaces what the database `name` holds with the staged dump.
pub(crate) async fn restore<R: Runner>(
    system: &System<R>,
    name: &DatabaseName,
    engine: DatabaseEngine,
    runtime: DatabaseRuntime,
) -> Result<(), Failure> {
    require_systemd(system)?;
    let identity = identity(name)?;
    if runtime == DatabaseRuntime::Native {
        if engine != DatabaseEngine::Postgres {
            return Err(Failure::new(
                HelperFailure::NotInstalled,
                format!("{engine} runs in a container only"),
            ));
        }
        require_postgres(system)?;
    } else {
        users::require_ours(system, &identity).await?;
        containers::require_podman(system)?;
    }
    let dir = system.paths.dumps.clone();
    let target = dir.join(database_restore_file(name));
    let (staged, copy, owner) = (
        staged_path(system, name),
        target.clone(),
        system.rakitrad.uid,
    );
    blocking(move || take_staged(&staged, &dir, &copy, owner)).await?;
    let outcome = match runtime {
        DatabaseRuntime::Native => native(system, name, &identity, &target).await,
        DatabaseRuntime::Container => container(system, name, engine, &identity, &target).await,
    };
    blocking(move || remove_if_present(&target)).await?;
    outcome
}

async fn container<R: Runner>(
    system: &System<R>,
    name: &DatabaseName,
    engine: DatabaseEngine,
    identity: &AppName,
    dump: &Path,
) -> Result<(), Failure> {
    let version = containers::systemd_version(system).await?;
    let measured = dump.to_path_buf();
    let dump_len = blocking(move || {
        std::fs::metadata(&measured)
            .map(|found| found.len())
            .map_err(Failure::io_with("reading", &measured))
    })
    .await?;
    let script = restore_script(engine, dump_len);
    let container = container_name(name);
    let args = ["exec", "--interactive", &container, "sh", "-c", &script];
    let command = containers::transient_to(
        &user_name(identity),
        &Places::of(system, identity),
        version,
        &crate::build::unit_name(identity),
        &args,
        (EXEC_MEMORY, DUMP_TIME_LIMIT),
        Some(Redirect::Input(dump)),
    );
    system
        .runner
        .run(&command)
        .await
        .map_err(|error| Failure::run("restoring the database", &error))?;
    if engine == DatabaseEngine::Valkey
        && let Err(failure) = service(system, name, ServiceAction::Restart).await
    {
        // A server that was not restarted still has no save points, and
        // would keep none of what is written from now on.
        let script =
            format!("REDISCLI_AUTH=\"${PASSWORD_VARIABLE}\" valkey-cli CONFIG SET save '60 1'");
        let args = ["exec", &container, "sh", "-c", &script];
        let command = containers::transient_to(
            &user_name(identity),
            &Places::of(system, identity),
            version,
            &crate::build::unit_name(identity),
            &args,
            (EXEC_MEMORY, DUMP_TIME_LIMIT),
            None,
        );
        // The restart's failure is the one to report.
        let _ = system.runner.run(&command).await;
        return Err(failure);
    }
    Ok(())
}

/// Restores into a new database as the database's own role, then gives it
/// the old one's name, so a failed restore changes nothing.
async fn native<R: Runner>(
    system: &System<R>,
    name: &DatabaseName,
    identity: &AppName,
    dump: &Path,
) -> Result<(), Failure> {
    let role = native_name(name);
    // A dot is in no database name, so this is no other database's.
    let new = format!("{role}.restore");
    let drop_new = format!("DROP DATABASE IF EXISTS \"{new}\" WITH (FORCE);\n");
    let create = Zeroizing::new(format!(
        "{drop_new}CREATE DATABASE \"{new}\" OWNER \"{role}\";\n\
         REVOKE ALL ON DATABASE \"{new}\" FROM PUBLIC;\n"
    ));
    psql(system, identity, create).await?;
    let password = read_password(system, identity).await?;
    let env_dir = system.paths.env.clone();
    let env_name = format!("{identity}.pgrestore");
    let env_path = env_dir.join(&env_name);
    let text = Zeroizing::new(format!("PGPASSWORD=\"{}\"\n", password.as_str()));
    blocking(move || write_atomic(&env_dir, &env_name, text.as_bytes(), 0o600)).await?;
    let outcome = system
        .runner
        .run(&native_command(system, &role, &new, &env_path, dump))
        .await;
    blocking(move || remove_if_present(&env_path)).await?;
    if let Err(error) = outcome {
        psql(system, identity, Zeroizing::new(drop_new)).await?;
        return Err(Failure::run("restoring the database", &error));
    }
    let swap = Zeroizing::new(format!(
        "DROP DATABASE IF EXISTS \"{role}\" WITH (FORCE);\n\
         ALTER DATABASE \"{new}\" RENAME TO \"{role}\";\n"
    ));
    psql(system, identity, swap).await
}

/// `pg_restore` as a user made for this run alone, which signs in to the
/// server as the database's role.
fn native_command<R>(
    system: &System<R>,
    role: &str,
    database: &str,
    env_file: &Path,
    dump: &Path,
) -> SystemCommand {
    let pg_restore = system.paths.psql.with_file_name("pg_restore");
    let words = [
        "--quiet".to_owned(),
        "--wait".to_owned(),
        "--collect".to_owned(),
        "--no-ask-password".to_owned(),
        "--service-type=exec".to_owned(),
        "--property=DynamicUser=yes".to_owned(),
        "--property=ProtectSystem=strict".to_owned(),
        "--property=IPAddressDeny=any".to_owned(),
        "--property=IPAddressAllow=localhost".to_owned(),
        format!("--property=RuntimeMaxSec={}", DUMP_TIME_LIMIT.as_secs()),
        format!("--property=EnvironmentFile={}", env_file.display()),
        format!("--property=StandardInput=file:{}", dump.display()),
        "--".to_owned(),
        pg_restore.display().to_string(),
        "--host=127.0.0.1".to_owned(),
        format!("--username={role}"),
        format!("--dbname={database}"),
        "--no-password".to_owned(),
        "--no-owner".to_owned(),
        "--no-privileges".to_owned(),
        "--exit-on-error".to_owned(),
    ];
    SystemCommand::new(SYSTEMD_RUN, words).with_timeout(DUMP_TIME_LIMIT)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    fn owner_of(dir: &Path) -> u32 {
        std::fs::metadata(dir).unwrap().uid()
    }

    #[test]
    fn no_restore_script_holds_a_password_or_a_name_from_a_request() {
        for engine in DatabaseEngine::ALL {
            let script = restore_script(engine, 4);

            assert!(!script.contains("--password="), "{engine}: {script}");
            assert!(!script.contains("main"), "{engine}: {script}");
        }
    }

    #[test]
    fn a_staged_dump_is_copied_for_root_alone() {
        let temp = tempfile::tempdir().unwrap();
        let staged = temp.path().join("main.restore");
        std::fs::write(&staged, b"dump").unwrap();
        let dir = temp.path().join("dumps");
        let target = dir.join("main.restore");

        take_staged(&staged, &dir, &target, owner_of(temp.path())).unwrap();

        assert_eq!(std::fs::read(&target).unwrap(), b"dump");
        assert_eq!(std::fs::metadata(&target).unwrap().mode() & 0o777, 0o600);
    }

    #[test]
    fn a_link_another_owner_or_a_second_name_is_refused() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("dumps");
        let target = dir.join("main.restore");
        let real = temp.path().join("real");
        std::fs::write(&real, b"secret").unwrap();
        let link = temp.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let owner = owner_of(temp.path());

        assert!(take_staged(&link, &dir, &target, owner).is_err());
        assert!(take_staged(&real, &dir, &target, owner.wrapping_add(1)).is_err());
        std::fs::hard_link(&real, temp.path().join("second")).unwrap();
        assert!(take_staged(&real, &dir, &target, owner).is_err());
        assert!(!target.exists());
    }
}
