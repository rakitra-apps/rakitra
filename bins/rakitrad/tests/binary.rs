//! Runs the real `rakitrad` binary as an unprivileged process.

#[cfg(test)]
mod support {
    use std::io::{Read, Write};
    use std::net::Shutdown;
    use std::os::unix::net::UnixStream;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};

    use rakitra_testkit::process::Process;
    use rakitra_testkit::{PATIENCE, PrivateDir, private_dir};

    /// The connections rakitrad serves at once.
    const MAX_CONNECTIONS: usize = 64;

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

    pub(crate) fn dirs(data: &Path, socket: &Path) -> Vec<String> {
        vec![
            format!("--data-dir={}", data.display()),
            format!("--socket-dir={}", socket.display()),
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
        let process = Process::spawn(&mut command(&dirs(data, socket_dir))).unwrap();
        process.wait_for("rakitrad listening", PATIENCE).unwrap();
        Rakitrad {
            process,
            socket: socket_dir.join("api.sock"),
            data: data.to_owned(),
            _parent: parent,
        }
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

use rakitra_testkit::{PATIENCE, private_dir};
use support::{command, dirs, get, start, start_in};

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
        0o600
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
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(1));
    let log = String::from_utf8(output.stderr).unwrap();
    assert!(
        log.contains("rakitrad failed") && log.contains("only rakitrad may use it (0700)"),
        "{log}"
    );
}

#[test]
fn a_second_rakitrad_fails_and_leaves_the_first_alone() {
    let mut first = start();
    let other = private_dir().unwrap();

    // The same database: refused by the data directory's lock.
    let same_data = command(&dirs(&first.data, &other.path().join("rakitrad")))
        .output()
        .unwrap();
    // The same socket: refused by the socket directory's lock.
    let same_socket = command(&dirs(
        &other.path().join("data"),
        first.socket.parent().unwrap(),
    ))
    .output()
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
    let output = command(&["--listen=0.0.0.0:80".to_owned()])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(2));
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("unexpected argument '--listen'")
    );
}

#[test]
fn version_prints_the_package_version() {
    let output = command(&["--version".to_owned()]).output().unwrap();

    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        format!("rakitrad {}\n", env!("CARGO_PKG_VERSION"))
    );
}
