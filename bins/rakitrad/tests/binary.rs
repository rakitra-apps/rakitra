//! Runs the real `rakitrad` binary as an unprivileged process.

#[cfg(test)]
mod support {
    use std::fs::{self, Permissions};
    use std::io::{BufRead, BufReader, Read, Write};
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixStream;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, ExitStatus, Stdio};
    use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
    use std::time::Duration;

    /// How long a test waits for rakitrad to log a line, answer or exit.
    const PATIENCE: Duration = Duration::from_secs(10);

    /// The connections rakitrad serves at once.
    const MAX_CONNECTIONS: usize = 64;

    /// A running rakitrad. Dropping it kills the process, so a failed test
    /// leaves nothing behind.
    pub(crate) struct Rakitrad {
        child: Child,
        lines: Option<Receiver<String>>,
        /// Disconnects when the thread that forwards the log ends, which
        /// it does once nobody reads.
        reader_done: Receiver<()>,
        pub(crate) socket: PathBuf,
        pub(crate) data: PathBuf,
        _parent: Option<tempfile::TempDir>,
    }

    impl Rakitrad {
        /// Sends a signal by name with the system's `kill`.
        pub(crate) fn signal(&self, name: &str) {
            let status = Command::new("kill")
                .args([format!("-{name}"), self.child.id().to_string()])
                .status()
                .unwrap();
            assert!(status.success());
        }

        /// Closes rakitrad's stderr pipe: stops reading the log, makes
        /// rakitrad log one line (a connection over its cap), and waits for
        /// the forwarding thread to end on it.
        pub(crate) fn close_the_log(&mut self) {
            self.lines = None;
            self.log_a_line();
            assert_eq!(
                self.reader_done.recv_timeout(PATIENCE),
                Err(RecvTimeoutError::Disconnected),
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
            drop(held);
        }

        /// Waits up to the patience for rakitrad to exit.
        pub(crate) fn exit_status(&mut self) -> ExitStatus {
            let pid = self.child.id().to_string();
            let child = &mut self.child;
            std::thread::scope(|scope| {
                let (send, exited) = mpsc::channel();
                scope.spawn(move || send.send(child.wait().unwrap()));
                exited.recv_timeout(PATIENCE).unwrap_or_else(|_| {
                    // Unblocks the waiting thread before failing.
                    let _ = Command::new("kill").args(["-KILL", &pid]).status();
                    panic!("rakitrad did not exit");
                })
            })
        }

        /// Waits for rakitrad to exit and returns its status and the rest
        /// of its log.
        pub(crate) fn finish(&mut self) -> (ExitStatus, String) {
            let mut log = String::new();
            let lines = self.lines.as_ref().unwrap();
            loop {
                match lines.recv_timeout(PATIENCE) {
                    Ok(line) => log.push_str(&line),
                    Err(RecvTimeoutError::Disconnected) => break,
                    Err(RecvTimeoutError::Timeout) => panic!("rakitrad did not exit: {log}"),
                }
            }
            (self.child.wait().unwrap(), log)
        }
    }

    impl Drop for Rakitrad {
        fn drop(&mut self) {
            // Fails only when rakitrad has exited already, which is fine.
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    /// A private parent directory.
    pub(crate) fn parent() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), Permissions::from_mode(0o700)).unwrap();
        dir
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
        let parent = parent();
        let (data, socket) = (parent.path().join("data"), parent.path().join("rakitrad"));
        start_in(&data, &socket, Some(parent))
    }

    /// Starts rakitrad with these directories and returns once it listens.
    pub(crate) fn start_in(
        data: &Path,
        socket_dir: &Path,
        parent: Option<tempfile::TempDir>,
    ) -> Rakitrad {
        let mut child = command(&dirs(data, socket_dir)).spawn().unwrap();
        let stderr = BufReader::new(child.stderr.take().unwrap());
        // A thread forwards the log, so waiting for a line can time out.
        let (send, lines) = mpsc::channel();
        let (done, reader_done) = mpsc::channel::<()>();
        std::thread::spawn(move || {
            // Dropped when the thread ends, which the receiver sees.
            let _done = done;
            for line in stderr.lines() {
                let Ok(line) = line else { break };
                if send.send(line + "\n").is_err() {
                    break;
                }
            }
        });
        let rakitrad = Rakitrad {
            child,
            lines: Some(lines),
            reader_done,
            socket: socket_dir.join("api.sock"),
            data: data.to_owned(),
            _parent: parent,
        };
        loop {
            let line = rakitrad
                .lines
                .as_ref()
                .unwrap()
                .recv_timeout(PATIENCE)
                .expect("rakitrad exited or stalled before listening");
            if line.contains("rakitrad listening") {
                return rakitrad;
            }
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

use support::{command, dirs, get, parent, start, start_in};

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
    rakitrad.signal("TERM");
    let (exit, log) = rakitrad.finish();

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

    rakitrad.signal("INT");
    let (exit, log) = rakitrad.finish();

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
    rakitrad.signal("TERM");
    let exit = rakitrad.exit_status();

    assert!(exit.success(), "{exit}");
    assert!(!rakitrad.socket.exists());
}

#[test]
fn an_open_socket_directory_fails_with_status_1() {
    let parent = parent();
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
    let other = parent();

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
    first.signal("TERM");
    let (exit, log) = first.finish();
    assert!(exit.success(), "{exit}: {log}");
}

#[test]
fn a_restart_reuses_the_database_and_the_directories() {
    let parent = parent();
    let (data, socket) = (parent.path().join("data"), parent.path().join("rakitrad"));
    for _ in 0..2 {
        let mut rakitrad = start_in(&data, &socket, None);
        assert_eq!(get(&rakitrad.socket, "/v1/health").0, "HTTP/1.1 200 OK");
        rakitrad.signal("TERM");
        let (exit, log) = rakitrad.finish();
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
