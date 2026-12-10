//! Runs the real `rakitra-helper` binary as an unprivileged process.

#[cfg(test)]
mod support {
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};

    use rakitra_core::RequestId;
    use rakitra_ipc::helper::{HelperRequest, HelperResponse, helper_limits};
    use rakitra_ipc::{Envelope, receive, send};
    use rakitra_testkit::process::Process;
    use rakitra_testkit::{PATIENCE, PrivateDir, private_dir};
    use tokio::net::UnixStream;

    /// A running helper. Dropping it kills the process first, then removes
    /// its private parent directory.
    pub(crate) struct Helper {
        pub(crate) process: Process,
        pub(crate) socket: PathBuf,
        _parent: PrivateDir,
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
        let parent = private_dir().unwrap();
        let dir = parent.path().join("helper");
        let process = Process::spawn(&mut command(&ids(parent.uid(), parent.gid(), &dir))).unwrap();
        process
            .wait_for("rakitra-helper listening", PATIENCE)
            .unwrap();
        Helper {
            process,
            socket: dir.join("helper.sock"),
            _parent: parent,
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
use rakitra_testkit::{PATIENCE, private_dir};
use support::{command, ids, ping, start};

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
    helper.process.signal("TERM").unwrap();
    let (status, log) = helper.process.finish(PATIENCE).unwrap();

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

    helper.process.signal("INT").unwrap();
    let (status, log) = helper.process.finish(PATIENCE).unwrap();

    assert!(status.success(), "{status}: {log}");
    assert!(!helper.socket.exists());
    assert!(log.contains("SIGINT received"), "{log}");
}

#[tokio::test]
async fn helper_keeps_serving_when_nothing_reads_its_log() {
    let mut helper = start();
    helper.process.stop_reading_the_log();
    // The helper logs each request, so this answer's line closes the pipe.
    assert_eq!(ping(&helper.socket).await, HelperResponse::Pong);
    assert!(
        helper.process.wait_for_the_log_to_close(PATIENCE),
        "the log was not closed"
    );

    // These lines go to a closed pipe, which must not stop the helper.
    for _ in 0..2 {
        assert_eq!(ping(&helper.socket).await, HelperResponse::Pong);
    }
}

#[test]
fn unsafe_parent_directory_fails_with_status_1() {
    let parent = private_dir().unwrap();
    std::fs::set_permissions(parent.path(), std::fs::Permissions::from_mode(0o777)).unwrap();

    let output = command(&ids(
        parent.uid(),
        parent.gid(),
        &parent.path().join("helper"),
    ))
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
    first.process.signal("TERM").unwrap();
    let (status, log) = first.process.finish(PATIENCE).unwrap();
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
