//! Runs the real `rakitrad` binary as an unprivileged process.

#[cfg(test)]
mod support {
    use std::fs::{self, OpenOptions, Permissions};
    use std::io::{Read, Write};
    use std::net::Shutdown;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    use std::os::unix::net::UnixStream;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Output, Stdio};
    use std::sync::{Mutex, MutexGuard, PoisonError};

    use rakitra_core::{AppId, EnvVarName};
    use rakitra_crypto::{KeyId, Keyring, MasterKey};
    use rakitra_db::{Actor, Database, NewApp, ServerRole};
    use rakitra_testkit::process::Process;
    use rakitra_testkit::{PATIENCE, PrivateDir, private_dir};
    use secrecy::SecretString;

    /// The connections rakitrad serves at once.
    const MAX_CONNECTIONS: usize = 64;

    /// Held while this process spawns a child, and while a test holds open
    /// a database that a rakitrad it starts next will open. A child forked
    /// meanwhile would hold the database's lock file until it runs `exec`,
    /// and that rakitrad could find the data directory locked.
    static FORKS: Mutex<()> = Mutex::new(());

    /// Takes [`FORKS`]; a test that panicked holding it leaves it usable.
    fn no_forks() -> MutexGuard<'static, ()> {
        FORKS.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Spawns a command as [`FORKS`] allows: use these, never
    /// [`Command::output`] or [`Command::spawn`].
    pub(crate) trait Run {
        /// Spawns the command, then waits for it and its output.
        fn run(&mut self) -> std::io::Result<Output>;
        /// Spawns the command as a [`Process`].
        fn launch(&mut self) -> std::io::Result<Process>;
    }

    impl Run for Command {
        fn run(&mut self) -> std::io::Result<Output> {
            let child = {
                let _forks = no_forks();
                self.spawn()?
            };
            child.wait_with_output()
        }

        fn launch(&mut self) -> std::io::Result<Process> {
            let _forks = no_forks();
            Process::spawn(self)
        }
    }

    /// A running rakitrad. Dropping it kills the process first, then
    /// removes its private parent directory, if it has one.
    pub(crate) struct Rakitrad {
        pub(crate) process: Process,
        pub(crate) socket: PathBuf,
        pub(crate) data: PathBuf,
        _parent: Option<PrivateDir>,
    }

    impl Rakitrad {
        /// Closes rakitrad's stderr pipe: stops reading the log, makes
        /// rakitrad log one line, and waits for the log to close on it.
        pub(crate) fn close_the_log(&mut self) {
            self.process.stop_reading_the_log();
            self.log_a_line();
            assert!(
                self.process.wait_for_the_log_to_close(PATIENCE),
                "the log was not closed"
            );
        }

        /// Makes rakitrad log one line: a connection over its cap, which it
        /// closes unanswered.
        pub(crate) fn log_a_line(&self) {
            let held: Vec<UnixStream> = (0..MAX_CONNECTIONS)
                .map(|_| UnixStream::connect(&self.socket).unwrap())
                .collect();
            let mut extra = UnixStream::connect(&self.socket).unwrap();
            extra.set_read_timeout(Some(PATIENCE)).unwrap();
            let mut nothing = Vec::new();
            // Over the cap rakitrad closes the connection and logs why.
            extra.read_to_end(&mut nothing).unwrap();
            assert_eq!(nothing, b"");
            // Hands every slot back before returning: each held connection
            // ends its input and waits for rakitrad to close it. rakitrad
            // runs on one thread, so a slot is free again before it can
            // accept the next connection.
            for mut stream in held {
                stream.shutdown(Shutdown::Write).unwrap();
                stream.set_read_timeout(Some(PATIENCE)).unwrap();
                stream.read_to_end(&mut nothing).unwrap();
            }
        }
    }

    pub(crate) fn command(args: &[String]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_rakitrad"));
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    /// Writes key file `n`, 32 bytes of `n`, with mode 0600 into `dir`.
    pub(crate) fn write_key(dir: &Path, n: u8) {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(dir.join(format!("master-{n}.key")))
            .unwrap();
        file.write_all(&[n; 32]).unwrap();
    }

    /// The private key directory `keys` beside `data`: made on first use
    /// with key 1 in it, then left as it is.
    pub(crate) fn key_dir(data: &Path) -> PathBuf {
        let dir = data.parent().unwrap().join("keys");
        if !dir.exists() {
            fs::create_dir(&dir).unwrap();
            fs::set_permissions(&dir, Permissions::from_mode(0o700)).unwrap();
            write_key(&dir, 1);
        }
        dir
    }

    /// The arguments for these directories, with the key directory beside
    /// `data`.
    pub(crate) fn dirs(data: &Path, socket: &Path) -> Vec<String> {
        vec![
            format!("--data-dir={}", data.display()),
            format!("--socket-dir={}", socket.display()),
            format!("--key-dir={}", key_dir(data).display()),
        ]
    }

    /// Starts rakitrad in a fresh parent and returns once it listens.
    pub(crate) fn start() -> Rakitrad {
        let parent = private_dir().unwrap();
        let (data, socket) = (parent.path().join("data"), parent.path().join("rakitrad"));
        start_in(&data, &socket, Some(parent))
    }

    /// Starts rakitrad with these directories and returns once it listens.
    pub(crate) fn start_in(data: &Path, socket_dir: &Path, parent: Option<PrivateDir>) -> Rakitrad {
        let process = command(&dirs(data, socket_dir)).launch().unwrap();
        process.wait_for("rakitrad listening", PATIENCE).unwrap();
        Rakitrad {
            process,
            socket: socket_dir.join("api.sock"),
            data: data.to_owned(),
            _parent: parent,
        }
    }

    /// The keyring of keys `ids`, as [`write_key`] writes them.
    pub(crate) fn keyring(ids: &[u8]) -> Keyring {
        Keyring::new(
            ids.iter().map(|&n| {
                MasterKey::from_bytes(KeyId::new(u32::from(n)).unwrap(), &[n; 32]).unwrap()
            }),
        )
        .unwrap()
    }

    /// Makes the database in `data` with one app holding env var `TOKEN`,
    /// value `v`, sealed with key `key`; closes it and returns the app.
    pub(crate) fn seal_an_env_var(data: &Path, key: u8) -> AppId {
        seal_secrets(data, key, false)
    }

    /// Gives a new app `web` an env var sealed with key `key`, and, with
    /// `all_kinds`, a private Git source and a certificate whose secrets are
    /// sealed with it too.
    /// The database is open only while no child is being spawned.
    pub(crate) fn seal_secrets(data: &Path, key: u8, all_kinds: bool) -> AppId {
        let _forks = no_forks();
        // A runtime of its own, on a thread of its own: the caller's may be
        // running already, and no lock is held across an await.
        std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    tokio::runtime::Builder::new_current_thread()
                        .build()
                        .unwrap()
                        .block_on(open_and_seal(data, key, all_kinds))
                })
                .join()
                .unwrap()
        })
    }

    async fn open_and_seal(data: &Path, key: u8, all_kinds: bool) -> AppId {
        let database = Database::open(data).unwrap();
        let actor = Actor::new("owner", "socket").unwrap();
        let server = database
            .add_server(&actor, &"main".parse().unwrap(), ServerRole::Main)
            .await
            .unwrap();
        let project = database
            .create_project(&actor, &"shop".parse().unwrap())
            .await
            .unwrap();
        let environment = database
            .create_environment(&actor, project.id, &"production".parse().unwrap())
            .await
            .unwrap();
        let new = NewApp {
            environment_id: environment.id,
            server_id: server.id,
            name: "web".parse().unwrap(),
            memory: None,
            cpu: None,
            runtime: rakitra_core::AppRuntime::Native,
        };
        let app = database.create_app(&actor, &new).await.unwrap();
        let value = SecretString::from("v".to_owned());
        database
            .set_env_var(&actor, &keyring(&[key]), app.id, &token(), &value)
            .await
            .unwrap();
        if all_kinds {
            seal_a_git_token(&database, app.id, key).await;
            seal_a_certificate(&database, app.id, key).await;
        }
        database.close().await.unwrap();
        app.id
    }

    /// Gives app `app` a private Git source whose token and webhook secret
    /// are sealed with key `key`.
    async fn seal_a_git_token(database: &Database, app: AppId, key: u8) {
        let actor = Actor::new("owner", "socket").unwrap();
        let url = "https://git.example.com/shop/web.git".parse().unwrap();
        database
            .set_git_source(&actor, app, &url, &"main".parse().unwrap())
            .await
            .unwrap();
        database
            .set_git_token(
                &actor,
                &keyring(&[key]),
                app,
                &url,
                &rakitra_core::GitUsername::default(),
                &"ghp_token".parse().unwrap(),
            )
            .await
            .unwrap();
        let secret = rakitra_auth::WebhookSecret::generate().unwrap();
        database
            .set_git_webhook(&actor, &keyring(&[key]), app, &secret)
            .await
            .unwrap();
    }

    /// Gives app `app` a domain with a certificate whose private key is
    /// sealed with key `key`.
    async fn seal_a_certificate(database: &Database, app: AppId, key: u8) {
        let actor = Actor::new("owner", "socket").unwrap();
        let domain = database
            .add_domain(&actor, app, &"example.com".parse().unwrap())
            .await
            .unwrap();
        let new = rakitra_db::NewCertificate {
            id: rakitra_core::CertificateId::generate(),
            chain: "chain".to_owned(),
            key: "private key".to_owned().into(),
            not_before_unix_ms: 1,
            not_after_unix_ms: 2,
        };
        database
            .set_certificate(&actor, &keyring(&[key]), domain.id, &new)
            .await
            .unwrap();
    }

    pub(crate) fn token() -> EnvVarName {
        "TOKEN".parse().unwrap()
    }

    /// `GET path`, returning the status line and the body.
    pub(crate) fn get(socket: &Path, path: &str) -> (String, String) {
        let mut stream = UnixStream::connect(socket).unwrap();
        stream.set_read_timeout(Some(PATIENCE)).unwrap();
        write!(stream, "GET {path} HTTP/1.1\r\nHost: rakitrad\r\n\r\n").unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        let (head, body) = answer.split_once("\r\n\r\n").unwrap();
        (head.lines().next().unwrap().to_owned(), body.to_owned())
    }
}

use std::os::unix::fs::{MetadataExt, PermissionsExt};

use rakitra_crypto::KeyId;
use rakitra_db::Database;
use rakitra_testkit::{PATIENCE, private_dir};
use secrecy::ExposeSecret;
use support::{
    Run, command, dirs, get, key_dir, keyring, seal_an_env_var, seal_secrets, start, start_in,
    token, write_key,
};

#[test]
fn rakitrad_answers_and_stops_cleanly_on_sigterm() {
    let mut rakitrad = start();
    let dir = rakitrad.socket.parent().unwrap().to_owned();

    let (status, body) = get(&rakitrad.socket, "/v1/health");
    assert_eq!(status, "HTTP/1.1 200 OK");
    assert_eq!(body, r#"{"status":"ok"}"#);
    assert_eq!(std::fs::metadata(&dir).unwrap().mode() & 0o7777, 0o700);
    assert_eq!(
        std::fs::metadata(&rakitrad.socket).unwrap().mode() & 0o7777,
        0o660
    );
    rakitrad.process.signal("TERM").unwrap();
    let (exit, log) = rakitrad.process.finish(PATIENCE).unwrap();

    assert!(exit.success(), "{exit}: {log}");
    assert!(!rakitrad.socket.exists(), "the socket must be removed");
    assert!(
        log.contains("SIGTERM received") && log.contains("rakitrad stopped"),
        "{log}"
    );
}

#[test]
fn rakitrad_stops_cleanly_on_sigint() {
    let mut rakitrad = start();

    rakitrad.process.signal("INT").unwrap();
    let (exit, log) = rakitrad.process.finish(PATIENCE).unwrap();

    assert!(exit.success(), "{exit}: {log}");
    assert!(!rakitrad.socket.exists());
    assert!(log.contains("SIGINT received"), "{log}");
}

#[test]
fn rakitrad_keeps_working_when_nothing_reads_its_log() {
    let mut rakitrad = start();
    rakitrad.close_the_log();

    // This line goes to the closed pipe while rakitrad serves.
    rakitrad.log_a_line();
    assert_eq!(get(&rakitrad.socket, "/v1/health").0, "HTTP/1.1 200 OK");
    // Stopping logs several lines into the closed pipe; rakitrad must still
    // stop cleanly and remove its socket.
    rakitrad.process.signal("TERM").unwrap();
    let exit = rakitrad.process.exit_status(PATIENCE).unwrap().unwrap();

    assert!(exit.success(), "{exit}");
    assert!(!rakitrad.socket.exists());
}

#[test]
fn an_open_socket_directory_fails_with_status_1() {
    let parent = private_dir().unwrap();
    let socket = parent.path().join("rakitrad");
    std::fs::create_dir(&socket).unwrap();
    std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o755)).unwrap();

    let output = command(&dirs(&parent.path().join("data"), &socket))
        .run()
        .unwrap();

    assert_eq!(output.status.code(), Some(1));
    let log = String::from_utf8(output.stderr).unwrap();
    assert!(
        log.contains("rakitrad failed")
            && log
                .contains("others may not use it and its group may not change it (2750, or 0700)"),
        "{log}"
    );
}

#[test]
fn a_second_rakitrad_fails_and_leaves_the_first_alone() {
    let mut first = start();
    let other = private_dir().unwrap();

    // The same database: refused by the data directory's lock.
    let same_data = command(&dirs(&first.data, &other.path().join("rakitrad")))
        .run()
        .unwrap();
    // The same socket: refused by the socket directory's lock.
    let same_socket = command(&dirs(
        &other.path().join("data"),
        first.socket.parent().unwrap(),
    ))
    .run()
    .unwrap();

    for (output, expected) in [
        (same_data, "is held by another process"),
        (same_socket, "another rakitrad is already serving"),
    ] {
        assert_eq!(output.status.code(), Some(1), "{expected}");
        let log = String::from_utf8(output.stderr).unwrap();
        assert!(log.contains(expected), "{log}");
    }
    assert_eq!(get(&first.socket, "/v1/health").0, "HTTP/1.1 200 OK");
    first.process.signal("TERM").unwrap();
    let (exit, log) = first.process.finish(PATIENCE).unwrap();
    assert!(exit.success(), "{exit}: {log}");
}

#[test]
fn a_restart_reuses_the_database_and_the_directories() {
    let parent = private_dir().unwrap();
    let (data, socket) = (parent.path().join("data"), parent.path().join("rakitrad"));
    for _ in 0..2 {
        let mut rakitrad = start_in(&data, &socket, None);
        assert_eq!(get(&rakitrad.socket, "/v1/health").0, "HTTP/1.1 200 OK");
        rakitrad.process.signal("TERM").unwrap();
        let (exit, log) = rakitrad.process.finish(PATIENCE).unwrap();
        assert!(exit.success(), "{exit}: {log}");
    }
}

#[test]
fn bad_arguments_fail_with_status_2_and_say_why() {
    let output = command(&["--listen=0.0.0.0:80".to_owned()]).run().unwrap();

    assert_eq!(output.status.code(), Some(2));
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("unexpected argument '--listen'")
    );
}

#[test]
fn version_prints_the_package_version() {
    let output = command(&["--version".to_owned()]).run().unwrap();

    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        format!("rakitrad {}\n", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn rakitrad_refuses_to_start_without_a_key_and_touches_nothing() {
    let parent = private_dir().unwrap();
    let keys = parent.path().join("keys");
    std::fs::create_dir(&keys).unwrap();
    std::fs::set_permissions(&keys, std::fs::Permissions::from_mode(0o700)).unwrap();
    let (data, socket) = (parent.path().join("data"), parent.path().join("rakitrad"));

    let output = command(&dirs(&data, &socket)).run().unwrap();

    assert_eq!(output.status.code(), Some(1));
    let log = String::from_utf8(output.stderr).unwrap();
    assert!(
        log.contains("rakitrad failed") && log.contains("no encryption key in"),
        "{log}"
    );
    assert!(!data.exists() && !socket.exists(), "{log}");
}

#[tokio::test]
async fn rakitrad_refuses_env_vars_sealed_with_a_key_it_lacks() {
    let parent = private_dir().unwrap();
    let (data, socket) = (parent.path().join("data"), parent.path().join("rakitrad"));
    seal_an_env_var(&data, 2);

    let output = command(&dirs(&data, &socket)).run().unwrap();

    assert_eq!(output.status.code(), Some(1));
    let log = String::from_utf8(output.stderr).unwrap();
    assert!(
        log.contains("secrets are sealed with key 2 (1 env vars)"),
        "{log}"
    );
    assert!(!socket.exists(), "{log}");
}

#[tokio::test]
async fn a_start_reseals_every_kind_of_secret_with_the_newest_key() {
    let parent = private_dir().unwrap();
    let (data, socket) = (parent.path().join("data"), parent.path().join("rakitrad"));
    let app = seal_secrets(&data, 1, true);
    write_key(&key_dir(&data), 2);

    let mut rakitrad = start_in(&data, &socket, None);
    let resealed = rakitrad
        .process
        .wait_for("rotation at start is done", PATIENCE)
        .unwrap();
    rakitrad.process.signal("TERM").unwrap();
    let (exit, log) = rakitrad.process.finish(PATIENCE).unwrap();

    assert!(exit.success(), "{exit}: {log}");
    assert!(
        resealed
            .contains("re-sealed secrets with the active key what=\"env vars\" resealed=1 key=2"),
        "{resealed}"
    );
    assert!(
        resealed
            .contains("re-sealed secrets with the active key what=\"Git tokens\" resealed=1 key=2"),
        "{resealed}"
    );
    assert!(
        resealed.contains(
            "re-sealed secrets with the active key what=\"webhook secrets\" resealed=1 key=2"
        ),
        "{resealed}"
    );
    assert!(
        resealed.contains(
            "re-sealed secrets with the active key what=\"certificate keys\" resealed=1 key=2"
        ),
        "{resealed}"
    );
    let database = Database::open(&data).unwrap();
    assert_eq!(
        database.env_key_counts().await.unwrap(),
        [(KeyId::new(2).unwrap(), 1)]
    );
    // Key 1 is no longer needed to read the value.
    let value = database
        .env_var(&keyring(&[2]), app, &token())
        .await
        .unwrap();
    assert_eq!(value.expose_secret(), "v");
    assert_eq!(
        database.git_token_key_counts().await.unwrap(),
        [(KeyId::new(2).unwrap(), 1)]
    );
    let (_, auth) = database
        .git_fetch(&keyring(&[2]), app)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(auth.unwrap().token.expose_secret(), "ghp_token");
    assert_eq!(
        database.git_webhook_key_counts().await.unwrap(),
        [(KeyId::new(2).unwrap(), 1)]
    );
    assert!(
        database
            .git_webhook(&keyring(&[2]), app)
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(
        database.certificate_key_counts().await.unwrap(),
        [(KeyId::new(2).unwrap(), 1)]
    );
    let stored = database.certificates().await.unwrap();
    let opened = database
        .certificate_key(&keyring(&[2]), stored.first().unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(opened.key.as_str(), "private key");
    database.close().await.unwrap();
}
