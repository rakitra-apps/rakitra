//! Runs `rakitra-budget h2spec` on a real proxy (its own `serve-proxy`
//! fixture) with scripts in place of h2spec.

#[cfg(test)]
mod support {
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Output};

    /// The budget tool, which is also the proxy fixture.
    pub(crate) const TOOL: &str = env!("CARGO_BIN_EXE_rakitra-budget");

    /// Runs the HTTP/2 check with `checker` on the proxy `program args…`.
    pub(crate) fn check(checker: &Path, program: &[&str]) -> Output {
        Command::new(TOOL)
            .args(["h2spec", "--patience-ms", "30000", "--checker"])
            .arg(checker)
            .args(program)
            .output()
            .unwrap()
    }

    /// A checker that runs `script` in bash.
    pub(crate) fn checker(dir: &Path, script: &str) -> PathBuf {
        let path = dir.join("h2spec");
        std::fs::write(&path, format!("#!/bin/bash\n{script}\n")).unwrap();
        std::fs::set_permissions(&path, PermissionsExt::from_mode(0o700)).unwrap();
        path
    }

    pub(crate) fn text(bytes: &[u8]) -> &str {
        std::str::from_utf8(bytes).unwrap()
    }
}

use std::path::Path;
use std::process::Command;

use support::{TOOL, check, checker, text};

#[test]
fn the_checker_reaches_the_proxy_by_the_name_of_its_certificate() {
    let dir = tempfile::tempdir().unwrap();
    // An open connection to --host and --port, by name, proves both.
    let script = r#"echo "$1 $2 $3 ${@:5}"; exec 3<>"/dev/tcp/$2/$4" && echo connected"#;

    let result = check(&checker(dir.path(), script), &[TOOL, "serve-proxy"]);

    assert_eq!(
        (result.status.code(), text(&result.stdout)),
        (
            Some(0),
            "--host app.example --port --tls --insecure --strict\nconnected\n"
        ),
        "{}",
        text(&result.stderr)
    );
}

#[test]
fn a_checker_that_finds_a_fault_fails_the_run() {
    let dir = tempfile::tempdir().unwrap();

    let result = check(
        &checker(dir.path(), "echo '1 failed'; exit 3"),
        &[TOOL, "serve-proxy"],
    );

    assert_eq!(
        (result.status.code(), text(&result.stdout)),
        (Some(1), "1 failed\nh2spec ended with exit status: 3\n")
    );
}

#[test]
fn a_missing_checker_fails_the_run_with_its_path() {
    let result = check(Path::new("/nonexistent/h2spec"), &[TOOL, "serve-proxy"]);

    assert_eq!(result.status.code(), Some(1));
    assert!(
        text(&result.stderr).contains("running /nonexistent/h2spec: No such file"),
        "{}",
        text(&result.stderr)
    );
}

#[test]
fn a_program_that_is_no_proxy_fails_before_the_checker_runs() {
    let dir = tempfile::tempdir().unwrap();

    let result = check(&checker(dir.path(), "echo ran"), &["true"]);
    let missing = check(&checker(dir.path(), "echo ran"), &["/nonexistent/proxy"]);

    for result in [result, missing] {
        assert_eq!(result.status.code(), Some(1));
        let out = text(&result.stdout);
        assert!(out.starts_with("h2spec could not run: "), "{out}");
        assert!(!out.contains("ran\n"), "{out}");
    }
}

#[test]
fn a_hosts_file_that_is_not_there_is_the_reason_given() {
    let result = Command::new("unshare")
        .args(["--user", "--map-root-user", "--mount", "--", TOOL])
        .args(["enter-hosts", "/nonexistent/hosts", "true"])
        .output()
        .unwrap();

    assert_eq!(result.status.code(), Some(1));
    assert!(
        text(&result.stderr).contains("putting the hosts file in place: mount ended with"),
        "{}",
        text(&result.stderr)
    );
}

#[test]
fn the_checker_must_be_named() {
    let result = Command::new(TOOL)
        .args(["h2spec", TOOL, "serve-proxy"])
        .output()
        .unwrap();

    assert_eq!(result.status.code(), Some(2));
    assert!(text(&result.stderr).contains("--checker <H2SPEC>"));
}
