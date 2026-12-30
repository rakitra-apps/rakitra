//! Managed databases (ADR 0062).
//!
//! A container database is a rootless Podman container of its own, run as
//! `rk-db-<name>` by the unit `rakitra-db-<name>.service`. Its user, image,
//! env file and data are handled like an app's, under the identity
//! `db-<name>`. Everything the container runs is fixed here per engine: a
//! request names the database, the engine, the port, the image digest and
//! the memory, nothing else.
//!
//! A native database is a role and a database in the distribution's
//! `PostgreSQL`, made with `psql` as the `postgres` user. The SQL, which
//! holds the password, is a file only root reads, which systemd opens as the
//! standard input of `psql`.

use std::fmt::Write as _;
use std::io::Read as _;

use rakitra_core::{AppName, DatabaseEngine, DatabaseName, PASSWORD_VARIABLE, PinnedImage};
use rakitra_ipc::helper::{DatabaseUnitSpec, HelperFailure, ServiceAction};
use zeroize::Zeroizing;

use crate::containers::{self, Places, STORAGE_DIR};
use crate::manager::Init;
use crate::runner::{PODMAN, Runner, SYSTEMD_RUN, SystemCommand};
use crate::system::{Failure, System, blocking, remove_if_present, user_name, write_atomic};
use crate::unit::{APP_LOG_FIELD, ENV_DIR, exec_word, reload, systemctl};
use crate::{app_dirs, users};

/// The user and the database a container database is made with.
pub(crate) const INNER_NAME: &str = "rakitra";

/// The volume in the database's own storage that holds its data.
const VOLUME: &str = "rakitra-data";

/// The most processes and threads of a database, `conmon` and the network
/// helpers included.
const TASKS_MAX: u32 = 512;

/// The longest password read from an env file.
const MAX_PASSWORD_LEN: usize = 128;

/// The most of an env file of a database that is read.
const MAX_ENV_LEN: u64 = 4096;

/// What one engine's container is: fixed, never part of a request.
struct Engine {
    port: u16,
    data: &'static str,
    /// The variables set to a value that is no secret.
    env: &'static [(&'static str, &'static str)],
    capabilities: &'static [&'static str],
    /// The directories outside the data it writes to.
    tmpfs: &'static [&'static str],
}

/// The capabilities the official images need to hand their data to their own
/// user and drop to it.
/// `KILL` lets the init process pass a stop on to the server, which runs as
/// that other user.
const DROP_PRIVILEGES: &[&str] = &[
    "CHOWN",
    "DAC_OVERRIDE",
    "FOWNER",
    "KILL",
    "SETGID",
    "SETUID",
];

const fn engine(engine: DatabaseEngine) -> Engine {
    match engine {
        DatabaseEngine::Postgres => Engine {
            port: 5432,
            data: "/var/lib/postgresql/data",
            env: &[("POSTGRES_USER", INNER_NAME), ("POSTGRES_DB", INNER_NAME)],
            capabilities: DROP_PRIVILEGES,
            tmpfs: &["/tmp", "/var/run/postgresql"],
        },
        DatabaseEngine::Mariadb => Engine {
            port: 3306,
            data: "/var/lib/mysql",
            env: &[
                ("MARIADB_USER", INNER_NAME),
                ("MARIADB_DATABASE", INNER_NAME),
            ],
            capabilities: DROP_PRIVILEGES,
            tmpfs: &["/tmp", "/run/mysqld"],
        },
        DatabaseEngine::Valkey => Engine {
            port: 6379,
            data: "/data",
            env: &[],
            capabilities: DROP_PRIVILEGES,
            tmpfs: &["/tmp"],
        },
        DatabaseEngine::Mongodb => Engine {
            port: 27017,
            data: "/data/db",
            env: &[("MONGO_INITDB_ROOT_USERNAME", INNER_NAME)],
            capabilities: DROP_PRIVILEGES,
            tmpfs: &["/tmp"],
        },
    }
}

/// The options after the image, which set the server up for `memory` bytes.
fn command_args(engine: DatabaseEngine, memory: u64) -> Vec<String> {
    let mib = (memory >> 20).max(64);
    let words: Vec<String> = match engine {
        DatabaseEngine::Postgres => vec![
            "postgres".to_owned(),
            "-c".to_owned(),
            format!("shared_buffers={}MB", mib / 8),
            "-c".to_owned(),
            "max_connections=50".to_owned(),
        ],
        DatabaseEngine::Mariadb => vec![
            "mariadbd".to_owned(),
            format!("--innodb-buffer-pool-size={}M", mib / 4),
            "--max-connections=50".to_owned(),
        ],
        // The password is read from the environment inside the container,
        // so it is in no list of processes.
        DatabaseEngine::Valkey => vec![
            "-c".to_owned(),
            format!(
                "printf 'requirepass %s\\n' \"${PASSWORD_VARIABLE}\" > /tmp/valkey.conf && \
                 exec docker-entrypoint.sh valkey-server /tmp/valkey.conf --dir /data \
                 --save 60 1 --maxmemory {}mb --maxmemory-policy noeviction",
                (mib / 4).saturating_mul(3)
            ),
        ],
        DatabaseEngine::Mongodb => vec![
            "mongod".to_owned(),
            "--bind_ip_all".to_owned(),
            "--wiredTigerCacheSizeGB".to_owned(),
            "0.25".to_owned(),
        ],
    };
    words
}

/// The name Podman knows the container by.
pub(crate) fn container_name(name: &DatabaseName) -> String {
    format!("rakitra-db-{name}")
}

/// The unit of the database whose identity is `identity`.
pub(crate) fn unit_of(identity: &AppName) -> String {
    format!("rakitra-{identity}.service")
}

pub(crate) fn identity(name: &DatabaseName) -> Result<AppName, Failure> {
    name.identity().map_err(|error| {
        Failure::new(
            HelperFailure::CommandFailed,
            format!("database {name} has no identity: {error}"),
        )
    })
}

/// Refuses outside systemd: databases have no `OpenRC` scripts.
pub(crate) fn require_systemd<R>(system: &System<R>) -> Result<(), Failure> {
    match system.init {
        Init::Systemd => Ok(()),
        Init::OpenRc => Err(Failure::new(
            HelperFailure::NotInstalled,
            "managed databases need systemd",
        )),
    }
}

/// Refuses an image of another repository than the engine's.
fn check_image(engine: DatabaseEngine, image: &PinnedImage) -> Result<(), Failure> {
    let repository = engine
        .image()
        .rsplit_once(':')
        .map_or(engine.image(), |(repository, _)| repository);
    if image.as_str().split_once('@').map(|(left, _)| left) == Some(repository) {
        Ok(())
    } else {
        Err(Failure::new(
            HelperFailure::NotRakitra,
            format!("{} is not an image of {engine}", image.as_str()),
        ))
    }
}

/// The `podman run` arguments of a database.
fn run_args(spec: &DatabaseUnitSpec, places: &Places) -> Vec<String> {
    let kind = engine(spec.engine);
    let name = container_name(&spec.name);
    let pid_file = places.run.join("database.pid");
    let mut args = vec![
        "run".to_owned(),
        "--detach".to_owned(),
        "--rm".to_owned(),
        "--replace".to_owned(),
        format!("--name={name}"),
        format!("--conmon-pidfile={}", pid_file.display()),
        "--init".to_owned(),
        "--pull=never".to_owned(),
        // The processes stay in the unit's cgroup, under its limits. A
        // backup's `podman exec`, from another unit, could not move into a
        // cgroup of the container's own.
        "--cgroups=disabled".to_owned(),
        "--log-driver=journald".to_owned(),
        containers::network_flag(Init::Systemd).to_owned(),
        format!("--publish=127.0.0.1:{}:{}", spec.port, kind.port),
        "--cap-drop=all".to_owned(),
    ];
    args.extend(
        kind.capabilities
            .iter()
            .map(|capability| format!("--cap-add={capability}")),
    );
    args.extend([
        "--security-opt=no-new-privileges".to_owned(),
        "--read-only".to_owned(),
        "--image-volume=tmpfs".to_owned(),
        format!("--volume={VOLUME}:{}", kind.data),
    ]);
    args.extend(kind.tmpfs.iter().map(|path| format!("--tmpfs={path}")));
    args.extend(
        kind.env
            .iter()
            .map(|(name, value)| format!("--env={name}={value}")),
    );
    // A name alone: the value comes from the unit's environment, so it is
    // never written into the unit or shown in a list of processes.
    args.extend(
        spec.engine
            .password_variables()
            .iter()
            .map(|name| format!("--env={name}")),
    );
    if spec.engine == DatabaseEngine::Valkey {
        args.push("--entrypoint=/bin/sh".to_owned());
    }
    args.push(spec.image.as_str().to_owned());
    args.extend(command_args(spec.engine, spec.memory.bytes()));
    args
}

/// The text of the unit of a database.
fn render(spec: &DatabaseUnitSpec, identity: &AppName, places: &Places, version: u32) -> String {
    let user = user_name(identity);
    let keeper = containers::keeper_unit_name(identity);
    let [home, runtime] = places.environment();
    let base = places.base.display();
    let pid_file = places.run.join("database.pid");
    let pid_file = pid_file.display();
    // Every argument is quoted, so none can become two, or a specifier.
    let podman = |args: Vec<String>| {
        places
            .podman_options()
            .into_iter()
            .chain(args)
            .fold(PODMAN.to_owned(), |mut line, word| {
                line.push(' ');
                line.push_str(&exec_word(&word));
                line
            })
    };
    let words = |words: &[&str]| podman(words.iter().map(|word| (*word).to_owned()).collect());
    let name = container_name(&spec.name);
    let start = podman(run_args(spec, places));
    // A database gets time to write what it holds before it is killed.
    let stop = words(&["stop", "--ignore", "--time=60", &name]);
    let remove = words(&["rm", "--ignore", "--force", &name]);
    let mut limits = String::new();
    let _ = writeln!(limits, "MemoryMax={}", spec.memory.bytes());
    let sandbox = places.sandbox(version).join("\n");
    let engine = spec.engine;
    let database = &spec.name;
    format!(
        "# Written by rakitra-helper. Changes here are overwritten.\n\
         [Unit]\n\
         Description=Rakitra {engine} database {database}\n\
         Requires={keeper}\n\
         After=network.target {keeper}\n\
         \n\
         [Service]\n\
         Type=forking\n\
         User={user}\n\
         Group={user}\n\
         Delegate=yes\n\
         PIDFile={pid_file}\n\
         Environment={home}\n\
         Environment={runtime}\n\
         EnvironmentFile={ENV_DIR}/{identity}.env\n\
         WorkingDirectory={base}\n\
         ExecStart={start}\n\
         ExecStop={stop}\n\
         ExecStopPost={remove}\n\
         TimeoutStartSec=120\n\
         TimeoutStopSec=90\n\
         Restart=on-failure\n\
         RestartSec=5\n\
         SuccessExitStatus=143\n\
         UMask=0077\n\
         LogExtraFields={APP_LOG_FIELD}={identity}\n\
         {limits}TasksMax={TASKS_MAX}\n\
         {sandbox}\n\
         \n\
         [Install]\n\
         WantedBy=multi-user.target\n"
    )
}

/// Writes the unit of a container database and reloads systemd.
pub(crate) async fn write_unit<R: Runner>(
    system: &System<R>,
    spec: &DatabaseUnitSpec,
) -> Result<(), Failure> {
    let identity = identity(&spec.name)?;
    require_systemd(system)?;
    check_image(spec.engine, &spec.image)?;
    let user = users::require_ours(system, &identity).await?;
    containers::require_podman(system)?;
    app_dirs::prepare_private(system, &identity, user, STORAGE_DIR).await?;
    let version = containers::systemd_version(system).await?;
    containers::start_keeper(system, &identity, version).await?;
    let places = Places::of(system, &identity);
    let text = render(spec, &identity, &places, version);
    let dir = system.paths.units.clone();
    let name = unit_of(&identity);
    blocking(move || write_atomic(&dir, &name, text.as_bytes(), 0o644)).await?;
    reload(system).await
}

/// Starts, stops or restarts a container database. A started one starts
/// again at boot.
pub(crate) async fn service<R: Runner>(
    system: &System<R>,
    name: &DatabaseName,
    action: ServiceAction,
) -> Result<(), Failure> {
    let identity = identity(name)?;
    require_systemd(system)?;
    let unit = unit_of(&identity);
    let args: &[&str] = match action {
        ServiceAction::Start => &["enable", "--now"],
        ServiceAction::Stop => &["disable", "--now"],
        ServiceAction::Restart => &["restart"],
    };
    let command = systemctl(args.iter().copied().chain(["--", unit.as_str()]));
    system
        .runner
        .run(&command)
        .await
        .map_err(|error| Failure::run("systemctl", &error))
}

/// Stops a container database and removes its unit, if it has one.
pub(crate) async fn remove_unit<R: Runner>(
    system: &System<R>,
    name: &DatabaseName,
) -> Result<(), Failure> {
    let identity = identity(name)?;
    require_systemd(system)?;
    let path = system.paths.units.join(unit_of(&identity));
    if path.symlink_metadata().is_err() {
        return Ok(());
    }
    service(system, name, ServiceAction::Stop).await?;
    blocking(move || remove_if_present(&path)).await?;
    reload(system).await
}

/// Refuses when the server has no `PostgreSQL` client.
pub(crate) fn require_postgres<R>(system: &System<R>) -> Result<(), Failure> {
    if system.paths.psql.is_file() {
        Ok(())
    } else {
        Err(Failure::new(
            HelperFailure::NotInstalled,
            format!(
                "{} is missing: install the postgresql package for a native database",
                system.paths.psql.display()
            ),
        ))
    }
}

/// The password in the installed env file of `identity`, as `rakitrad`
/// writes it (ADR 0015). Only hex digits are taken, so it can stand in SQL.
pub(crate) fn read_password<R>(
    system: &System<R>,
    identity: &AppName,
) -> impl Future<Output = Result<Zeroizing<String>, Failure>> + use<R> {
    let path = system.paths.env.join(format!("{identity}.env"));
    blocking(move || {
        let mut text = Zeroizing::new(String::new());
        std::fs::File::open(&path)
            .and_then(|file| file.take(MAX_ENV_LEN).read_to_string(&mut text))
            .map_err(Failure::io_with("reading", &path))?;
        password_of(&text).ok_or_else(|| {
            Failure::new(
                HelperFailure::StagingRefused,
                format!("{} holds no database password", path.display()),
            )
        })
    })
}

/// The hex password of the line `RAKITRA_DB_PASSWORD="..."`.
fn password_of(text: &str) -> Option<Zeroizing<String>> {
    text.lines()
        .find_map(|line| {
            line.strip_prefix(PASSWORD_VARIABLE)?
                .strip_prefix("=\"")?
                .strip_suffix('"')
        })
        .filter(|password| {
            !password.is_empty()
                && password.len() <= MAX_PASSWORD_LEN
                && password.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
        .map(|password| Zeroizing::new(password.to_owned()))
}

/// The role and database of a native database.
pub(crate) fn native_name(name: &DatabaseName) -> String {
    format!("{INNER_NAME}_{name}")
}

/// Runs `sql` with `psql` as the `postgres` user.
pub(crate) async fn psql<R: Runner>(
    system: &System<R>,
    identity: &AppName,
    sql: Zeroizing<String>,
) -> Result<(), Failure> {
    let dir = system.paths.env.clone();
    let file = format!("{identity}.sql");
    let path = dir.join(&file);
    // Nothing of the statements, which hold the password, goes to the log
    // of the server.
    let text = Zeroizing::new(format!(
        "SET log_statement = 'none';\nSET log_min_error_statement = 'panic';\n{}",
        sql.as_str()
    ));
    blocking(move || write_atomic(&dir, &file, text.as_bytes(), 0o600)).await?;
    let words = [
        "--quiet".to_owned(),
        "--wait".to_owned(),
        "--collect".to_owned(),
        "--no-ask-password".to_owned(),
        "--service-type=exec".to_owned(),
        "--property=User=postgres".to_owned(),
        "--property=PrivateNetwork=yes".to_owned(),
        "--property=ProtectSystem=strict".to_owned(),
        "--property=RuntimeMaxSec=50".to_owned(),
        format!("--property=StandardInput=file:{}", path.display()),
        "--".to_owned(),
        system.paths.psql.display().to_string(),
        "--no-psqlrc".to_owned(),
        "--quiet".to_owned(),
        "--set=ON_ERROR_STOP=1".to_owned(),
        "--file=-".to_owned(),
    ];
    let outcome = system
        .runner
        .run(&SystemCommand::new(SYSTEMD_RUN, words))
        .await;
    blocking(move || remove_if_present(&path)).await?;
    outcome.map_err(|error| Failure::run("psql", &error))
}

/// Creates the role and the database of a native database.
pub(crate) async fn create_native<R: Runner>(
    system: &System<R>,
    name: &DatabaseName,
) -> Result<(), Failure> {
    let identity = identity(name)?;
    require_systemd(system)?;
    require_postgres(system)?;
    let password = read_password(system, &identity).await?;
    let role = native_name(name);
    let sql = Zeroizing::new(format!(
        "CREATE ROLE \"{role}\" LOGIN PASSWORD '{}';\n\
         CREATE DATABASE \"{role}\" OWNER \"{role}\";\n\
         REVOKE ALL ON DATABASE \"{role}\" FROM PUBLIC;\n",
        password.as_str()
    ));
    psql(system, &identity, sql).await
}

/// Drops the database and the role of a native database, if they exist.
pub(crate) async fn drop_native<R: Runner>(
    system: &System<R>,
    name: &DatabaseName,
) -> Result<(), Failure> {
    let identity = identity(name)?;
    require_systemd(system)?;
    require_postgres(system)?;
    let role = native_name(name);
    let sql = Zeroizing::new(format!(
        "DROP DATABASE IF EXISTS \"{role}\" WITH (FORCE);\n\
         DROP ROLE IF EXISTS \"{role}\";\n"
    ));
    psql(system, &identity, sql).await
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    fn spec(engine: DatabaseEngine) -> DatabaseUnitSpec {
        let repository = engine.image().rsplit_once(':').unwrap().0;
        DatabaseUnitSpec {
            name: "main".parse().unwrap(),
            engine,
            port: 31_000_u16.try_into().unwrap(),
            image: format!("{repository}@sha256:{}", "a".repeat(64))
                .parse()
                .unwrap(),
            memory: "192M".parse().unwrap(),
        }
    }

    fn places() -> Places {
        Places {
            base: "/var/lib/rakitra-apps/db-main/containers".into(),
            run: "/run/rakitra-containers/db-main".into(),
            host_ports: Vec::new(),
        }
    }

    #[test]
    fn every_engine_drops_all_capabilities_and_listens_on_loopback() {
        for engine in DatabaseEngine::ALL {
            let args = run_args(&spec(engine), &places());

            assert!(args.contains(&"--cap-drop=all".to_owned()), "{engine}");
            assert!(args.contains(&"--read-only".to_owned()), "{engine}");
            assert!(
                args.iter()
                    .any(|arg| arg.starts_with("--publish=127.0.0.1:31000:")),
                "{engine}"
            );
            for name in engine.password_variables() {
                assert!(args.contains(&format!("--env={name}")), "{engine}");
            }
        }
    }

    #[test]
    fn every_engine_can_pass_a_stop_on_to_its_server() {
        for engine in DatabaseEngine::ALL {
            let args = run_args(&spec(engine), &places());

            assert!(args.contains(&"--cap-add=KILL".to_owned()), "{engine}");
        }
    }

    #[test]
    fn a_container_has_no_cgroup_of_its_own() {
        for engine in DatabaseEngine::ALL {
            let args = run_args(&spec(engine), &places());

            assert!(args.contains(&"--cgroups=disabled".to_owned()), "{engine}");
            assert!(
                !args.iter().any(|arg| arg.starts_with("--pids-limit")),
                "{engine}"
            );
        }
    }

    #[test]
    fn an_image_of_another_repository_is_refused() {
        let postgres = spec(DatabaseEngine::Postgres).image;

        assert!(check_image(DatabaseEngine::Postgres, &postgres).is_ok());
        for engine in [DatabaseEngine::Mariadb, DatabaseEngine::Mongodb] {
            assert!(check_image(engine, &postgres).is_err(), "{engine}");
        }
    }

    #[test]
    fn only_a_hex_password_is_read() {
        let line = |value: &str| format!("{PASSWORD_VARIABLE}=\"{value}\"\n");

        assert_eq!(
            password_of(&line("0a1F")).as_deref().map(String::as_str),
            Some("0a1F")
        );
        for value in ["", "xyz", "ab'; DROP ROLE x; --", &"a".repeat(129)] {
            assert!(password_of(&line(value)).is_none(), "{value}");
        }
        assert!(password_of("OTHER=\"ab\"\n").is_none());
    }
}
