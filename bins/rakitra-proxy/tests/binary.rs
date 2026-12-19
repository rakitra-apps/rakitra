//! Runs the real `rakitra-proxy` binary as an unprivileged process.

#[cfg(test)]
mod support {
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};

    use rakitra_core::RequestId;
    use rakitra_ipc::proxy::{ProxyRequest, ProxyResponse, RouteTable, proxy_limits};
    use rakitra_ipc::{Envelope, receive, send};
    use rakitra_testkit::process::Process;
    use rakitra_testkit::{PATIENCE, PrivateDir, private_dir};
    use tokio::net::UnixStream;

    /// A running proxy. Dropping it kills the process first, then removes
    /// its private parent directory.
    pub(crate) struct Proxy {
        pub(crate) process: Process,
        pub(crate) socket: PathBuf,
        pub(crate) parent: PrivateDir,
    }

    pub(crate) fn command(args: &[String]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_rakitra-proxy"));
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    pub(crate) fn args(uid: u32, parent: &Path) -> Vec<String> {
        vec![
            format!("--allowed-uid={uid}"),
            format!("--socket-dir={}", parent.join("proxy").display()),
            format!("--state-dir={}", parent.join("state").display()),
            "--listen=127.0.0.1:0".to_owned(),
            "--listen-tls=127.0.0.1:0".to_owned(),
        ]
    }

    /// Starts the proxy in `parent` and returns once it logs that it is
    /// listening.
    pub(crate) fn start_in(parent: PrivateDir) -> Proxy {
        let process = Process::spawn(&mut command(&args(parent.uid(), parent.path()))).unwrap();
        process
            .wait_for("rakitra-proxy listening", PATIENCE)
            .unwrap();
        Proxy {
            process,
            socket: parent.path().join("proxy/proxy.sock"),
            parent,
        }
    }

    pub(crate) fn start() -> Proxy {
        start_in(private_dir().unwrap())
    }

    pub(crate) async fn ask(socket: &Path, request: ProxyRequest) -> ProxyResponse {
        let mut stream = UnixStream::connect(socket).await.unwrap();
        send(
            &mut stream,
            &Envelope::new(RequestId::generate(), request),
            proxy_limits(),
        )
        .await
        .unwrap();
        receive::<_, ProxyResponse>(&mut stream, proxy_limits())
            .await
            .unwrap()
            .into_body()
    }

    pub(crate) fn table(revision: u64) -> RouteTable {
        serde_json::from_str(&format!(
            r#"{{"revision":{revision},"routes":[{{"app_id":"01890a5d-ac96-774b-bcce-b302099a{revision:04x}","host":"example.com","path_prefix":"/","strip_prefix":false,"upstreams":[{{"loopback":20000}}]}}]}}"#
        ))
        .unwrap()
    }
}

use std::os::unix::fs::PermissionsExt;

use rakitra_ipc::proxy::{ProxyRequest, ProxyResponse};
use rakitra_testkit::{PATIENCE, private_dir};
use support::{args, ask, command, start, start_in, table};

#[tokio::test]
async fn a_table_survives_a_restart_and_the_proxy_stops_cleanly() {
    let mut proxy = start();
    assert_eq!(
        ask(&proxy.socket, ProxyRequest::Status).await,
        ProxyResponse::Status {
            revision: None,
            routes: 0
        }
    );
    assert_eq!(
        ask(&proxy.socket, ProxyRequest::ApplyRoutes(table(2))).await,
        ProxyResponse::Applied {
            revision: 2,
            changed: true
        }
    );
    proxy.process.signal("TERM").unwrap();
    let (status, log) = proxy.process.finish(PATIENCE).unwrap();
    assert!(status.success(), "{status}: {log}");
    assert!(!proxy.socket.exists(), "the socket must be removed");
    assert!(
        log.contains("SIGTERM received") && log.contains("rakitra-proxy stopped"),
        "{log}"
    );

    let mut again = start_in(proxy.parent);

    assert_eq!(
        ask(&again.socket, ProxyRequest::Status).await,
        ProxyResponse::Status {
            revision: Some(2),
            routes: 1
        }
    );
    again.process.signal("INT").unwrap();
    let (status, log) = again.process.finish(PATIENCE).unwrap();
    assert!(status.success(), "{status}: {log}");
    assert!(log.contains("SIGINT received"), "{log}");
}

#[tokio::test]
async fn the_proxy_keeps_serving_when_nothing_reads_its_log() {
    let mut proxy = start();
    proxy.process.stop_reading_the_log();
    // Applying a table is logged, so this answer's line closes the pipe.
    ask(&proxy.socket, ProxyRequest::ApplyRoutes(table(1))).await;
    assert!(
        proxy.process.wait_for_the_log_to_close(PATIENCE),
        "the log was not closed"
    );

    // These lines go to a closed pipe, which must not stop the proxy.
    for revision in 2..4 {
        assert_eq!(
            ask(&proxy.socket, ProxyRequest::ApplyRoutes(table(revision))).await,
            ProxyResponse::Applied {
                revision,
                changed: true
            }
        );
    }
}

#[tokio::test]
async fn a_second_proxy_on_the_same_directory_fails_and_leaves_the_first_alone() {
    let mut first = start();

    let output = command(&args(first.parent.uid(), first.parent.path()))
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(1));
    let log = String::from_utf8(output.stderr).unwrap();
    assert!(
        log.contains("another rakitra-proxy is already serving"),
        "{log}"
    );
    assert_eq!(
        ask(&first.socket, ProxyRequest::Status).await,
        ProxyResponse::Status {
            revision: None,
            routes: 0
        }
    );
    first.process.signal("TERM").unwrap();
    let (status, log) = first.process.finish(PATIENCE).unwrap();
    assert!(status.success(), "{status}: {log}");
}

#[test]
fn an_unsafe_parent_directory_fails_with_status_1() {
    let parent = private_dir().unwrap();
    std::fs::set_permissions(parent.path(), std::fs::Permissions::from_mode(0o777)).unwrap();

    let output = command(&args(parent.uid(), parent.path()))
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(1));
    let log = String::from_utf8(output.stderr).unwrap();
    assert!(
        log.contains("rakitra-proxy failed") && log.contains("writable by group or others"),
        "{log}"
    );
}

#[test]
fn bad_arguments_fail_with_status_2_and_say_why() {
    for (given, says) in [
        (
            "--allowed-uid=x",
            "invalid value 'x' for '--allowed-uid <UID>'",
        ),
        ("--allowed-uid=0", "0 is not in 1..=4294967294"),
    ] {
        let output = command(&[given.to_owned()]).output().unwrap();

        assert_eq!(output.status.code(), Some(2), "{given}");
        let log = String::from_utf8(output.stderr).unwrap();
        assert!(log.contains(says), "{log}");
    }
}

#[test]
fn version_prints_the_package_version() {
    let output = command(&["--version".to_owned()]).output().unwrap();

    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        format!("rakitra-proxy {}\n", env!("CARGO_PKG_VERSION"))
    );
}
