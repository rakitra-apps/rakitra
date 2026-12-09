//! Commit gate: Conventional Commits with the project's types and scopes, and
//! a DCO sign-off on every commit (docs/dev/gitflow.md#commit).

use std::fmt;
use std::io::Write;
use std::path::Path;
use std::process::Command;

use crate::Outcome;
use crate::error::Error;

/// One commit read from `git log`.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Commit {
    id: String,
    message: String,
}

/// A rule a commit message breaks.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Violation {
    BadHeader,
    UnknownType(String),
    UnknownScope(String),
    EmptySummary,
    UppercaseSummary,
    TrailingPeriod,
    SubjectTooLong(usize),
    MissingBlankLine,
    MissingSignOff,
    MissingBreakingFooter,
}

/// Commit types allowed by docs/dev/gitflow.md.
const TYPES: &[&str] = &[
    "feat", "fix", "docs", "test", "refactor", "perf", "build", "ci", "chore", "revert",
];

/// Commit scopes allowed by docs/dev/gitflow.md.
const SCOPES: &[&str] = &[
    "proxy",
    "helper",
    "rakitrad",
    "agent",
    "cli",
    "tui",
    "vpn",
    "run",
    "auth",
    "db",
    "ipc",
    "runtime",
    "build",
    "dns",
    "wg",
    "crypto",
    "web",
    "site",
    "installer",
    "design",
    "docs",
    "ci",
    "deps",
];

/// Longest allowed subject line, in characters.
const MAX_SUBJECT: usize = 72;

/// Separates commits in the `git log` output (ASCII record separator).
const RECORD: char = '\u{1e}';

impl fmt::Display for Violation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadHeader => f.write_str(
                "subject must be `<type>(<scope>): <summary>` or `<type>(<scope>)!: <summary>`",
            ),
            Self::UnknownType(ty) => write!(f, "unknown type `{ty}`"),
            Self::UnknownScope(scope) => write!(f, "unknown scope `{scope}`"),
            Self::EmptySummary => f.write_str("summary is empty"),
            Self::UppercaseSummary => f.write_str("summary must start with a lowercase letter"),
            Self::TrailingPeriod => f.write_str("summary must not end with a period"),
            Self::SubjectTooLong(len) => {
                write!(f, "subject is {len} characters, maximum is {MAX_SUBJECT}")
            }
            Self::MissingBlankLine => f.write_str("second line must be blank"),
            Self::MissingSignOff => f.write_str("missing `Signed-off-by: Name <email>` trailer"),
            Self::MissingBreakingFooter => {
                f.write_str("`!` needs a `BREAKING CHANGE: <migration>` footer")
            }
        }
    }
}

/// Runs `commits <base>`: checks every commit in `<base>..HEAD`.
pub(crate) fn command(args: &[&str], root: &Path, out: &mut dyn Write) -> Result<Outcome, Error> {
    let [base] = args else {
        return Err(Error::Usage(
            "commits needs exactly one <base> revision".into(),
        ));
    };
    if base.starts_with('-') {
        return Err(Error::Usage(
            "base must be a revision, not an option".into(),
        ));
    }
    let commits = parse_log(&git_log(root, base)?);
    let mut lines = Vec::new();
    let mut bad = 0_usize;
    for commit in &commits {
        let violations = check_message(&commit.message);
        if violations.is_empty() {
            continue;
        }
        bad = bad.saturating_add(1);
        let short = commit.id.get(..12).unwrap_or(&commit.id);
        let subject = commit.message.lines().next().unwrap_or_default();
        lines.push(format!("{short} {subject}"));
        lines.extend(violations.iter().map(|v| format!("  - {v}")));
    }
    let checked = commits.len();
    let (summary, outcome) = if bad == 0 {
        (
            format!("{checked} commits checked, all valid"),
            Outcome::Passed,
        )
    } else {
        (
            format!("{checked} commits checked, {bad} with problems"),
            Outcome::Failed,
        )
    };
    lines.push(summary);
    writeln!(out, "{}", lines.join("\n")).map_err(|e| Error::io("writing output", e))?;
    Ok(outcome)
}

fn git_log(root: &Path, base: &str) -> Result<String, Error> {
    let output = Command::new("git")
        .args([
            "log",
            "--format=%H%x00%B%x1e",
            "--end-of-options",
            &format!("{base}..HEAD"),
        ])
        .current_dir(root)
        .output()
        .map_err(|e| Error::io("running git log", e))?;
    if !output.status.success() {
        return Err(Error::Git {
            status: output.status.to_string(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Splits `git log --format=%H%x00%B%x1e` output into commits.
pub(crate) fn parse_log(raw: &str) -> Vec<Commit> {
    raw.split(RECORD)
        .map(str::trim)
        .filter(|record| !record.is_empty())
        .map(|record| {
            let (id, message) = record.split_once('\0').unwrap_or((record, ""));
            Commit {
                id: id.to_owned(),
                message: message.trim().to_owned(),
            }
        })
        .collect()
}

/// Lists every rule `message` breaks, in the order a reader meets them.
pub(crate) fn check_message(message: &str) -> Vec<Violation> {
    let mut lines = message.lines();
    let subject = lines.next().unwrap_or_default();
    let mut violations = Vec::new();

    let len = subject.chars().count();
    if len > MAX_SUBJECT {
        violations.push(Violation::SubjectTooLong(len));
    }
    let breaking = if let Some(header) = parse_header(subject) {
        check_header(&header, &mut violations);
        header.breaking
    } else {
        violations.push(Violation::BadHeader);
        false
    };
    if lines.next().is_some_and(|line| !line.is_empty()) {
        violations.push(Violation::MissingBlankLine);
    }
    let rest: Vec<&str> = message.lines().skip(1).collect();
    if !rest.iter().any(|line| is_sign_off(line)) {
        violations.push(Violation::MissingSignOff);
    }
    if breaking
        && !rest
            .iter()
            .any(|line| has_text_after(line, "BREAKING CHANGE: "))
    {
        violations.push(Violation::MissingBreakingFooter);
    }
    violations
}

struct Header<'a> {
    ty: &'a str,
    scope: &'a str,
    breaking: bool,
    summary: &'a str,
}

fn parse_header(subject: &str) -> Option<Header<'_>> {
    let (prefix, summary) = subject.split_once(": ")?;
    let (prefix, breaking) = match prefix.strip_suffix('!') {
        Some(rest) => (rest, true),
        None => (prefix, false),
    };
    let (ty, scope) = prefix.strip_suffix(')')?.split_once('(')?;
    if ty.is_empty() || scope.is_empty() {
        return None;
    }
    Some(Header {
        ty,
        scope,
        breaking,
        summary,
    })
}

fn check_header(header: &Header<'_>, violations: &mut Vec<Violation>) {
    if !TYPES.contains(&header.ty) {
        violations.push(Violation::UnknownType(header.ty.to_owned()));
    }
    if !SCOPES.contains(&header.scope) {
        violations.push(Violation::UnknownScope(header.scope.to_owned()));
    }
    let summary = header.summary.trim();
    if summary.is_empty() {
        violations.push(Violation::EmptySummary);
        return;
    }
    if summary.chars().next().is_some_and(char::is_uppercase) {
        violations.push(Violation::UppercaseSummary);
    }
    if summary.ends_with('.') {
        violations.push(Violation::TrailingPeriod);
    }
}

/// `Signed-off-by: Name <email>` with a non-empty name and email.
fn is_sign_off(line: &str) -> bool {
    let Some(identity) = line.strip_prefix("Signed-off-by: ") else {
        return false;
    };
    let Some((name, email)) = identity.split_once(" <") else {
        return false;
    };
    !name.trim().is_empty() && email.strip_suffix('>').is_some_and(|e| !e.is_empty())
}

fn has_text_after(line: &str, prefix: &str) -> bool {
    line.strip_prefix(prefix)
        .is_some_and(|rest| !rest.trim().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIGN_OFF: &str = "Signed-off-by: Jane Doe <jane@example.org>";

    fn msg(subject: &str) -> String {
        format!("{subject}\n\nWhy this change.\n\n{SIGN_OFF}")
    }

    // check_message: positive

    #[test]
    fn check_valid_message_has_no_violations() {
        assert_eq!(
            check_message(&msg("feat(ipc): add versioned frame header")),
            []
        );
    }

    #[test]
    fn check_every_documented_type_and_scope_is_accepted() {
        for ty in [
            "feat", "fix", "docs", "test", "refactor", "perf", "build", "ci", "chore", "revert",
        ] {
            assert_eq!(
                check_message(&msg(&format!("{ty}(ci): do it"))),
                [],
                "type {ty}"
            );
        }
        for scope in [
            "proxy",
            "helper",
            "rakitrad",
            "agent",
            "cli",
            "tui",
            "vpn",
            "run",
            "auth",
            "db",
            "ipc",
            "runtime",
            "build",
            "dns",
            "wg",
            "crypto",
            "web",
            "site",
            "installer",
            "design",
            "docs",
            "ci",
            "deps",
        ] {
            assert_eq!(
                check_message(&msg(&format!("fix({scope}): do it"))),
                [],
                "scope {scope}"
            );
        }
    }

    #[test]
    fn check_subject_only_with_sign_off_trailer_is_valid() {
        assert_eq!(
            check_message(&format!("fix(db): close pool\n\n{SIGN_OFF}")),
            []
        );
    }

    #[test]
    fn check_breaking_with_footer_is_valid() {
        let m = format!(
            "feat(ipc)!: bump protocol\n\nBody.\n\nBREAKING CHANGE: v1 peers refused\n{SIGN_OFF}"
        );
        assert_eq!(check_message(&m), []);
    }

    #[test]
    fn check_subject_of_exactly_72_chars_is_valid() {
        let subject = format!("fix(db): {}", "a".repeat(72 - "fix(db): ".len()));
        assert_eq!(subject.chars().count(), 72);
        assert_eq!(check_message(&msg(&subject)), []);
    }

    #[test]
    fn check_length_counts_characters_not_bytes() {
        let subject = format!("fix(db): {}", "é".repeat(72 - "fix(db): ".len()));
        assert_eq!(check_message(&msg(&subject)), []);
    }

    #[test]
    fn check_summary_starting_with_digit_or_symbol_is_valid() {
        assert_eq!(check_message(&msg("fix(db): 2038 overflow in expiry")), []);
        assert_eq!(check_message(&msg("fix(db): `vacuum into` path")), []);
    }

    // check_message: negative

    #[test]
    fn check_subject_of_73_chars_is_too_long() {
        let subject = format!("fix(db): {}", "a".repeat(73 - "fix(db): ".len()));
        assert_eq!(
            check_message(&msg(&subject)),
            [Violation::SubjectTooLong(73)]
        );
    }

    #[test]
    fn check_missing_scope_is_bad_header() {
        assert_eq!(
            check_message(&msg("feat: add thing")),
            [Violation::BadHeader]
        );
    }

    #[test]
    fn check_malformed_headers_are_bad_header() {
        for subject in [
            "",
            "add thing",
            "feat(ipc) add thing",
            "feat(ipc):add thing",
            "feat(ipc: add thing",
            "featipc): add thing",
            "(ipc): add thing",
            "feat(): add thing",
            "feat(ipc)x: add thing",
            "feat(ipc)!!: add thing",
        ] {
            assert_eq!(
                check_message(&msg(subject)),
                [Violation::BadHeader],
                "{subject:?}"
            );
        }
    }

    #[test]
    fn check_unknown_type_and_scope_are_reported() {
        assert_eq!(
            check_message(&msg("feature(ipcs): add thing")),
            [
                Violation::UnknownType("feature".into()),
                Violation::UnknownScope("ipcs".into())
            ]
        );
    }

    #[test]
    fn check_type_and_scope_are_case_sensitive() {
        assert_eq!(
            check_message(&msg("Feat(IPC): add thing")),
            [
                Violation::UnknownType("Feat".into()),
                Violation::UnknownScope("IPC".into())
            ]
        );
    }

    #[test]
    fn check_empty_or_blank_summary_is_reported() {
        assert_eq!(
            check_message(&msg("feat(ipc): ")),
            [Violation::EmptySummary]
        );
        assert_eq!(
            check_message(&msg("feat(ipc):    ")),
            [Violation::EmptySummary]
        );
    }

    #[test]
    fn check_uppercase_summary_is_reported() {
        assert_eq!(
            check_message(&msg("feat(ipc): Add thing")),
            [Violation::UppercaseSummary]
        );
        assert_eq!(
            check_message(&msg("feat(ipc): Ünicode start")),
            [Violation::UppercaseSummary]
        );
    }

    #[test]
    fn check_trailing_period_is_reported() {
        assert_eq!(
            check_message(&msg("feat(ipc): add thing.")),
            [Violation::TrailingPeriod]
        );
    }

    #[test]
    fn check_body_right_after_subject_is_reported() {
        let m = format!("feat(ipc): add thing\nbody\n\n{SIGN_OFF}");
        assert_eq!(check_message(&m), [Violation::MissingBlankLine]);
    }

    #[test]
    fn check_missing_sign_off_is_reported() {
        assert_eq!(
            check_message("feat(ipc): add thing\n\nbody"),
            [Violation::MissingSignOff]
        );
        assert_eq!(
            check_message("feat(ipc): add thing"),
            [Violation::MissingSignOff]
        );
    }

    #[test]
    fn check_malformed_sign_off_is_reported() {
        for trailer in [
            "Signed-off-by:",
            "Signed-off-by: ",
            "Signed-off-by: Jane Doe",
            "Signed-off-by: <jane@example.org>",
            "Signed-off-by: Jane Doe <jane@example.org",
            "Signed-off-by: Jane Doe <>",
            "signed-off-by: Jane Doe <jane@example.org>",
            "  Signed-off-by: Jane Doe <jane@example.org>",
        ] {
            let m = format!("fix(db): close pool\n\nbody\n\n{trailer}");
            assert_eq!(
                check_message(&m),
                [Violation::MissingSignOff],
                "{trailer:?}"
            );
        }
    }

    #[test]
    fn check_sign_off_in_subject_does_not_count() {
        assert_eq!(
            check_message("fix(db): Signed-off-by: Jane Doe <jane@example.org>"),
            [Violation::UppercaseSummary, Violation::MissingSignOff]
        );
    }

    #[test]
    fn check_breaking_without_footer_is_reported() {
        assert_eq!(
            check_message(&msg("feat(ipc)!: bump protocol")),
            [Violation::MissingBreakingFooter]
        );
    }

    #[test]
    fn check_breaking_footer_must_start_the_line() {
        let m = format!("feat(ipc)!: bump\n\nsee BREAKING CHANGE: below\n\n{SIGN_OFF}");
        assert_eq!(check_message(&m), [Violation::MissingBreakingFooter]);
    }

    #[test]
    fn check_breaking_footer_must_have_text() {
        let m = format!("feat(ipc)!: bump\n\nBREAKING CHANGE: \n{SIGN_OFF}");
        assert_eq!(check_message(&m), [Violation::MissingBreakingFooter]);
    }

    #[test]
    fn check_reports_several_violations_together() {
        let subject = format!("Feat(ipc): Add {}.", "x".repeat(80));
        let len = subject.chars().count();
        assert_eq!(
            check_message(&format!("{subject}\nbody")),
            [
                Violation::SubjectTooLong(len),
                Violation::UnknownType("Feat".into()),
                Violation::UppercaseSummary,
                Violation::TrailingPeriod,
                Violation::MissingBlankLine,
                Violation::MissingSignOff,
            ]
        );
    }

    #[test]
    fn check_crlf_message_is_handled_like_lf() {
        let m = format!("fix(db): close pool\r\n\r\nbody\r\n\r\n{SIGN_OFF}\r\n");
        assert_eq!(check_message(&m), []);
    }

    // command

    #[test]
    fn command_git_that_cannot_start_is_io_error() {
        let result = command(
            &["main"],
            Path::new("/nonexistent/rakitra"),
            &mut Vec::new(),
        );

        assert!(matches!(&result, Err(Error::Io { context, .. }) if context == "running git log"));
    }

    // Violation display

    #[test]
    fn violation_messages_explain_the_rule() {
        let cases = [
            (
                Violation::BadHeader,
                "subject must be `<type>(<scope>): <summary>` or `<type>(<scope>)!: <summary>`",
            ),
            (Violation::UnknownType("x".into()), "unknown type `x`"),
            (Violation::UnknownScope("y".into()), "unknown scope `y`"),
            (Violation::EmptySummary, "summary is empty"),
            (
                Violation::UppercaseSummary,
                "summary must start with a lowercase letter",
            ),
            (
                Violation::TrailingPeriod,
                "summary must not end with a period",
            ),
            (
                Violation::SubjectTooLong(80),
                "subject is 80 characters, maximum is 72",
            ),
            (Violation::MissingBlankLine, "second line must be blank"),
            (
                Violation::MissingSignOff,
                "missing `Signed-off-by: Name <email>` trailer",
            ),
            (
                Violation::MissingBreakingFooter,
                "`!` needs a `BREAKING CHANGE: <migration>` footer",
            ),
        ];
        for (violation, text) in cases {
            assert_eq!(violation.to_string(), text);
        }
    }

    // parse_log

    #[test]
    fn parse_log_splits_records_and_trims() {
        let raw = "aaa\0feat(ipc): one\n\nbody\n\x1e\nbbb\0fix(db): two\n\x1e\n";
        assert_eq!(
            parse_log(raw),
            [
                Commit {
                    id: "aaa".into(),
                    message: "feat(ipc): one\n\nbody".into()
                },
                Commit {
                    id: "bbb".into(),
                    message: "fix(db): two".into()
                },
            ]
        );
    }

    #[test]
    fn parse_log_empty_output_has_no_commits() {
        assert_eq!(parse_log(""), []);
        assert_eq!(parse_log("\n"), []);
    }

    #[test]
    fn parse_log_record_without_separator_keeps_id_and_empty_message() {
        assert_eq!(
            parse_log("ccc\x1e"),
            [Commit {
                id: "ccc".into(),
                message: String::new()
            }]
        );
    }
}
