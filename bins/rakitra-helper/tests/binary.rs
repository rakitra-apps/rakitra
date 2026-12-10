//! Runs the real `rakitra-helper` binary as an unprivileged process.

#[cfg(test)]
mod support {
    use std::fs::{self, Permissions};
    use std::io::{BufRead, BufReader};
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, ExitStatus, Stdio};
    use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
    use std::time::Duration;

    use rakitra_core::RequestId;
    use rakitra_ipc::helper::{HelperRequest, HelperResponse, helper_limits};
    use rakitra_ipc::{Envelope, receive, send};
    use tokio::net::UnixStream;

    /// How long a test waits for the helper to log a line or exit.
    const PATIENCE: Duration = Duration::from_secs(10);

    /// A running helper. Dropping it kills the process, so a failed test
    /// leaves nothing behind.
    pub(crate) struct Helper {
        child: Child,
        lines: Option<Receiver<String>>,
        /// Disconnects when the thread that forwards the log ends, which
        /// it does once nobody reads.
        reader_done: Receiver<()>,
        pub(crate) socket: PathBuf,
        _parent: tempfile::TempDir,
    }

    impl Helper {
        /// Sends a signal by name with the system's `kill`.
        pub(crate) fn signal(&self, name: &str) {
            let status = Command::new("kill")
                .args([format!("-{name}"), self.child.id().to_string()])
                .status()
                .unwrap();
            assert!(status.success());
        }

        /// Stops reading the log, so the helper's stderr pipe closes at its
        /// next line.
        pub(crate) fn stop_reading_the_log(&mut self) {
            self.lines = None;
        }

        /// Waits until the forwarding thread has ended, which closes the
        /// read end of the helper's stderr pipe.
        pub(crate) fn wait_for_the_log_to_close(&self) {
            assert_eq!(
                self.reader_done.recv_timeout(PATIENCE),
                Err(RecvTimeoutError::Disconnected),
                "the log was not closed"
            );
        }

        /// Waits for the helper to exit and returns its status and the rest
        /// of its log.
        pub(crate) fn finish(&mut self) -> (ExitStatus, String) {
            let mut log = String::new();
            let lines = self.lines.as_ref().unwrap();
            loop {
                match lines.recv_timeout(PATIENCE) {
                    Ok(line) => log.push_str(&line),
                    Err(RecvTimeoutError::Disconnected) => break,
                    Err(RecvTimeoutError::Timeout) => panic!("the helper did not exit: {log}"),
                }
            }
            (self.child.wait().unwrap(), log)
        }
    }

    impl Drop for Helper {
        fn drop(&mut self) {
            // Fails only when the helper has exited already, which is fine.
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    /// A private parent directory and this process's uid and gid.
    pub(crate) fn parent() -> (tempfile::TempDir, u32, u32) {
        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), Permissions::from_mode(0o700)).unwrap();
        let meta = fs::metadata(dir.path()).unwrap();
        (dir, meta.uid(), meta.gid())
    }

    pub(crate) fn command(args: &[String]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_rakitra-helper"));
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    pub(crate) fn ids(uid: u32, gid: u32, dir: &Path) -> Vec<String> {
        vec![
            "--allowed-uid".to_owned(),
            uid.to_string(),
            "--allowed-gid".to_owned(),
            gid.to_string(),
            "--socket-dir".to_owned(),
            dir.display().to_string(),
        ]
    }

    /// Starts the helper and returns once it logs that it is listening.
    pub(crate) fn start() -> Helper {
        let (parent, uid, gid) = parent();
        let dir = parent.path().join("helper");
        let mut child = command(&ids(uid, gid, &dir)).spawn().unwrap();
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
        let helper = Helper {
            child,
            lines: Some(lines),
            reader_done,
            socket: dir.join("helper.sock"),
            _parent: parent,
        };
        loop {
            let line = helper
                .lines
                .as_ref()
                .unwrap()
                .recv_timeout(PATIENCE)
                .expect("the helper exited or stalled before listening");
            if line.contains("rakitra-helper listening") {
                return helper;
            }
        }
    }

    pub(crate) async fn ping(socket: &Path) -> HelperResponse {
        let mut stream = UnixStream::connect(socket).await.unwrap();
        send(
            &mut stream,
            &Envelope::new(RequestId::generate(), HelperRequest::Ping),
            helper_limits(),
        )
        .await
        .unwrap();
        receive::<_, HelperResponse>(&mut stream, helper_limits())
            .await
            .unwrap()
            .into_body()
    }
}

use std::os::unix::fs::{MetadataExt, PermissionsExt};

use rakitra_ipc::helper::HelperResponse;
use support::{command, ids, parent, ping, start};

#[tokio::test]
async fn helper_answers_and_stops_cleanly_on_sigterm() {
    let mut helper = start();
    let dir = helper.socket.parent().unwrap().to_owned();

    assert_eq!(ping(&helper.socket).await, HelperResponse::Pong);
    assert_eq!(std::fs::metadata(&dir).unwrap().mode() & 0o7777, 0o750);
    assert_eq!(
        std::fs::metadata(&helper.socket).unwrap().mode() & 0o7777,
        0o660
    );
    helper.signal("TERM");
    let (status, log) = helper.finish();

    assert!(status.success(), "{status}: {log}");
    assert!(!helper.socket.exists(), "the socket must be removed");
    assert!(
        log.contains("SIGTERM received") && log.contains("rakitra-helper stopped"),
        "{log}"
    );
}

#[tokio::test]
async fn helper_stops_cleanly_on_sigint() {
    let mut helper = start();

    helper.signal("INT");
    let (status, log) = helper.finish();

    assert!(status.success(), "{status}: {log}");
    assert!(!helper.socket.exists());
    assert!(log.contains("SIGINT received"), "{log}");
}

#[tokio::test]
async fn helper_keeps_serving_when_nothing_reads_its_log() {
    let mut helper = start();
    helper.stop_reading_the_log();
    // The helper logs each request, so this answer's line closes the pipe.
    assert_eq!(ping(&helper.socket).await, HelperResponse::Pong);
    helper.wait_for_the_log_to_close();

    // These lines go to a closed pipe, which must not stop the helper.
    for _ in 0..2 {
        assert_eq!(ping(&helper.socket).await, HelperResponse::Pong);
    }
}

#[test]
fn unsafe_parent_directory_fails_with_status_1() {
    let (parent, uid, gid) = parent();
    std::fs::set_permissions(parent.path(), std::fs::Permissions::from_mode(0o777)).unwrap();

    let output = command(&ids(uid, gid, &parent.path().join("helper")))
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(1));
    let log = String::from_utf8(output.stderr).unwrap();
    assert!(
        log.contains("rakitra-helper failed") && log.contains("writable by group or others"),
        "{log}"
    );
}

#[test]
fn bad_arguments_fail_with_status_2_and_say_why() {
    let output = command(&["--allowed-uid".to_owned(), "x".to_owned()])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(2));
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("invalid value 'x' for '--allowed-uid <UID>'")
    );
}

#[test]
fn version_prints_the_package_version() {
    let output = command(&["--version".to_owned()]).output().unwrap();

    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        format!("rakitra-helper {}\n", env!("CARGO_PKG_VERSION"))
    );
}

#[tokio::test]
async fn second_helper_on_the_same_directory_fails_and_leaves_the_first_alone() {
    let mut first = start();
    let dir = first.socket.parent().unwrap().to_owned();
    let meta = std::fs::metadata(&dir).unwrap();

    let output = command(&ids(meta.uid(), meta.gid(), &dir))
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(1));
    let log = String::from_utf8(output.stderr).unwrap();
    assert!(
        log.contains("another rakitra-helper is already serving"),
        "{log}"
    );
    assert_eq!(ping(&first.socket).await, HelperResponse::Pong);
    first.signal("TERM");
    let (status, log) = first.finish();
    assert!(status.success(), "{status}: {log}");
}

#[test]
fn relative_socket_dir_fails_with_status_2() {
    let output = command(&ids(1, 1, std::path::Path::new("run/helper")))
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(2));
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("must be an absolute path")
    );
}
