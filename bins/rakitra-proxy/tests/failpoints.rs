//! The proxy's start-up failures that no real fault can be provoked for,
//! through the failpoints (docs/dev/testing.md#fault-injection). Failpoints
//! are global to the process: these tests have this binary to themselves
//! and each holds `failpoint::serial()`.

#![cfg(feature = "failpoints")]

use std::process::ExitCode;

use rakitra_core::failpoint;
use support::run_failing;

#[cfg(test)]
mod support {
    use std::ffi::OsString;
    use std::process::ExitCode;

    use rakitra_core::failpoint;

    /// Runs the proxy in this process with fresh directories, the failpoint
    /// `name` armed, and returns its exit code and log.
    pub(crate) fn run_failing(name: &'static str) -> (ExitCode, String) {
        let parent = rakitra_testkit::private_dir().unwrap();
        let args = [
            format!("--allowed-uid={}", parent.uid()),
            format!("--socket-dir={}", parent.path().join("proxy").display()),
            format!("--state-dir={}", parent.path().join("state").display()),
            "--listen=127.0.0.1:0".to_owned(),
            "--listen-tls=127.0.0.1:0".to_owned(),
        ];
        let log = rakitra_testkit::log::capture();
        let _armed = failpoint::arm(name);
        let code = rakitra_proxy::main_with_args(args.map(OsString::from));
        (code, log.text())
    }
}

#[test]
fn a_signal_handler_that_cannot_be_installed_stops_the_start() {
    let _serial = failpoint::serial();
    for (name, signal) in [("proxy.sigterm", "SIGTERM"), ("proxy.sigint", "SIGINT")] {
        let (code, log) = run_failing(name);

        assert_eq!(code, ExitCode::FAILURE, "{log}");
        assert!(
            log.contains(&format!(
                "rakitra-proxy failed error=\"installing the {signal} handler: injected failure\""
            )),
            "{log}"
        );
    }
}

#[test]
fn an_unreadable_proc_entry_stops_the_start() {
    let _serial = failpoint::serial();
    let (code, log) = run_failing("proxy.proc");

    assert_eq!(code, ExitCode::FAILURE, "{log}");
    assert!(
        log.contains("rakitra-proxy failed error=\"reading /proc/self: injected failure\""),
        "{log}"
    );
}
