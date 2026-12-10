//! Changelog gate: entries are in the documented shape, new ones go under
//! `[Unreleased]`, and released entries never change
//! (docs/dev/changelog.md#penegakan). Whether a change needs an entry at all
//! is decided in review: only what users need to know is recorded.

use std::fmt;
use std::io::Write;
use std::path::Path;

use crate::Outcome;
use crate::error::Error;
use crate::git;
use crate::policy::CATEGORIES;

/// A rule the changelog breaks; `line` is 1-based in the new file.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Problem {
    MissingUnreleased,
    BadVersionHeading { line: usize },
    ReleasedChanged(String),
    ReleasedRemoved(String),
    ReleasedAdded(String),
    UnknownCategory { line: usize, name: String },
    DuplicateCategory { line: usize, name: String },
    EmptyCategory { line: usize, name: String },
    EntryOutsideCategory { line: usize },
    BadEntry { line: usize },
    UnexpectedText { line: usize },
}

/// The file this gate checks, relative to the workspace root.
const FILE: &str = "CHANGELOG.md";

/// Heading of the section that collects changes not yet released.
const UNRELEASED: &str = "[Unreleased]";

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingUnreleased => {
                write!(
                    f,
                    "{FILE}: the first version section must be `## {UNRELEASED}`"
                )
            }
            Self::BadVersionHeading { line } => write!(
                f,
                "{FILE}:{line}: version heading must be `## {UNRELEASED}` or `## [X.Y.Z] - YYYY-MM-DD`"
            ),
            Self::ReleasedChanged(v) => write!(f, "{FILE}: released section [{v}] was changed"),
            Self::ReleasedRemoved(v) => write!(f, "{FILE}: released section [{v}] was removed"),
            Self::ReleasedAdded(v) => write!(
                f,
                "{FILE}: section [{v}] added outside a release; add entries under {UNRELEASED}"
            ),
            Self::UnknownCategory { line, name } => {
                write!(f, "{FILE}:{line}: unknown category `{name}`")
            }
            Self::DuplicateCategory { line, name } => {
                write!(
                    f,
                    "{FILE}:{line}: category `{name}` appears twice in this version"
                )
            }
            Self::EmptyCategory { line, name } => {
                write!(f, "{FILE}:{line}: category `{name}` has no entries")
            }
            Self::EntryOutsideCategory { line } => {
                write!(
                    f,
                    "{FILE}:{line}: entry is not under a `### <category>` heading"
                )
            }
            Self::BadEntry { line } => {
                write!(
                    f,
                    "{FILE}:{line}: entry must be one line `- <text> (#<PR>)`"
                )
            }
            Self::UnexpectedText { line } => write!(
                f,
                "{FILE}:{line}: unexpected text; only `### <category>` headings and one-line entries belong here"
            ),
        }
    }
}

/// Runs `changelog <base> [--release]`.
///
/// Compares the working-tree changelog with the one at the merge base of
/// `<base>` and `HEAD`. `--release` allows moving entries into a version
/// section, which only a `release/*` branch does.
pub(crate) fn command(args: &[&str], root: &Path, out: &mut dyn Write) -> Result<Outcome, Error> {
    let (base, release) = match args {
        [base] => (*base, false),
        [base, "--release"] => (*base, true),
        _ => return Err(Error::Usage("changelog needs <base> [--release]".into())),
    };
    if base.starts_with('-') {
        return Err(Error::Usage(
            "base must be a revision, not an option".into(),
        ));
    }
    let merge_base = git::run(root, &["merge-base", "--end-of-options", base, "HEAD"])?;
    let merge_base = merge_base.trim();
    let old = git::run(root, &["show", &format!("{merge_base}:{FILE}")])?;
    let new = std::fs::read_to_string(root.join(FILE))
        .map_err(|e| Error::io(format!("reading {FILE}"), e))?;

    let problems = check(&old, &new, release);

    let mut lines: Vec<String> = problems.iter().map(ToString::to_string).collect();
    let outcome = if problems.is_empty() {
        lines.push(format!("{FILE} ok"));
        Outcome::Passed
    } else {
        lines.push(format!("{} problems in {FILE}", problems.len()));
        Outcome::Failed
    };
    writeln!(out, "{}", lines.join("\n")).map_err(|e| Error::io("writing output", e))?;
    Ok(outcome)
}

/// Lists every rule `new` breaks, given the changelog `old` it replaces.
pub(crate) fn check(old: &str, new: &str, release: bool) -> Vec<Problem> {
    let sections = parse(new);
    let mut problems = Vec::new();
    if sections.first().is_none_or(|s| s.heading != UNRELEASED) {
        problems.push(Problem::MissingUnreleased);
    }
    for section in &sections {
        lint(section, &mut problems);
    }
    if !release {
        compare_released(&parse(old), &sections, &mut problems);
    }
    problems
}

/// A `## ` version section: its heading text and numbered body lines.
struct Section<'a> {
    heading: &'a str,
    line: usize,
    body: Vec<(usize, &'a str)>,
}

/// Splits a changelog into version sections. The preamble before the first
/// `## ` heading is free text, and link reference definitions are ignored
/// because a release rewrites them.
fn parse(text: &str) -> Vec<Section<'_>> {
    let mut sections: Vec<Section<'_>> = Vec::new();
    for (index, text) in text.lines().enumerate() {
        let line = index.saturating_add(1);
        if let Some(heading) = text.strip_prefix("## ") {
            sections.push(Section {
                heading,
                line,
                body: Vec::new(),
            });
        } else if let Some(section) = sections.last_mut()
            && !is_link_reference(text)
        {
            section.body.push((line, text));
        }
    }
    sections
}

fn is_link_reference(text: &str) -> bool {
    text.starts_with('[') && text.contains("]: ")
}

/// The version a heading names (`Unreleased` or `X.Y.Z`), if well formed.
fn version(heading: &str) -> Option<&str> {
    if heading == UNRELEASED {
        return Some("Unreleased");
    }
    let (version, date) = heading.strip_prefix('[')?.split_once("] - ")?;
    (is_semver(version) && is_date(date)).then_some(version)
}

fn is_semver(version: &str) -> bool {
    let parts: Vec<&str> = version.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

fn is_date(date: &str) -> bool {
    date.len() == 10
        && date.bytes().enumerate().all(|(i, b)| {
            if i == 4 || i == 7 {
                b == b'-'
            } else {
                b.is_ascii_digit()
            }
        })
}

/// An open `### ` category while linting: where it starts, its name, and
/// whether an entry has been seen under it.
struct Category<'a> {
    line: usize,
    name: &'a str,
    has_entries: bool,
}

fn lint<'a>(section: &Section<'a>, problems: &mut Vec<Problem>) {
    if version(section.heading).is_none() {
        problems.push(Problem::BadVersionHeading { line: section.line });
    }
    let mut seen: Vec<&str> = Vec::new();
    let mut open: Option<Category<'a>> = None;
    for &(line, text) in &section.body {
        if let Some(name) = text.strip_prefix("### ") {
            close(open.take(), problems);
            if !CATEGORIES.contains(&name) {
                problems.push(Problem::UnknownCategory {
                    line,
                    name: name.to_owned(),
                });
            } else if seen.contains(&name) {
                problems.push(Problem::DuplicateCategory {
                    line,
                    name: name.to_owned(),
                });
            }
            seen.push(name);
            open = Some(Category {
                line,
                name,
                has_entries: false,
            });
        } else if let Some(entry) = text.strip_prefix("- ") {
            if let Some(category) = open.as_mut() {
                category.has_entries = true;
                if !is_entry(entry) {
                    problems.push(Problem::BadEntry { line });
                }
            } else {
                problems.push(Problem::EntryOutsideCategory { line });
            }
        } else if !text.trim().is_empty() {
            problems.push(Problem::UnexpectedText { line });
        }
    }
    close(open, problems);
}

fn close(category: Option<Category<'_>>, problems: &mut Vec<Problem>) {
    if let Some(c) = category.filter(|c| !c.has_entries) {
        problems.push(Problem::EmptyCategory {
            line: c.line,
            name: c.name.to_owned(),
        });
    }
}

/// Whether `entry` (after the `- `) is text followed by ` (<references>)`:
/// PR numbers, commit hashes for changes merged before pull requests, and
/// security advisory IDs, separated by `, `.
fn is_entry(entry: &str) -> bool {
    let Some((text, references)) = entry
        .strip_suffix(')')
        .and_then(|rest| rest.rsplit_once(" ("))
    else {
        return false;
    };
    !text.trim().is_empty() && references.split(", ").all(is_reference)
}

/// `#<PR>`, a lower-case commit hash of 7 to 40 digits, or `GHSA-xxxx-xxxx-xxxx`.
fn is_reference(reference: &str) -> bool {
    if let Some(number) = reference.strip_prefix('#') {
        return !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit());
    }
    if let Some(advisory) = reference.strip_prefix("GHSA-") {
        let groups: Vec<&str> = advisory.split('-').collect();
        return groups.len() == 3
            && groups.iter().all(|group| {
                group.len() == 4
                    && group
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
            });
    }
    (7..=40).contains(&reference.len())
        && reference
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Released sections must stay byte-for-byte the same, apart from trailing
/// blank lines; new ones only appear in a release.
fn compare_released(old: &[Section<'_>], new: &[Section<'_>], problems: &mut Vec<Problem>) {
    for before in old {
        let Some(v) = released(before) else { continue };
        match new.iter().find(|s| released(s) == Some(v)) {
            None => problems.push(Problem::ReleasedRemoved(v.to_owned())),
            Some(after) if after.heading != before.heading || content(after) != content(before) => {
                problems.push(Problem::ReleasedChanged(v.to_owned()));
            }
            Some(_) => {}
        }
    }
    for after in new {
        if let Some(v) = released(after)
            && !old.iter().any(|s| released(s) == Some(v))
        {
            problems.push(Problem::ReleasedAdded(v.to_owned()));
        }
    }
}

fn released<'a>(section: &Section<'a>) -> Option<&'a str> {
    version(section.heading).filter(|v| *v != "Unreleased")
}

fn content<'a>(section: &Section<'a>) -> Vec<&'a str> {
    let mut lines: Vec<&str> = section.body.iter().map(|&(_, text)| text).collect();
    while lines.last().is_some_and(|l| l.trim().is_empty()) {
        lines.pop();
    }
    lines
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    const HEAD: &str = "# Changelog\n\nIntro.\n\n";

    fn file(body: &str) -> String {
        format!("{HEAD}{body}")
    }

    /// Line number in `file(body)` of the line in `body` that starts with `needle`.
    fn line_of(body: &str, needle: &str) -> usize {
        let full = file(body);
        full.lines()
            .position(|l| l.starts_with(needle))
            .unwrap()
            .saturating_add(1)
    }

    const RELEASED: &str = "## [0.1.0] - 2026-12-20\n\n### Added\n- Protokol berversi. (#1)\n";

    // positive

    #[test]
    fn check_valid_unreleased_entry_passes() {
        let old = file(&format!("## [Unreleased]\n\n{RELEASED}"));
        let new = file(&format!(
            "## [Unreleased]\n\n### Added\n- dukungan DNS-01. (#2)\n\n{RELEASED}"
        ));
        assert_eq!(check(&old, &new, false), []);
    }

    #[test]
    fn check_every_category_is_accepted() {
        for category in [
            "Added",
            "Changed",
            "Deprecated",
            "Removed",
            "Fixed",
            "Security",
        ] {
            let new = file(&format!("## [Unreleased]\n\n### {category}\n- x. (#1)\n"));
            assert_eq!(check("", &new, false), [], "{category}");
        }
    }

    #[test]
    fn check_blank_lines_between_entries_are_accepted() {
        let new = file("## [Unreleased]\n\n### Added\n- First. (#1)\n\n- Second. (#2)\n");
        assert_eq!(check("", &new, false), []);
    }

    #[test]
    fn check_every_reference_form_is_accepted() {
        for reference in [
            "(#8)",
            "(#5, #8)",
            "(deea72f)",
            "(deea72f6a1b2c3d4e5f60718293a4b5c6d7e8f90)",
            "(GHSA-abcd-efgh-2345, #61)",
        ] {
            let new = file(&format!(
                "## [Unreleased]\n\n### Added\n- Something. {reference}\n"
            ));
            assert_eq!(check("", &new, false), [], "{reference}");
        }
    }

    #[test]
    fn check_empty_unreleased_is_accepted() {
        let new = file(&format!("## [Unreleased]\n\n{RELEASED}"));
        assert_eq!(check(&new, &new, false), []);
    }

    #[test]
    fn check_link_reference_footer_is_ignored() {
        let old = file(&format!(
            "## [Unreleased]\n\n{RELEASED}\n[Unreleased]: https://x/compare/v0.1.0...HEAD\n"
        ));
        let new = file(&format!(
            "## [Unreleased]\n\n### Fixed\n- y. (#3)\n\n{RELEASED}\n[Unreleased]: https://x/compare/v0.1.1...HEAD\n[0.1.0]: https://x/v0.1.0\n"
        ));
        assert_eq!(check(&old, &new, false), []);
    }

    #[test]
    fn check_release_mode_allows_moving_entries_into_a_version() {
        let old = file("## [Unreleased]\n\n### Added\n- Protokol berversi. (#1)\n");
        let new = file(&format!("## [Unreleased]\n\n{RELEASED}"));
        assert_eq!(check(&old, &new, true), []);
    }

    // released sections

    #[test]
    fn check_changed_released_entry_is_reported() {
        let old = file(&format!("## [Unreleased]\n\n{RELEASED}"));
        let new = file(&format!(
            "## [Unreleased]\n\n{}",
            RELEASED.replace("berversi", "baru")
        ));
        assert_eq!(
            check(&old, &new, false),
            [Problem::ReleasedChanged("0.1.0".into())]
        );
    }

    #[test]
    fn check_trailing_blank_lines_in_released_section_do_not_count_as_change() {
        let old = file(&format!("## [Unreleased]\n\n{RELEASED}"));
        let new = file(&format!("## [Unreleased]\n\n{RELEASED}\n\n"));
        assert_eq!(check(&old, &new, false), []);
    }

    #[test]
    fn check_removed_released_section_is_reported() {
        let old = file(&format!("## [Unreleased]\n\n{RELEASED}"));
        let new = file("## [Unreleased]\n");
        assert_eq!(
            check(&old, &new, false),
            [Problem::ReleasedRemoved("0.1.0".into())]
        );
    }

    #[test]
    fn check_new_released_section_outside_release_is_reported() {
        let old = file("## [Unreleased]\n");
        let new = file(&format!("## [Unreleased]\n\n{RELEASED}"));
        assert_eq!(
            check(&old, &new, false),
            [Problem::ReleasedAdded("0.1.0".into())]
        );
    }

    #[test]
    fn check_release_mode_still_lints_structure() {
        let new = file("## [Unreleased]\n\n## [0.1.0] - 2026-12-20\n\n### Misc\n- x. (#1)\n");
        assert_eq!(
            check("", &new, true),
            [Problem::UnknownCategory {
                line: line_of(
                    "## [Unreleased]\n\n## [0.1.0] - 2026-12-20\n\n### Misc\n- x. (#1)\n",
                    "### Misc"
                ),
                name: "Misc".into()
            }]
        );
    }

    // structure

    #[test]
    fn check_missing_unreleased_is_reported() {
        let new = file(RELEASED);
        assert_eq!(check("", &new, true), [Problem::MissingUnreleased]);
    }

    #[test]
    fn check_unreleased_must_be_first_version() {
        let body = format!("{RELEASED}\n## [Unreleased]\n");
        let problems = check("", &file(&body), true);
        assert!(
            problems.contains(&Problem::MissingUnreleased),
            "{problems:?}"
        );
    }

    #[test]
    fn check_bad_version_headings_are_reported() {
        for heading in [
            "## Unreleased",
            "## [unreleased]",
            "## [0.1] - 2026-12-20",
            "## [0.1.0]",
            "## [0.1.0] - 2026-12",
            "## [0.1.0] - 26-12-20",
            "## [v0.1.0] - 2026-12-20",
            "## [0.1.x] - 2026-12-20",
            "## [0.1.0] - 2026-1a-20",
            "## [0..0] - 2026-12-20",
        ] {
            let body = format!("## [Unreleased]\n\n{heading}\n");
            let line = line_of(&body, heading);
            assert_eq!(
                check("", &file(&body), true),
                [Problem::BadVersionHeading { line }],
                "{heading}"
            );
        }
    }

    #[test]
    fn check_unknown_category_is_reported() {
        let body = "## [Unreleased]\n\n### Misc\n- x. (#1)\n";
        assert_eq!(
            check("", &file(body), false),
            [Problem::UnknownCategory {
                line: line_of(body, "### Misc"),
                name: "Misc".into()
            }]
        );
    }

    #[test]
    fn check_internal_is_no_longer_a_category() {
        let body = "## [Unreleased]\n\n### Internal\n- x. (#1)\n";
        assert_eq!(
            check("", &file(body), false),
            [Problem::UnknownCategory {
                line: line_of(body, "### Internal"),
                name: "Internal".into()
            }]
        );
    }

    #[test]
    fn check_category_is_case_sensitive() {
        let body = "## [Unreleased]\n\n### added\n- x. (#1)\n";
        assert_eq!(
            check("", &file(body), false),
            [Problem::UnknownCategory {
                line: line_of(body, "### added"),
                name: "added".into()
            }]
        );
    }

    #[test]
    fn check_duplicate_category_in_one_version_is_reported() {
        let body = "## [Unreleased]\n\n### Added\n- x. (#1)\n\n### Fixed\n- y. (#2)\n\n### Added\n- z. (#3)\n";
        let line = file(body)
            .lines()
            .collect::<Vec<_>>()
            .iter()
            .rposition(|l| *l == "### Added")
            .unwrap()
            + 1;
        assert_eq!(
            check("", &file(body), false),
            [Problem::DuplicateCategory {
                line,
                name: "Added".into()
            }]
        );
    }

    #[test]
    fn check_same_category_in_different_versions_is_fine() {
        let old = file(&format!("## [Unreleased]\n\n{RELEASED}"));
        let new = file(&format!(
            "## [Unreleased]\n\n### Added\n- x. (#1)\n\n{RELEASED}"
        ));
        assert_eq!(check(&old, &new, false), []);
    }

    #[test]
    fn check_empty_category_is_reported() {
        let body = "## [Unreleased]\n\n### Added\n\n### Fixed\n- y. (#2)\n\n### Security\n";
        assert_eq!(
            check("", &file(body), false),
            [
                Problem::EmptyCategory {
                    line: line_of(body, "### Added"),
                    name: "Added".into()
                },
                Problem::EmptyCategory {
                    line: line_of(body, "### Security"),
                    name: "Security".into()
                },
            ]
        );
    }

    #[test]
    fn check_entry_before_any_category_is_reported() {
        let body = "## [Unreleased]\n\n- x. (#1)\n";
        assert_eq!(
            check("", &file(body), false),
            [Problem::EntryOutsideCategory {
                line: line_of(body, "- x.")
            }]
        );
    }

    #[test]
    fn check_malformed_entries_are_reported() {
        for entry in [
            "- No reference.",
            "- No space before it.(#1)",
            "- Empty reference. ()",
            "- Bare hash. (#)",
            "- Not a number. (#1a)",
            "- Not a list. (#1,#2)",
            "- Trailing comma. (#1, )",
            "- Unclosed. (#1",
            "- Text after it. (#1) more",
            "- Number without hash. (1)",
            "- Short hash. (deea72)",
            "- Upper-case hash. (DEEA72F)",
            "- Too long a hash. (deea72f6a1b2c3d4e5f60718293a4b5c6d7e8f901)",
            "- Bad advisory. (GHSA-abcd-efgh)",
            "- Advisory with bad letters. (GHSA-ABCD-efgh-2345)",
            "- Words. (see #1)",
            "- (#1)",
            "-  (#1)",
            "- ",
            "-No space. (#1)",
            "* Star. (#1)",
        ] {
            let body = format!("## [Unreleased]\n\n### Added\n- Fine. (#1)\n{entry}\n");
            // The line after the valid entry.
            let line = line_of(&body, "- Fine.").saturating_add(1);
            let expected = if entry.starts_with("- ") {
                Problem::BadEntry { line }
            } else {
                Problem::UnexpectedText { line }
            };
            assert_eq!(check("", &file(&body), false), [expected], "{entry:?}");
        }
    }

    #[test]
    fn check_continuation_lines_are_unexpected() {
        let body = "## [Unreleased]\n\n### Added\n- First line\n  continues here. (#1)\n";
        let problems = check("", &file(body), false);
        assert_eq!(
            problems,
            [
                Problem::BadEntry {
                    line: line_of(body, "- First line")
                },
                Problem::UnexpectedText {
                    line: line_of(body, "  continues")
                },
            ]
        );
    }

    #[test]
    fn check_continuation_without_entry_is_unexpected() {
        let body = "## [Unreleased]\n\n### Added\n  dangling text\n- x. (#1)\n";
        assert_eq!(
            check("", &file(body), false),
            [Problem::UnexpectedText {
                line: line_of(body, "  dangling")
            }]
        );
    }

    #[test]
    fn check_continuation_after_blank_line_is_unexpected() {
        let body = "## [Unreleased]\n\n### Added\n- x. (#1)\n\n  orphan\n";
        assert_eq!(
            check("", &file(body), false),
            [Problem::UnexpectedText {
                line: line_of(body, "  orphan")
            }]
        );
    }

    #[test]
    fn check_free_text_inside_version_is_unexpected() {
        let body = "## [Unreleased]\n\nSome prose.\n\n### Added\n- x. (#1)\n";
        assert_eq!(
            check("", &file(body), false),
            [Problem::UnexpectedText {
                line: line_of(body, "Some prose")
            }]
        );
    }

    #[test]
    fn check_bracketed_text_that_is_not_a_link_reference_is_unexpected() {
        let body = "## [Unreleased]\n\n### Added\n- x. (#1)\n[draft] note\n";
        assert_eq!(
            check("", &file(body), false),
            [Problem::UnexpectedText {
                line: line_of(body, "[draft]")
            }]
        );
    }

    #[test]
    fn check_preamble_is_free_text() {
        let new = "# Changelog\n\n- not an entry\n### not a category\n\n## [Unreleased]\n";
        assert_eq!(check("", new, false), []);
    }

    #[test]
    fn check_crlf_file_is_handled_like_lf() {
        let new = file("## [Unreleased]\n\n### Added\n- x. (#1)\n").replace('\n', "\r\n");
        assert_eq!(check("", &new, false), []);
    }

    // display

    #[test]
    fn problem_messages_name_line_and_rule() {
        let cases = [
            (
                Problem::MissingUnreleased,
                "CHANGELOG.md: the first version section must be `## [Unreleased]`",
            ),
            (
                Problem::BadVersionHeading { line: 3 },
                "CHANGELOG.md:3: version heading must be `## [Unreleased]` or `## [X.Y.Z] - YYYY-MM-DD`",
            ),
            (
                Problem::ReleasedChanged("0.1.0".into()),
                "CHANGELOG.md: released section [0.1.0] was changed",
            ),
            (
                Problem::ReleasedRemoved("0.1.0".into()),
                "CHANGELOG.md: released section [0.1.0] was removed",
            ),
            (
                Problem::ReleasedAdded("0.1.0".into()),
                "CHANGELOG.md: section [0.1.0] added outside a release; add entries under [Unreleased]",
            ),
            (
                Problem::UnknownCategory {
                    line: 4,
                    name: "Misc".into(),
                },
                "CHANGELOG.md:4: unknown category `Misc`",
            ),
            (
                Problem::DuplicateCategory {
                    line: 5,
                    name: "Added".into(),
                },
                "CHANGELOG.md:5: category `Added` appears twice in this version",
            ),
            (
                Problem::EmptyCategory {
                    line: 6,
                    name: "Fixed".into(),
                },
                "CHANGELOG.md:6: category `Fixed` has no entries",
            ),
            (
                Problem::EntryOutsideCategory { line: 7 },
                "CHANGELOG.md:7: entry is not under a `### <category>` heading",
            ),
            (
                Problem::BadEntry { line: 8 },
                "CHANGELOG.md:8: entry must be one line `- <text> (#<PR>)`",
            ),
            (
                Problem::UnexpectedText { line: 10 },
                "CHANGELOG.md:10: unexpected text; only `### <category>` headings and one-line entries belong here",
            ),
        ];
        for (problem, text) in cases {
            assert_eq!(problem.to_string(), text);
        }
    }
}
