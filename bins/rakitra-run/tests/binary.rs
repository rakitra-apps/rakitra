//! The program itself: its exit codes, as the init system sees them.

use std::process::Command;

#[cfg(test)]
fn run(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_rakitra-run"))
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn help_succeeds_and_a_missing_spec_argument_exits_with_two() {
    assert!(run(&["--help"]).status.success());
    assert_eq!(run(&[]).status.code(), Some(2));
}

#[test]
fn a_spec_that_is_not_there_is_refused_with_a_logged_reason() {
    let out = run(&["--check", "/nonexistent/web--20001.json"]);

    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("refused to launch"));
}
