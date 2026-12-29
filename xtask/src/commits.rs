//! Commit gate: Conventional Commits with the project's types and scopes, and
//! a DCO sign-off on every commit (docs/dev/gitflow.md#commit).

use std::fmt;
use std::io::Write;
use std::path::Path;

use crate::Outcome;
use crate::error::Error;
use crate::git;
use crate::policy::{SCOPES, TYPES};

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

/// Longest allowed subject line, in characters.
const MAX_SUBJECT: usize = 72;

/// Separates commits in the `git log` output (ASCII record separator).
const RECORD: char = '\u{1e}';

/// A commit on a shared branch that breaks a rule but cannot be rewritten:
/// `develop` and `main` are never force-pushed.
struct Exemption {
    /// The full commit id.
    id: &'static str,
    /// Why the commit is let through, printed with it.
    reason: &'static str,
}

/// Commits let through by id. Add one only with the owner's approval.
const EXEMPT: &[Exemption] = &[
    Exemption {
        id: "c2f66825760e92df3c452b31e78a2b71ae192fbd",
        reason: "squash merge of #7, whose ` (#7)` suffix took the subject past 72 \
                 characters before pull request titles were checked",
    },
    Exemption {
        id: "c88ba3372831e724450fac25741ce611c13e8d94",
        reason: "squash merge of #183, merged before its subject was checked; accepted for \
                 release 0.2.0",
    },
    Exemption {
        id: "b7271a874453d5106dad34cd31a5d6a671b0d779",
        reason: "squash merge of #180, merged before its subject was checked; accepted for \
                 release 0.2.0",
    },
    Exemption {
        id: "9ef7747cba78710c2cc0b8137da5be86b2e3640f",
        reason: "squash merge of #177, merged before its subject was checked; accepted for \
                 release 0.2.0",
    },
    Exemption {
        id: "1c775cbd717d7bfb81d28e3aba5825ce569470ef",
        reason: "squash merge of #176, merged before its subject was checked; accepted for \
                 release 0.2.0",
    },
    Exemption {
        id: "d9cf033e4b10f76a946462ce11866942b5c2278d",
        reason: "squash merge of #174, merged before its subject was checked; accepted for \
                 release 0.2.0",
    },
    Exemption {
        id: "98f90c302c968fe9e682ff42d1aac741ae69871c",
        reason: "squash merge of #173, merged before its subject was checked; accepted for \
                 release 0.2.0",
    },
    Exemption {
        id: "cc2885333d74c757dde4d69bfe54b729306aea5d",
        reason: "squash merge of #172, merged before its subject was checked; accepted for \
                 release 0.2.0",
    },
    Exemption {
        id: "3ce50c6d408c12adf003df36295326365f6b45e0",
        reason: "squash merge of #171, merged before its subject was checked; accepted for \
                 release 0.2.0",
    },
    Exemption {
        id: "06d75689ebc79153ef1a13e892e4dbb306f18d61",
        reason: "squash merge of #170, merged before its subject was checked; accepted for \
                 release 0.2.0",
    },
    Exemption {
        id: "2e64f7620573eab0da102fe205167dab9c5c57b7",
        reason: "squash merge of #168, merged before its subject was checked; accepted for \
                 release 0.2.0",
    },
    Exemption {
        id: "b187ae136146c11afa895b34203e57a2637214ab",
        reason: "squash merge of #167, merged before its subject was checked; accepted for \
                 release 0.2.0",
    },
    Exemption {
        id: "381ae264149a3e13e4435770d5cb1c2163019daf",
        reason: "direct commit, merged before its subject was checked; accepted for \
                 release 0.2.0",
    },
    Exemption {
        id: "3f670b52e6853fcc45c1807ad5210fedd360282d",
        reason: "squash merge of #142, merged before its subject was checked; accepted for \
                 release 0.2.0",
    },
    Exemption {
        id: "1042d4b7fcb1b27fda549922e32a2b8a76bdfcf4",
        reason: "squash merge of #89, merged before its subject was checked; accepted for \
                 release 0.2.0",
    },
    Exemption {
        id: "235d2f8a04fced17e6f4c809e5b172678ba0f09f",
        reason: "squash merge of #47, merged before its subject was checked; accepted for \
                 release 0.2.0",
    },
    Exemption {
        id: "ce17aec9379489f75d575f3eafd37752cfa781da",
        reason: "squash merge of #30, merged before its subject was checked; accepted for \
                 release 0.2.0",
    },
    Exemption {
        id: "4f59ac65ee7dffba86ca108857bb076bba291d3a",
        reason: "Phase 2: long subject, no sign-off; accepted for release 0.3.0",
    },
    Exemption {
        id: "c1ff92443125780d94d414f162994fc98c76c2a2",
        reason: "Phase 2: no sign-off; accepted for release 0.3.0",
    },
    Exemption {
        id: "c5c89c1c072e362a1bd7c2657f0e07627b9096be",
        reason: "Phase 2: no sign-off; accepted for release 0.3.0",
    },
    Exemption {
        id: "ce8b24a545c2b598af771e1faedb318ae0a3e8c9",
        reason: "Phase 2: no sign-off; accepted for release 0.3.0",
    },
    Exemption {
        id: "a5524105b6b6d96c4389971f76181ac37cfc72e2",
        reason: "Phase 2: long subject; accepted for release 0.3.0",
    },
    Exemption {
        id: "d14f211af8d5cc730a88718a742ed21beab78772",
        reason: "Phase 2: long subject; accepted for release 0.3.0",
    },
    Exemption {
        id: "be82b86317d67cc5a22f70e6553a3161fb950cfe",
        reason: "Phase 2: unknown scope; accepted for release 0.3.0",
    },
    Exemption {
        id: "e5a24cb6e862a42e13bd6c6fa4d82ea97c1340d7",
        reason: "Phase 2: long subject, unknown scope; accepted for release 0.3.0",
    },
    Exemption {
        id: "52114d854a5efc7b9d04e1193d25c1e5d3d3647c",
        reason: "Phase 2: unknown scope; accepted for release 0.3.0",
    },
    Exemption {
        id: "e3cf81adb59cd0916436d6363d733075da903980",
        reason: "Phase 2: unknown scope; accepted for release 0.3.0",
    },
    Exemption {
        id: "baee29517aff2e9b4059036c41f23b7ce2d71ff4",
        reason: "Phase 2: unknown scope; accepted for release 0.3.0",
    },
    Exemption {
        id: "17011ac4340a02bb772b7050b0257424d070a3f5",
        reason: "Phase 2: unknown scope; accepted for release 0.3.0",
    },
    Exemption {
        id: "266e7f90f1b80a917abfad2f11597a3f712d32a4",
        reason: "Phase 2: long subject, unknown scope; accepted for release 0.3.0",
    },
    Exemption {
        id: "3655ba964868bb639b5b7552c2f33850dc67c910",
        reason: "Phase 2: unknown scope; accepted for release 0.3.0",
    },
    Exemption {
        id: "3162688c31e8b599b1c15eb50f0ba0c3fe40af25",
        reason: "Phase 2: unknown scope; accepted for release 0.3.0",
    },
    Exemption {
        id: "3f2a58b5bdfe4f5013102d1d049c076cb657fbf8",
        reason: "Phase 2: unknown scope; accepted for release 0.3.0",
    },
    Exemption {
        id: "2c7dd73b6b0efb7f8f81b484163ae62ae60699a2",
        reason: "Phase 2: unknown scope; accepted for release 0.3.0",
    },
    Exemption {
        id: "cbb435c5105ee2b000c680b419870594f44be2ff",
        reason: "Phase 2: unknown scope; accepted for release 0.3.0",
    },
    Exemption {
        id: "cb1aba0bf148c6c93e5f34003c023af4e077b6a6",
        reason: "Phase 2: unknown scope; accepted for release 0.3.0",
    },
    Exemption {
        id: "75fd82c53e54f77519be10161d6362024aa9ca72",
        reason: "Phase 2: unknown scope; accepted for release 0.3.0",
    },
    Exemption {
        id: "a1333580d447247ef246f170ae4978bf1028f553",
        reason: "Phase 2: unknown scope; accepted for release 0.3.0",
    },
    Exemption {
        id: "d57edf52810cd38968ff141d9ac4b8ebe0410bc8",
        reason: "Phase 2: unknown scope, no sign-off; accepted for release 0.3.0",
    },
    Exemption {
        id: "5c7eaf9867815bfeec51e2d4ed98a9c2e2c9943a",
        reason: "Phase 2: unknown scope, no sign-off; accepted for release 0.3.0",
    },
    Exemption {
        id: "31d75199bae782dd1cbeed223c86faec758c95ac",
        reason: "Phase 2: unknown scope, no sign-off; accepted for release 0.3.0",
    },
    Exemption {
        id: "523548342eb711dba9063909d5ae04629bd35316",
        reason: "Phase 2: no sign-off; accepted for release 0.3.0",
    },
    Exemption {
        id: "61925937b7422a4644ab547486e738e81bfd5e4d",
        reason: "Phase 2: long subject, no sign-off; accepted for release 0.3.0",
    },
    Exemption {
        id: "55095afa7c52628daaf42d0228ae2c1164b100af",
        reason: "Phase 2: unknown scope, no sign-off; accepted for release 0.3.0",
    },
    Exemption {
        id: "789b04528e6e7fea9fea4dc9a47aa4f25eac5bf0",
        reason: "Phase 2: no sign-off; accepted for release 0.3.0",
    },
    Exemption {
        id: "9ead02be165a4fafc1c43fae999dad45b0bf8f39",
        reason: "Phase 2: no sign-off; accepted for release 0.3.0",
    },
    Exemption {
        id: "b2e8c28377adcde83d91359f11e5566cc8d2f85f",
        reason: "Phase 2: unknown scope, no sign-off; accepted for release 0.3.0",
    },
    Exemption {
        id: "43ecd03464a1bb55a029093b751c598ba484f744",
        reason: "Phase 2: unknown scope; accepted for release 0.3.0",
    },
    Exemption {
        id: "63f36ec38580d32766c69bba1ac4f80b16c06ce0",
        reason: "Phase 2: subject not in the required form; accepted for release 0.3.0",
    },
    Exemption {
        id: "47fd4d00da4ab955c3a81b4b75bcd21ec4c02e46",
        reason: "Phase 2: unknown scope; accepted for release 0.3.0",
    },
    Exemption {
        id: "54cd8474f60b8c3cc64f6b2fcb4d83316476e123",
        reason: "Phase 2: unknown scope; accepted for release 0.3.0",
    },
    Exemption {
        id: "74c72a9e319d4e68350e30d28521b4759a96daf2",
        reason: "Phase 2: unknown scope; accepted for release 0.3.0",
    },
    Exemption {
        id: "ecec5f40c2610351c42f8d7b946159a040a31868",
        reason: "Phase 2: subject not in the required form; accepted for release 0.3.0",
    },
];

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
    let (lines, outcome) = review(&commits, EXEMPT);
    writeln!(out, "{}", lines.join("\n")).map_err(|e| Error::io("writing output", e))?;
    Ok(outcome)
}

/// Runs `title <subject>`: checks the subject line a squash merge will write,
/// the pull request title followed by ` (#N)`.
pub(crate) fn title(args: &[&str], out: &mut dyn Write) -> Result<Outcome, Error> {
    let [subject] = args else {
        return Err(Error::Usage("title needs exactly one <subject>".into()));
    };
    let mut violations = Vec::new();
    // The body, the sign-off and any `BREAKING CHANGE` footer are written
    // when the pull request is merged, so only the subject is checked here.
    check_subject(subject, &mut violations);
    let (text, outcome) = if violations.is_empty() {
        (format!("title valid: {subject}"), Outcome::Passed)
    } else {
        let mut lines = vec![(*subject).to_owned()];
        lines.extend(violations.iter().map(|v| format!("  - {v}")));
        (lines.join("\n"), Outcome::Failed)
    };
    writeln!(out, "{text}").map_err(|e| Error::io("writing output", e))?;
    Ok(outcome)
}

/// Checks `commits` and returns the report lines and the verdict. A commit
/// named in `exempt` is still reported, with its reason, but does not fail.
fn review(commits: &[Commit], exempt: &[Exemption]) -> (Vec<String>, Outcome) {
    let mut lines = Vec::new();
    let mut bad = 0_usize;
    let mut excused = 0_usize;
    for commit in commits {
        let violations = check_message(&commit.message);
        if violations.is_empty() {
            continue;
        }
        let short = commit.id.get(..12).unwrap_or(&commit.id);
        let subject = commit.message.lines().next().unwrap_or_default();
        lines.push(format!("{short} {subject}"));
        lines.extend(violations.iter().map(|v| format!("  - {v}")));
        if let Some(exemption) = exempt.iter().find(|e| e.id == commit.id) {
            excused = excused.saturating_add(1);
            lines.push(format!("  exempt: {}", exemption.reason));
        } else {
            bad = bad.saturating_add(1);
        }
    }
    let checked = commits.len();
    let note = if excused == 0 {
        String::new()
    } else {
        format!(" ({excused} exempt)")
    };
    let (summary, outcome) = if bad == 0 {
        (
            format!("{checked} commits checked, all valid{note}"),
            Outcome::Passed,
        )
    } else {
        (
            format!("{checked} commits checked, {bad} with problems{note}"),
            Outcome::Failed,
        )
    };
    lines.push(summary);
    (lines, outcome)
}

fn git_log(root: &Path, base: &str) -> Result<String, Error> {
    let range = format!("{base}..HEAD");
    git::run(
        root,
        &["log", "--format=%H%x00%B%x1e", "--end-of-options", &range],
    )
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
    let breaking = check_subject(subject, &mut violations);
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

/// Checks one subject line and returns whether it marks a breaking change.
fn check_subject(subject: &str, violations: &mut Vec<Violation>) -> bool {
    let len = subject.chars().count();
    if len > MAX_SUBJECT {
        violations.push(Violation::SubjectTooLong(len));
    }
    // A subject from `git log` is one line already; a title given on the
    // command line might not be.
    let header = parse_header(subject).filter(|_| !subject.contains(['\n', '\r']));
    if let Some(header) = header {
        check_header(&header, violations);
        header.breaking
    } else {
        violations.push(Violation::BadHeader);
        false
    }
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
#[cfg_attr(coverage_nightly, coverage(off))]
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
            "core",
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

    // review

    fn bad(id: &str) -> Commit {
        Commit {
            id: id.to_owned(),
            message: "Update stuff.".to_owned(),
        }
    }

    fn good(id: &str) -> Commit {
        Commit {
            id: id.to_owned(),
            message: msg("fix(db): close pool"),
        }
    }

    const FAKE: &[Exemption] = &[Exemption {
        id: "1111111111111111111111111111111111111111",
        reason: "merged before the check existed",
    }];

    #[test]
    fn review_valid_commits_pass_without_lines() {
        let (lines, outcome) = review(&[good("a"), good("b")], FAKE);

        assert_eq!(outcome, Outcome::Passed);
        assert_eq!(lines, ["2 commits checked, all valid"]);
    }

    #[test]
    fn review_exempt_commit_passes_but_is_still_shown() {
        let id = FAKE[0].id;
        let (lines, outcome) = review(&[good("a"), bad(id)], FAKE);

        assert_eq!(outcome, Outcome::Passed);
        assert_eq!(
            lines.first().map(String::as_str),
            Some("111111111111 Update stuff.")
        );
        assert!(lines.contains(&"  - missing `Signed-off-by: Name <email>` trailer".to_owned()));
        assert_eq!(
            lines.get(lines.len() - 2).map(String::as_str),
            Some("  exempt: merged before the check existed")
        );
        assert_eq!(
            lines.last().map(String::as_str),
            Some("2 commits checked, all valid (1 exempt)")
        );
    }

    #[test]
    fn review_exemption_does_not_cover_other_bad_commits() {
        let (lines, outcome) = review(&[bad(FAKE[0].id), bad("2222")], FAKE);

        assert_eq!(outcome, Outcome::Failed);
        assert_eq!(
            lines.last().map(String::as_str),
            Some("2 commits checked, 1 with problems (1 exempt)")
        );
    }

    #[test]
    fn review_bad_commit_without_exemptions_fails() {
        let (lines, outcome) = review(&[bad("abc")], &[]);

        assert_eq!(outcome, Outcome::Failed);
        assert_eq!(
            lines.last().map(String::as_str),
            Some("1 commits checked, 1 with problems")
        );
        assert!(!lines.iter().any(|line| line.contains("exempt")));
    }

    #[test]
    fn review_exemption_needs_the_full_id() {
        // A shortened or longer id is a different commit.
        let short = &FAKE[0].id[..12];
        let long = format!("{}0", FAKE[0].id);
        for id in [short, long.as_str()] {
            let (_, outcome) = review(&[bad(id)], FAKE);
            assert_eq!(outcome, Outcome::Failed, "{id}");
        }
    }

    #[test]
    fn review_exemption_of_a_valid_commit_adds_nothing() {
        let (lines, outcome) = review(&[good(FAKE[0].id)], FAKE);

        assert_eq!(outcome, Outcome::Passed);
        assert_eq!(lines, ["1 commits checked, all valid"]);
    }

    #[test]
    fn exemptions_name_full_ids_with_a_reason() {
        assert!(!EXEMPT.is_empty());
        for exemption in EXEMPT {
            assert_eq!(exemption.id.len(), 40, "{}", exemption.id);
            assert!(
                exemption
                    .id
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
                "{}",
                exemption.id
            );
            assert!(!exemption.reason.trim().is_empty(), "{}", exemption.id);
        }
    }

    #[test]
    fn exemptions_are_the_owner_approved_commits_and_no_others() {
        let ids: Vec<&str> = EXEMPT.iter().map(|e| e.id).collect();
        assert_eq!(
            ids,
            [
                "c2f66825760e92df3c452b31e78a2b71ae192fbd",
                "c88ba3372831e724450fac25741ce611c13e8d94",
                "b7271a874453d5106dad34cd31a5d6a671b0d779",
                "9ef7747cba78710c2cc0b8137da5be86b2e3640f",
                "1c775cbd717d7bfb81d28e3aba5825ce569470ef",
                "d9cf033e4b10f76a946462ce11866942b5c2278d",
                "98f90c302c968fe9e682ff42d1aac741ae69871c",
                "cc2885333d74c757dde4d69bfe54b729306aea5d",
                "3ce50c6d408c12adf003df36295326365f6b45e0",
                "06d75689ebc79153ef1a13e892e4dbb306f18d61",
                "2e64f7620573eab0da102fe205167dab9c5c57b7",
                "b187ae136146c11afa895b34203e57a2637214ab",
                "381ae264149a3e13e4435770d5cb1c2163019daf",
                "3f670b52e6853fcc45c1807ad5210fedd360282d",
                "1042d4b7fcb1b27fda549922e32a2b8a76bdfcf4",
                "235d2f8a04fced17e6f4c809e5b172678ba0f09f",
                "ce17aec9379489f75d575f3eafd37752cfa781da",
                "4f59ac65ee7dffba86ca108857bb076bba291d3a",
                "c1ff92443125780d94d414f162994fc98c76c2a2",
                "c5c89c1c072e362a1bd7c2657f0e07627b9096be",
                "ce8b24a545c2b598af771e1faedb318ae0a3e8c9",
                "a5524105b6b6d96c4389971f76181ac37cfc72e2",
                "d14f211af8d5cc730a88718a742ed21beab78772",
                "be82b86317d67cc5a22f70e6553a3161fb950cfe",
                "e5a24cb6e862a42e13bd6c6fa4d82ea97c1340d7",
                "52114d854a5efc7b9d04e1193d25c1e5d3d3647c",
                "e3cf81adb59cd0916436d6363d733075da903980",
                "baee29517aff2e9b4059036c41f23b7ce2d71ff4",
                "17011ac4340a02bb772b7050b0257424d070a3f5",
                "266e7f90f1b80a917abfad2f11597a3f712d32a4",
                "3655ba964868bb639b5b7552c2f33850dc67c910",
                "3162688c31e8b599b1c15eb50f0ba0c3fe40af25",
                "3f2a58b5bdfe4f5013102d1d049c076cb657fbf8",
                "2c7dd73b6b0efb7f8f81b484163ae62ae60699a2",
                "cbb435c5105ee2b000c680b419870594f44be2ff",
                "cb1aba0bf148c6c93e5f34003c023af4e077b6a6",
                "75fd82c53e54f77519be10161d6362024aa9ca72",
                "a1333580d447247ef246f170ae4978bf1028f553",
                "d57edf52810cd38968ff141d9ac4b8ebe0410bc8",
                "5c7eaf9867815bfeec51e2d4ed98a9c2e2c9943a",
                "31d75199bae782dd1cbeed223c86faec758c95ac",
                "523548342eb711dba9063909d5ae04629bd35316",
                "61925937b7422a4644ab547486e738e81bfd5e4d",
                "55095afa7c52628daaf42d0228ae2c1164b100af",
                "789b04528e6e7fea9fea4dc9a47aa4f25eac5bf0",
                "9ead02be165a4fafc1c43fae999dad45b0bf8f39",
                "b2e8c28377adcde83d91359f11e5566cc8d2f85f",
                "43ecd03464a1bb55a029093b751c598ba484f744",
                "63f36ec38580d32766c69bba1ac4f80b16c06ce0",
                "47fd4d00da4ab955c3a81b4b75bcd21ec4c02e46",
                "54cd8474f60b8c3cc64f6b2fcb4d83316476e123",
                "74c72a9e319d4e68350e30d28521b4759a96daf2",
                "ecec5f40c2610351c42f8d7b946159a040a31868",
            ]
        );
    }

    // title

    fn title_of(args: &[&str]) -> (Result<Outcome, Error>, String) {
        let mut out = Vec::new();
        let result = title(args, &mut out);
        (result, String::from_utf8(out).unwrap())
    }

    #[test]
    fn title_valid_subject_passes() {
        let (result, out) = title_of(&["feat(db): add migrations (#7)"]);

        assert_eq!(result.unwrap(), Outcome::Passed);
        assert_eq!(out, "title valid: feat(db): add migrations (#7)\n");
    }

    #[test]
    fn title_of_exactly_72_chars_passes_and_73_fails() {
        let at = format!("fix(db): {} (#1)", "a".repeat(72 - "fix(db):  (#1)".len()));
        assert_eq!(at.chars().count(), 72);
        assert_eq!(title_of(&[&at]).0.unwrap(), Outcome::Passed);

        let over = format!("fix(db): {} (#1)", "a".repeat(73 - "fix(db):  (#1)".len()));
        let (result, out) = title_of(&[&over]);
        assert_eq!(result.unwrap(), Outcome::Failed);
        assert_eq!(
            out,
            format!("{over}\n  - subject is 73 characters, maximum is 72\n")
        );
    }

    #[test]
    fn title_the_squash_subject_of_7_fails() {
        let subject =
            "feat(db): add rakitra-db on rusqlite with hardened sqlite and migrations (#7)";
        let (result, out) = title_of(&[subject]);

        assert_eq!(result.unwrap(), Outcome::Failed);
        assert!(out.contains("subject is 77 characters"), "{out}");
    }

    #[test]
    fn title_needs_no_body_or_sign_off_but_checks_the_header() {
        let (result, out) = title_of(&["Release 0.1.0 (#18)"]);

        assert_eq!(result.unwrap(), Outcome::Failed);
        assert_eq!(
            out,
            "Release 0.1.0 (#18)\n  - subject must be `<type>(<scope>): <summary>` \
             or `<type>(<scope>)!: <summary>`\n"
        );
    }

    #[test]
    fn title_breaking_marker_needs_no_footer_yet() {
        // The footer is written into the squash message at merge time.
        let (result, _) = title_of(&["feat(ipc)!: bump protocol (#9)"]);
        assert_eq!(result.unwrap(), Outcome::Passed);
    }

    #[test]
    fn title_with_a_line_break_is_bad_header() {
        for subject in ["fix(db): one\ntwo (#1)", "fix(db): one\r (#1)"] {
            let (result, out) = title_of(&[subject]);
            assert_eq!(result.unwrap(), Outcome::Failed, "{subject:?}");
            assert!(out.contains("  - subject must be"), "{out}");
        }
    }

    #[test]
    fn title_needs_exactly_one_argument() {
        for args in [&[][..], &["a", "b"][..]] {
            let (result, out) = title_of(args);
            assert!(
                matches!(&result, Err(Error::Usage(m)) if m == "title needs exactly one <subject>"),
                "{result:?}"
            );
            assert_eq!(out, "");
        }
    }

    #[test]
    fn title_output_that_cannot_be_written_is_io_error() {
        let result = title(
            &["fix(db): close pool (#1)"],
            &mut crate::test_support::BrokenPipe,
        );
        assert!(matches!(&result, Err(Error::Io { context, .. }) if context == "writing output"));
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
