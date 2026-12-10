//! Runs the real `xtask` binary against throwaway git repositories.

use support::{CHANGELOG, SIGN_OFF, changelog_repo, commit, git, repo, text, xtask};

/// Helpers live in a test-only module so the test-relaxed lints apply to them.
#[cfg(test)]
mod support {
    use std::path::Path;
    use std::process::{Command, Output};

    pub(super) const SIGN_OFF: &str = "Signed-off-by: Jane Doe <jane@example.org>";

    pub(super) fn git(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .args([
                "-c",
                "user.name=Jane Doe",
                "-c",
                "user.email=jane@example.org",
            ])
            .args([
                "-c",
                "commit.gpgsign=false",
                "-c",
                "init.defaultBranch=main",
            ])
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    pub(super) fn commit(dir: &Path, message: &str) -> String {
        git(dir, &["commit", "--allow-empty", "-q", "-m", message]);
        git(dir, &["rev-parse", "HEAD"])
    }

    pub(super) fn repo() -> (tempfile::TempDir, String) {
        let dir = tempfile::tempdir().unwrap();
        git(dir.path(), &["init", "-q"]);
        let base = commit(dir.path(), &format!("chore(ci): base\n\n{SIGN_OFF}"));
        (dir, base)
    }

    pub(super) fn xtask(dir: &Path, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_xtask"))
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap()
    }

    pub(super) fn text(bytes: &[u8]) -> String {
        String::from_utf8(bytes.to_vec()).unwrap()
    }

    pub(super) const CHANGELOG: &str =
        "# Changelog\n\n## [Unreleased]\n\n### Added\n- Protokol. (#1)\n";

    pub(super) fn changelog_repo() -> (tempfile::TempDir, String) {
        let (dir, _) = repo();
        std::fs::write(dir.path().join("CHANGELOG.md"), CHANGELOG).unwrap();
        git(dir.path(), &["add", "CHANGELOG.md"]);
        let base = commit(
            dir.path(),
            &format!("docs(docs): start changelog\n\n{SIGN_OFF}"),
        );
        (dir, base)
    }
}

#[test]
fn commits_all_valid_passes() {
    let (dir, base) = repo();
    commit(
        dir.path(),
        &format!("feat(ipc): add frame\n\nBody.\n\n{SIGN_OFF}"),
    );
    commit(dir.path(), &format!("test(ipc): cover frame\n\n{SIGN_OFF}"));

    let output = xtask(dir.path(), &["commits", &base]);

    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    assert_eq!(text(&output.stdout), "2 commits checked, all valid\n");
}

#[test]
fn commits_invalid_message_fails_and_names_commit() {
    let (dir, base) = repo();
    commit(dir.path(), &format!("feat(ipc): add frame\n\n{SIGN_OFF}"));
    let bad = commit(dir.path(), "Update stuff.");

    let output = xtask(dir.path(), &["commits", &base]);

    assert_eq!(output.status.code(), Some(1));
    let stdout = text(&output.stdout);
    let short = bad.get(..12).unwrap();
    assert!(
        stdout.contains(&format!("{short} Update stuff.\n")),
        "{stdout}"
    );
    assert!(
        stdout.contains("  - subject must be `<type>(<scope>): <summary>`"),
        "{stdout}"
    );
    assert!(
        stdout.contains("  - missing `Signed-off-by: Name <email>` trailer\n"),
        "{stdout}"
    );
    assert!(
        stdout.ends_with("2 commits checked, 1 with problems\n"),
        "{stdout}"
    );
}

#[test]
fn title_checks_the_squash_subject() {
    let (dir, _) = repo();

    let good = xtask(dir.path(), &["title", "fix(db): close pool (#3)"]);
    assert_eq!(good.status.code(), Some(0), "{}", text(&good.stderr));
    assert_eq!(
        text(&good.stdout),
        "title valid: fix(db): close pool (#3)\n"
    );

    let bad = xtask(dir.path(), &["title", "fix stuff (#3)"]);
    assert_eq!(bad.status.code(), Some(1));
    assert!(text(&bad.stdout).starts_with("fix stuff (#3)\n  - subject must be"));

    let usage = xtask(dir.path(), &["title"]);
    assert_eq!(usage.status.code(), Some(2));
    assert!(text(&usage.stderr).starts_with("error: title needs exactly one <subject>\n"));
}

#[test]
fn commits_empty_range_passes() {
    let (dir, base) = repo();

    let output = xtask(dir.path(), &["commits", &base]);

    assert_eq!(output.status.code(), Some(0));
    assert_eq!(text(&output.stdout), "0 commits checked, all valid\n");
}

#[test]
fn commits_unknown_base_is_git_error() {
    let (dir, _) = repo();

    let output = xtask(dir.path(), &["commits", "no-such-branch"]);

    assert_eq!(output.status.code(), Some(1));
    assert!(
        text(&output.stderr).starts_with("error: git failed ("),
        "{}",
        text(&output.stderr)
    );
}

#[test]
fn commits_base_that_looks_like_option_is_rejected() {
    let (dir, _) = repo();

    let output = xtask(dir.path(), &["commits", "--output=/tmp/x"]);

    assert_eq!(output.status.code(), Some(2));
    assert!(text(&output.stderr).starts_with("error: base must be a revision, not an option\n"));
}

#[test]
fn commits_wrong_argument_count_is_usage_error() {
    let (dir, _) = repo();
    for args in [&["commits"][..], &["commits", "a", "b"][..]] {
        let output = xtask(dir.path(), args);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(
            text(&output.stderr).starts_with("error: commits needs exactly one <base> revision\n")
        );
    }
}

#[test]
fn commits_outside_git_repo_is_git_error() {
    let dir = tempfile::tempdir().unwrap();

    let output = xtask(dir.path(), &["commits", "main"]);

    assert_eq!(output.status.code(), Some(1));
    assert!(text(&output.stderr).starts_with("error: git failed ("));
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

#[test]
fn changelog_with_new_entry_passes() {
    let (dir, base) = changelog_repo();
    std::fs::write(
        dir.path().join("CHANGELOG.md"),
        format!("{CHANGELOG}- Skema awal. (#2)\n"),
    )
    .unwrap();

    let output = xtask(dir.path(), &["changelog", &base]);

    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stdout));
    assert_eq!(text(&output.stdout), "CHANGELOG.md ok\n");
}

#[test]
fn changelog_unchanged_passes() {
    // Only changes users need to know about get an entry.
    let (dir, base) = changelog_repo();
    commit(dir.path(), &format!("ci(ci): something\n\n{SIGN_OFF}"));

    let output = xtask(dir.path(), &["changelog", &base]);

    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stdout));
    assert_eq!(text(&output.stdout), "CHANGELOG.md ok\n");
}

#[test]
fn changelog_change_committed_on_branch_counts() {
    let (dir, base) = changelog_repo();
    std::fs::write(
        dir.path().join("CHANGELOG.md"),
        format!("{CHANGELOG}- Skema awal. (#2)\n"),
    )
    .unwrap();
    git(dir.path(), &["commit", "-q", "-am", "x"]);

    let output = xtask(dir.path(), &["changelog", &base]);

    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stdout));
}

#[test]
fn changelog_release_flag_allows_new_version_section() {
    let (dir, base) = changelog_repo();
    let released = "# Changelog\n\n## [Unreleased]\n\n## [0.1.0] - 2026-12-20\n\n### Added\n- Protokol. (#1)\n";
    std::fs::write(dir.path().join("CHANGELOG.md"), released).unwrap();

    let without = xtask(dir.path(), &["changelog", &base]);
    let with = xtask(dir.path(), &["changelog", &base, "--release"]);

    assert_eq!(without.status.code(), Some(1));
    assert!(text(&without.stdout).contains("section [0.1.0] added outside a release"));
    assert_eq!(with.status.code(), Some(0), "{}", text(&with.stdout));
}

#[test]
fn changelog_missing_file_is_io_error() {
    let (dir, base) = changelog_repo();
    std::fs::remove_file(dir.path().join("CHANGELOG.md")).unwrap();

    let output = xtask(dir.path(), &["changelog", &base]);

    assert_eq!(output.status.code(), Some(1));
    assert!(text(&output.stderr).starts_with("error: reading CHANGELOG.md\n"));
}

#[test]
fn changelog_unknown_base_is_git_error() {
    let (dir, _) = changelog_repo();

    let output = xtask(dir.path(), &["changelog", "no-such-branch"]);

    assert_eq!(output.status.code(), Some(1));
    assert!(text(&output.stderr).starts_with("error: git failed ("));
}

#[test]
fn changelog_usage_errors() {
    let (dir, _) = changelog_repo();
    for (args, message) in [
        (
            &["changelog"][..],
            "error: changelog needs <base> [--release]\n",
        ),
        (
            &["changelog", "a", "--force"][..],
            "error: changelog needs <base> [--release]\n",
        ),
        (
            &["changelog", "a", "--release", "x"][..],
            "error: changelog needs <base> [--release]\n",
        ),
        (
            &["changelog", "--release"][..],
            "error: base must be a revision, not an option\n",
        ),
    ] {
        let output = xtask(dir.path(), args);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(
            text(&output.stderr).starts_with(message),
            "{args:?}: {}",
            text(&output.stderr)
        );
    }
}

#[test]
fn links_reports_broken_links_with_file_and_line() {
    let (dir, _) = repo();
    let root = dir.path();
    std::fs::create_dir_all(root.join("docs")).unwrap();
    std::fs::create_dir_all(root.join(".claude/skills")).unwrap();
    std::fs::write(
        root.join("README.md"),
        "# R\n\n[ok](docs/a.md#bagian)\n[bad](docs/nope.md)\n",
    )
    .unwrap();
    std::fs::write(
        root.join("docs/a.md"),
        "# A\n## Bagian\n[up](../README.md#x)\n",
    )
    .unwrap();
    std::fs::write(
        root.join(".claude/skills/s.md"),
        "[upstream](../../missing.md)\n",
    )
    .unwrap();
    std::fs::write(root.join("untracked.md"), "[bad](missing.md)\n").unwrap();
    git(root, &["add", "README.md", "docs", ".claude"]);

    let output = xtask(root, &["links"]);

    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        text(&output.stdout),
        "README.md:4: `docs/nope.md`: no such file\n\
         docs/a.md:3: `../README.md#x`: no heading for `#x`\n\
         3 links checked, 2 broken\n"
    );
}

#[test]
fn links_all_valid_passes() {
    let (dir, _) = repo();
    std::fs::write(
        dir.path().join("README.md"),
        "# R\n## Mulai\n[self](#mulai)\n",
    )
    .unwrap();
    git(dir.path(), &["add", "README.md"]);

    let output = xtask(dir.path(), &["links"]);

    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stdout));
    assert_eq!(text(&output.stdout), "1 links checked, all valid\n");
}

#[test]
fn links_tracked_file_missing_from_worktree_is_io_error() {
    let (dir, _) = repo();
    std::fs::write(dir.path().join("gone.md"), "# G\n").unwrap();
    git(dir.path(), &["add", "gone.md"]);
    std::fs::remove_file(dir.path().join("gone.md")).unwrap();

    let output = xtask(dir.path(), &["links"]);

    assert_eq!(output.status.code(), Some(1));
    assert!(text(&output.stderr).starts_with("error: reading gone.md\n"));
}

#[test]
fn links_outside_git_repo_is_git_error() {
    let dir = tempfile::tempdir().unwrap();

    let output = xtask(dir.path(), &["links"]);

    assert_eq!(output.status.code(), Some(1));
    assert!(text(&output.stderr).starts_with("error: git failed ("));
}
