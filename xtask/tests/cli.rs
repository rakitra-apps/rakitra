//! Runs the real `xtask` binary.

use support::{text, xtask};

/// Helpers live in a test-only module so the test-relaxed lints apply to them.
#[cfg(test)]
mod support {
    use std::path::Path;
    use std::process::{Command, Output};

    pub(super) fn xtask(dir: &Path, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_xtask"))
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap()
    }

    pub(super) fn text(bytes: &[u8]) -> String {
        String::from_utf8(bytes.to_vec()).unwrap()
    }
}

#[test]
fn coverage_uses_current_directory_as_workspace_root() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let report = format!(
        r#"{{"data":[{{"files":[{{"filename":"{}/xtask/src/lib.rs","summary":{{
            "lines":{{"count":2,"covered":2}},"regions":{{"count":2,"covered":2}},
            "functions":{{"count":1,"covered":1}}}}}}]}}]}}"#,
        root.display()
    );
    std::fs::write(root.join("cov.json"), report).unwrap();

    let output = xtask(&root, &["coverage", "cov.json"]);

    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    assert!(text(&output.stdout).ends_with("coverage ok (minimum 95 %)\n"));
}

#[test]
fn coverage_failure_exits_with_one() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let report = format!(
        r#"{{"data":[{{"files":[{{"filename":"{}/xtask/src/lib.rs","summary":{{
            "lines":{{"count":2,"covered":1}},"regions":{{"count":2,"covered":2}},
            "functions":{{"count":1,"covered":1}}}}}}]}}]}}"#,
        root.display()
    );
    std::fs::write(root.join("cov.json"), report).unwrap();

    let output = xtask(&root, &["coverage", "cov.json"]);

    assert_eq!(output.status.code(), Some(1));
    assert!(text(&output.stdout).contains("FAIL xtask: lines 50.00 % < 95 %\n"));
}

#[test]
fn no_arguments_is_usage_error() {
    let dir = tempfile::tempdir().unwrap();

    let output = xtask(dir.path(), &[]);

    assert_eq!(output.status.code(), Some(2));
    assert!(text(&output.stderr).contains("usage: xtask <command>"));
}
