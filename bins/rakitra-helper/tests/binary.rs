//! Runs the real `rakitra-helper` binary as an unprivileged process.

#[cfg(test)]
mod support {
    use std::fs::{self, Permissions};
    use std::io::{BufRead, BufReader, Read};
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::path::{Path, PathBuf};
    use std::process::{Child, ChildStderr, Command, Stdio};

    use rakitra_core::RequestId;
    use rakitra_ipc::helper::{HelperRequest, HelperResponse, helper_limits};
    use rakitra_ipc::{Envelope, receive, send};
    use tokio::net::UnixStream;

    pub(crate) struct Helper {
        pub(crate) child: Child,
        pub(crate) stderr: BufReader<ChildStderr>,
        pub(crate) socket: PathBuf,
        pub(crate) _parent: tempfile::TempDir,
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
        let mut stderr = BufReader::new(child.stderr.take().unwrap());
        let mut line = String::new();
        while !line.contains("rakitra-helper listening") {
            line.clear();
            assert_ne!(
                stderr.read_line(&mut line).unwrap(),
                0,
                "the helper exited before listening"
            );
        }
        Helper {
            child,
            stderr,
            socket: dir.join("helper.sock"),
            _parent: parent,
        }
    }

    /// Sends a signal by name with the system's `kill`.
    pub(crate) fn signal(child: &Child, name: &str) {
        let status = Command::new("kill")
            .args([format!("-{name}"), child.id().to_string()])
            .status()
            .unwrap();
        assert!(status.success());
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

    pub(crate) fn rest_of(mut stderr: BufReader<ChildStderr>) -> String {
        let mut text = String::new();
        stderr.read_to_string(&mut text).unwrap();
        text
    }
}

use std::os::unix::fs::{MetadataExt, PermissionsExt};

use rakitra_ipc::helper::HelperResponse;
use support::{command, ids, parent, ping, rest_of, signal, start};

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
    signal(&helper.child, "TERM");
    let status = helper.child.wait().unwrap();

    assert!(status.success(), "{status}");
    assert!(!helper.socket.exists(), "the socket must be removed");
    let log = rest_of(helper.stderr);
    assert!(
        log.contains("SIGTERM received") && log.contains("rakitra-helper stopped"),
        "{log}"
    );
}

#[tokio::test]
async fn helper_stops_cleanly_on_sigint() {
    let mut helper = start();

    signal(&helper.child, "INT");
    let status = helper.child.wait().unwrap();

    assert!(status.success(), "{status}");
    assert!(!helper.socket.exists());
    assert!(rest_of(helper.stderr).contains("SIGINT received"));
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
        "rakitra-helper 0.0.0\n"
    );
}
