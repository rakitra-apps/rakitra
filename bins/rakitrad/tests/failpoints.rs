//! rakitrad's start-up and shut-down failures that no real fault can be
//! provoked for, through the failpoints (docs/dev/testing.md#fault-injection).
//! Failpoints are global to the process: these tests have this binary to
//! themselves and each holds `failpoint::serial()`.

#![cfg(feature = "failpoints")]

use std::process::ExitCode;

use rakitra_core::failpoint;
use support::run_failing;

#[cfg(test)]
mod support {
    use std::ffi::OsString;
    use std::os::unix::fs::PermissionsExt;
    use std::process::ExitCode;

    use rakitra_core::failpoint;

    /// Runs rakitrad in this process with fresh directories, the failpoint
    /// `name` armed, and returns its exit code and log.
    pub(crate) fn run_failing(name: &'static str, socket_mode: u32) -> (ExitCode, String) {
        let parent = rakitra_testkit::private_dir().unwrap();
        let socket = parent.path().join("rakitrad");
        std::fs::create_dir(&socket).unwrap();
        std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(socket_mode)).unwrap();
        let keys = parent.path().join("keys");
        std::fs::create_dir(&keys).unwrap();
        std::fs::set_permissions(&keys, std::fs::Permissions::from_mode(0o700)).unwrap();
        let key = keys.join("master-1.key");
        std::fs::write(&key, [1_u8; 32]).unwrap();
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
        let args = [
            format!("--data-dir={}", parent.path().join("data").display()),
            format!("--socket-dir={}", socket.display()),
            format!("--key-dir={}", keys.display()),
        ];
        let log = rakitra_testkit::log::capture();
        let _armed = failpoint::arm(name);
        let code = rakitrad::main_with_args(args.map(OsString::from));
        (code, log.text())
    }
}

#[test]
fn a_signal_handler_that_cannot_be_installed_stops_the_start() {
    let _serial = failpoint::serial();
    for (name, signal) in [
        ("rakitrad.sigterm", "SIGTERM"),
        ("rakitrad.sigint", "SIGINT"),
    ] {
        let (code, log) = run_failing(name, 0o700);

        assert_eq!(code, ExitCode::FAILURE, "{log}");
        assert!(
            log.contains(&format!(
                "rakitrad failed error=\"installing the {signal} handler: injected failure\""
            )),
            "{log}"
        );
    }
}

#[test]
fn an_unreadable_proc_entry_stops_the_start() {
    let _serial = failpoint::serial();
    let (code, log) = run_failing("rakitrad.proc", 0o700);

    assert_eq!(code, ExitCode::FAILURE, "{log}");
    assert!(
        log.contains("rakitrad failed error=\"reading /proc/self: injected failure\""),
        "{log}"
    );
}

#[test]
fn a_close_that_fails_after_a_failed_start_is_logged_and_the_first_error_kept() {
    let _serial = failpoint::serial();
    // A socket directory open to others makes serving fail; then closing
    // the database fails too.
    let (code, log) = run_failing("db.close", 0o755);

    assert_eq!(code, ExitCode::FAILURE, "{log}");
    assert!(
        log.contains(
            "closing the database also failed error=\"closing the database: sqlite failed: "
        ),
        "{log}"
    );
    assert!(
        log.contains("rakitrad failed error=") && log.contains("only rakitrad may use it (0700)"),
        "{log}"
    );
}
