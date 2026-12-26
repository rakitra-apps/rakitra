//! Runs `rakitra-budget bridge` against a real `rakitra bridge` (its own
//! `serve-rakitra` fixture), in the namespace the tool makes, and against
//! programs that misbehave.

#[cfg(test)]
mod support {
    use std::process::{Command, Output};

    /// The budget tool, which is also the `rakitra` fixture.
    pub(crate) const TOOL: &str = env!("CARGO_BIN_EXE_rakitra-budget");

    /// A budget no debug build of the fixture can exceed.
    pub(crate) const ROOMY: &str = "1000000";

    /// A short patience makes a broken readiness check fail fast.
    pub(crate) const PATIENCE_MS: &str = "3000";

    /// What one run printed and how it exited.
    pub(crate) struct Run {
        pub(crate) code: Option<i32>,
        pub(crate) stdout: String,
        pub(crate) stderr: String,
    }

    pub(crate) fn run(args: &[&str]) -> Run {
        let Output {
            status,
            stdout,
            stderr,
        } = Command::new(TOOL).args(args).output().unwrap();
        Run {
            code: status.code(),
            stdout: String::from_utf8(stdout).unwrap(),
            stderr: String::from_utf8(stderr).unwrap(),
        }
    }

    /// Measures `program args…` with roomy budgets.
    pub(crate) fn measure(program_and_args: &[&str]) -> Run {
        let mut args = vec![
            "bridge",
            "--patience-ms",
            PATIENCE_MS,
            "--max-rss-kib",
            ROOMY,
            "--max-size-kib",
            ROOMY,
        ];
        args.extend_from_slice(program_and_args);
        run(&args)
    }
}

use std::os::unix::fs::PermissionsExt;

use support::{PATIENCE_MS, ROOMY, TOOL, measure, run};

#[test]
fn real_bridge_within_a_roomy_budget_passes() {
    let result = measure(&[TOOL, "serve-rakitra"]);

    assert_eq!(result.code, Some(0), "{}", result.stdout);
    assert!(
        result.stdout.starts_with("rakitra bridge "),
        "{}",
        result.stdout
    );
    assert!(
        result
            .stdout
            .contains("load: 512 pieces of 64 KiB echoed through it\n"),
        "{}",
        result.stdout
    );
    assert!(
        result.stdout.ends_with("within budget\n"),
        "{}",
        result.stdout
    );
}

#[test]
fn default_budgets_are_four_mib_of_rss_and_six_mib_of_binary() {
    // A debug build of the fixture is far larger than 6 MiB.
    let result = run(&[
        "bridge",
        "--patience-ms",
        PATIENCE_MS,
        TOOL,
        "serve-rakitra",
    ]);

    assert_eq!(result.code, Some(1), "{}", result.stdout);
    assert!(result.stdout.contains("   8192\n"), "{}", result.stdout);
    assert!(result.stdout.contains("   4096\n"), "{}", result.stdout);
    assert!(
        result.stdout.contains("over budget: binary size "),
        "{}",
        result.stdout
    );
    assert!(
        result.stdout.contains(" KiB > 8192 KiB"),
        "{}",
        result.stdout
    );
}

#[test]
fn rss_over_the_budget_fails_with_both_figures() {
    let result = run(&[
        "bridge",
        "--patience-ms",
        PATIENCE_MS,
        "--max-size-kib",
        ROOMY,
        "--max-rss-kib",
        "1",
        TOOL,
        "serve-rakitra",
    ]);

    assert_eq!(result.code, Some(1), "{}", result.stdout);
    assert!(result.stdout.contains("idle RSS "), "{}", result.stdout);
    assert!(result.stdout.contains(" KiB > 1 KiB"), "{}", result.stdout);
}

#[test]
fn program_that_exits_before_it_connects_fails_with_its_log() {
    let result = measure(&["/bin/sh", "-c", "echo 'no socket for me' >&2; exit 3"]);

    assert_eq!(result.code, Some(1), "{}", result.stdout);
    assert!(
        result.stdout.contains("exited before it was ready"),
        "{}",
        result.stdout
    );
    assert!(
        result.stdout.contains("no socket for me"),
        "{}",
        result.stdout
    );
}

#[test]
fn program_that_never_connects_fails_after_the_patience() {
    let result = measure(&["/bin/sh", "-c", "exec tail -f /dev/null"]);

    assert_eq!(result.code, Some(1), "{}", result.stdout);
    assert!(
        result.stdout.contains("was not ready after 3s"),
        "{}",
        result.stdout
    );
}

#[test]
fn bridge_that_sends_nothing_back_fails() {
    // The bridge's stdout is closed: it connects, then cannot pass anything on.
    let result = measure(&["/bin/sh", "-c", r#"exec "$0" serve-rakitra "$1" >&-"#, TOOL]);

    assert_eq!(result.code, Some(1), "{}", result.stdout);
    assert!(
        result
            .stdout
            .contains("the bridge answered none of the requests"),
        "{}",
        result.stdout
    );
}

#[test]
fn bridge_that_fails_after_connecting_shows_its_log() {
    // Every write to its stdout fails: it connects, then exits saying why.
    let result = measure(&[
        "/bin/sh",
        "-c",
        r#"exec "$0" serve-rakitra "$1" >/dev/full"#,
        TOOL,
    ]);

    assert_eq!(result.code, Some(1), "{}", result.stdout);
    assert!(
        result.stdout.contains("exited before it was ready")
            && result.stdout.contains("cannot write to stdout"),
        "{}",
        result.stdout
    );
}

#[test]
fn bridge_that_sends_part_back_fails() {
    let result = measure(&[
        "/bin/sh",
        "-c",
        r#""$0" serve-rakitra "$1" | dd bs=64k count=100000 iflag=count_bytes status=none"#,
        TOOL,
    ]);

    assert_eq!(result.code, Some(1), "{}", result.stdout);
    assert!(
        result
            .stdout
            .contains("unexpected answer from the bridge: 1 of 512 pieces came back intact"),
        "{}",
        result.stdout
    );
}

#[test]
fn program_that_cannot_run_fails_with_why() {
    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("not-a-program");
    std::fs::write(&program, "plain text").unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o600)).unwrap();

    let result = measure(&[program.to_str().unwrap()]);

    assert_eq!(result.code, Some(1), "{}", result.stdout);
    assert!(result.stdout.contains("running "), "{}", result.stdout);
    assert!(
        result.stdout.contains("ermission denied"),
        "{}",
        result.stdout
    );
}

#[test]
fn missing_program_fails() {
    let result = measure(&["/nonexistent/rakitra"]);

    assert_eq!(result.code, Some(1), "{}", result.stdout);
    assert!(
        result.stdout.contains("reading /nonexistent/rakitra"),
        "{}",
        result.stdout
    );
}

#[test]
fn entering_outside_a_namespace_fails_at_the_first_mount() {
    let dir = tempfile::tempdir().unwrap();

    let result = run(&["enter-bridge", dir.path().to_str().unwrap(), "/bin/true"]);

    assert_eq!(result.code, Some(1));
    assert!(
        result
            .stderr
            .contains("mounting a tmpfs on /run: mount ended with "),
        "{}",
        result.stderr
    );
}

#[test]
fn entering_with_a_missing_socket_directory_fails_before_mounting() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing");

    let result = run(&["enter-bridge", missing.to_str().unwrap(), "/bin/true"]);

    assert_eq!(result.code, Some(1));
    assert!(
        result.stderr.contains("opening ") && result.stderr.contains("missing"),
        "{}",
        result.stderr
    );
}

#[test]
fn a_socket_already_in_the_way_fails_before_starting() {
    let dir = tempfile::tempdir().unwrap();
    let _taken = std::os::unix::net::UnixListener::bind(dir.path().join("api.sock")).unwrap();

    let result = run(&[
        "bridge",
        "--patience-ms",
        PATIENCE_MS,
        "--socket-dir",
        dir.path().to_str().unwrap(),
        TOOL,
        "serve-rakitra",
    ]);

    assert_eq!(result.code, Some(1), "{}", result.stdout);
    assert!(
        result.stdout.contains("binding the echo socket"),
        "{}",
        result.stdout
    );
}

#[test]
fn a_socket_directory_that_is_a_file_fails_before_starting() {
    let file = tempfile::NamedTempFile::new().unwrap();

    let result = run(&[
        "bridge",
        "--patience-ms",
        PATIENCE_MS,
        "--socket-dir",
        file.path().to_str().unwrap(),
        TOOL,
        "serve-rakitra",
    ]);

    assert_eq!(result.code, Some(1), "{}", result.stdout);
    assert!(
        result.stdout.contains("creating the socket directory"),
        "{}",
        result.stdout
    );
}

#[test]
fn bridge_that_stops_after_the_probe_answers_none_of_the_load() {
    // The first five bytes (the probe) come back, then nothing.
    let result = measure(&[
        "/bin/sh",
        "-c",
        r#""$0" serve-rakitra "$1" | head -c 5"#,
        TOOL,
    ]);

    assert_eq!(result.code, Some(1), "{}", result.stdout);
    assert!(
        result
            .stdout
            .contains("the bridge answered none of the requests"),
        "{}",
        result.stdout
    );
}

#[test]
fn bridge_that_never_echoes_is_not_ready() {
    // It connects and keeps running, but its answers go nowhere; fd 3
    // keeps the measured stdout open.
    let result = measure(&[
        "/bin/sh",
        "-c",
        r#"exec 3>&1; exec "$0" serve-rakitra "$1" >/dev/null"#,
        TOOL,
    ]);

    assert_eq!(result.code, Some(1), "{}", result.stdout);
    assert!(
        result.stdout.contains("was not ready after 3s"),
        "{}",
        result.stdout
    );
}

#[test]
fn bridge_that_answers_the_probe_with_other_bytes_answers_none() {
    // Five wrong bytes come back before the bridge connects; its own
    // answers go nowhere, and fd 3 keeps the measured stdout open.
    let result = measure(&[
        "/bin/sh",
        "-c",
        r#"exec 3>&1; printf XXXXX; exec "$0" serve-rakitra "$1" >/dev/null"#,
        TOOL,
    ]);

    assert_eq!(result.code, Some(1), "{}", result.stdout);
    assert!(
        result
            .stdout
            .contains("the bridge answered none of the requests"),
        "{}",
        result.stdout
    );
}
