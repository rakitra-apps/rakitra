//! Documentation gate: every relative link in the repository's Markdown
//! points at a file that exists, and every `#anchor` at a real heading
//! (docs/dev/code-review.md#1-gate-otomatis-ci).

use std::ffi::OsStr;
use std::fmt;
use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf};

use crate::Outcome;
use crate::error::Error;
use crate::git;

/// Why a link is broken.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Reason {
    MissingFile,
    MissingAnchor(String),
    OutsideRepository,
    BadEncoding,
}

/// Vendored skill content links into its upstream repositories, so it is
/// not checked against this tree.
const SKIPPED_PREFIX: &str = ".claude/";

impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingFile => f.write_str("no such file"),
            Self::MissingAnchor(anchor) => write!(f, "no heading for `#{anchor}`"),
            Self::OutsideRepository => f.write_str("points outside the repository"),
            Self::BadEncoding => f.write_str("invalid percent-encoding"),
        }
    }
}

/// Runs `links`: checks every link in every tracked Markdown file.
pub(crate) fn command(args: &[&str], root: &Path, out: &mut dyn Write) -> Result<Outcome, Error> {
    if !args.is_empty() {
        return Err(Error::Usage("links takes no arguments".into()));
    }
    let listing = git::run(root, &["ls-files", "-z", "--", "*.md"])?;
    let mut lines = Vec::new();
    let mut checked = 0_usize;
    for name in listing
        .split('\0')
        .filter(|n| !n.is_empty() && !n.starts_with(SKIPPED_PREFIX))
    {
        let file = root.join(name);
        let text =
            fs::read_to_string(&file).map_err(|e| Error::io(format!("reading {name}"), e))?;
        for (line, target) in links(&text) {
            checked = checked.saturating_add(1);
            if let Some(reason) = check_link(root, &file, &target) {
                lines.push(format!("{name}:{line}: `{target}`: {reason}"));
            }
        }
    }
    let broken = lines.len();
    let outcome = if broken == 0 {
        lines.push(format!("{checked} links checked, all valid"));
        Outcome::Passed
    } else {
        lines.push(format!("{checked} links checked, {broken} broken"));
        Outcome::Failed
    };
    writeln!(out, "{}", lines.join("\n")).map_err(|e| Error::io("writing output", e))?;
    Ok(outcome)
}

/// Finds link targets with their 1-based line numbers: inline links and
/// images, and reference definitions. Code blocks and code spans are skipped.
pub(crate) fn links(markdown: &str) -> Vec<(usize, String)> {
    let mut found = Vec::new();
    let mut in_fence = false;
    for (index, line) in markdown.lines().enumerate() {
        let number = index.saturating_add(1);
        if is_fence(line) {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        let text = strip_code_spans(line);
        if let Some(target) = reference_definition(&text) {
            found.push((number, target.to_owned()));
            continue;
        }
        let mut rest = text.as_str();
        while let Some((_, after)) = rest.split_once("](") {
            let (target, remaining) = inline_target(after);
            if let Some(target) = target.filter(|t| !t.is_empty()) {
                found.push((number, target.to_owned()));
            }
            rest = remaining;
        }
    }
    found
}

fn is_fence(line: &str) -> bool {
    let line = line.trim_start();
    line.starts_with("```") || line.starts_with("~~~")
}

/// Removes `code spans`, so links shown as code are not checked.
fn strip_code_spans(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(start) = rest.find('`') {
        let (before, from) = rest.split_at(start);
        out.push_str(before);
        let body = from.trim_start_matches('`');
        let marker = "`".repeat(from.len().saturating_sub(body.len()));
        if let Some((_, after)) = body.split_once(marker.as_str()) {
            rest = after;
        } else {
            out.push_str(from);
            rest = "";
        }
    }
    out.push_str(rest);
    out
}

/// `[label]: target "title"`.
fn reference_definition(text: &str) -> Option<&str> {
    let (label, after) = text.trim_start().strip_prefix('[')?.split_once("]:")?;
    if label.is_empty() || label.contains(']') {
        return None;
    }
    let target = after.split_whitespace().next()?;
    Some(target.trim_start_matches('<').trim_end_matches('>'))
}

/// The target of `](target "title")` or `](<target>)`, and the text after it.
fn inline_target(after: &str) -> (Option<&str>, &str) {
    if let Some(inner) = after.strip_prefix('<') {
        return match inner.split_once('>') {
            Some((target, rest)) => (Some(target), rest),
            None => (None, ""),
        };
    }
    match after.split_once(')') {
        Some((inside, rest)) => (
            Some(inside.split_whitespace().next().unwrap_or_default()),
            rest,
        ),
        None => (None, ""),
    }
}

/// Anchors GitHub generates for the headings in `markdown`, in order.
pub(crate) fn anchors(markdown: &str) -> Vec<String> {
    let mut slugs: Vec<String> = Vec::new();
    let mut anchors = Vec::new();
    let mut in_fence = false;
    for line in markdown.lines() {
        if is_fence(line) {
            in_fence = !in_fence;
            continue;
        }
        let Some(text) = heading_text(line).filter(|_| !in_fence) else {
            continue;
        };
        let slug = slug(text);
        let seen = slugs.iter().filter(|s| **s == slug).count();
        anchors.push(if seen == 0 {
            slug.clone()
        } else {
            format!("{slug}-{seen}")
        });
        slugs.push(slug);
    }
    anchors
}

/// The text of an ATX heading (`#` to `######` and a space).
fn heading_text(line: &str) -> Option<&str> {
    let text = line.trim_start_matches('#');
    let level = line.len().saturating_sub(text.len());
    if !(1..=6).contains(&level) {
        return None;
    }
    Some(
        text.strip_prefix(' ')?
            .trim()
            .trim_end_matches('#')
            .trim_end(),
    )
}

/// GitHub's heading anchor: lowercase, spaces to `-`, punctuation dropped.
pub(crate) fn slug(heading: &str) -> String {
    heading
        .trim()
        .to_lowercase()
        .chars()
        .filter_map(|c| match c {
            ' ' => Some('-'),
            '-' | '_' => Some(c),
            c if c.is_alphanumeric() => Some(c),
            _ => None,
        })
        .collect()
}

/// Decodes `%XX` escapes; `None` for a malformed escape or invalid UTF-8.
pub(crate) fn percent_decode(text: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(text.len());
    let mut iter = text.bytes();
    while let Some(byte) = iter.next() {
        if byte != b'%' {
            bytes.push(byte);
            continue;
        }
        let pair = [iter.next()?, iter.next()?];
        if !pair.iter().all(u8::is_ascii_hexdigit) {
            return None;
        }
        bytes.push(u8::from_str_radix(std::str::from_utf8(&pair).ok()?, 16).ok()?);
    }
    String::from_utf8(bytes).ok()
}

/// Checks one link found in `file`; `None` means it is fine. URLs with a
/// scheme are not fetched: the gate stays offline and deterministic.
pub(crate) fn check_link(root: &Path, file: &Path, target: &str) -> Option<Reason> {
    if target.contains("://") || target.starts_with("mailto:") {
        return None;
    }
    let (path, anchor) = target
        .split_once('#')
        .map_or((target, None), |(p, a)| (p, Some(a)));
    let Some(path) = percent_decode(path) else {
        return Some(Reason::BadEncoding);
    };
    let joined = if path.is_empty() {
        file.to_path_buf()
    } else if let Some(from_root) = path.strip_prefix('/') {
        root.join(from_root)
    } else {
        file.parent().unwrap_or(root).join(&path)
    };
    let Some(resolved) = normalize(&joined).filter(|p| p.starts_with(root)) else {
        return Some(Reason::OutsideRepository);
    };
    if !resolved.exists() {
        return Some(Reason::MissingFile);
    }
    let anchor = anchor.filter(|a| !a.is_empty())?;
    if resolved.extension() != Some(OsStr::new("md")) {
        return None;
    }
    // A target that cannot be read has no headings, so the anchor is missing.
    let text = fs::read_to_string(&resolved).unwrap_or_default();
    if anchors(&text).contains(&anchor.to_lowercase()) {
        None
    } else {
        Some(Reason::MissingAnchor(anchor.to_owned()))
    }
}

/// Resolves `.` and `..` without touching the filesystem; `None` if `..`
/// climbs above the filesystem root.
fn normalize(path: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                if !out.pop() {
                    return None;
                }
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    Some(out)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    fn found(markdown: &str) -> Vec<(usize, String)> {
        links(markdown)
    }

    fn pair(line: usize, target: &str) -> (usize, String) {
        (line, target.to_owned())
    }

    // links

    #[test]
    fn links_finds_inline_links_with_line_numbers() {
        let md = "# T\n\nSee [a](a.md) and [b](dir/b.md#part).\n![logo](img/logo.svg)\n";
        assert_eq!(
            found(md),
            [
                pair(3, "a.md"),
                pair(3, "dir/b.md#part"),
                pair(4, "img/logo.svg")
            ]
        );
    }

    #[test]
    fn links_drops_title_and_angle_brackets() {
        let md = "[a](a.md \"Title\") [b](<with space.md>)\n";
        assert_eq!(found(md), [pair(1, "a.md"), pair(1, "with space.md")]);
    }

    #[test]
    fn links_finds_reference_definitions() {
        let md = "[ref]: docs/x.md\n  [other]: y.md \"t\"\n";
        assert_eq!(found(md), [pair(1, "docs/x.md"), pair(2, "y.md")]);
    }

    #[test]
    fn links_rejects_reference_definitions_with_empty_or_bracketed_label() {
        assert_eq!(found("[]: x.md\n"), []);
        assert_eq!(found("[a](b.md) [c]: d.md\n"), [pair(1, "b.md")]);
    }

    #[test]
    fn links_skips_fenced_code_blocks() {
        let md = "```md\n[a](inside.md)\n```\n[b](outside.md)\n~~~\n[c](tilde.md)\n~~~\n";
        assert_eq!(found(md), [pair(4, "outside.md")]);
    }

    #[test]
    fn links_skips_inline_code() {
        let md = "`[a](code.md)` and ``[b](x.md)`` but [c](real.md)\n";
        assert_eq!(found(md), [pair(1, "real.md")]);
    }

    #[test]
    fn links_ignores_empty_targets_and_unclosed_links() {
        let md = "[a]() [b](unclosed\n";
        assert_eq!(found(md), []);
    }

    #[test]
    fn links_handles_crlf() {
        assert_eq!(
            found("[a](a.md)\r\n[b](b.md)\r\n"),
            [pair(1, "a.md"), pair(2, "b.md")]
        );
    }

    // slug & anchors

    #[test]
    fn slug_follows_github_rules() {
        let cases = [
            ("Katalog kasus aneh", "katalog-kasus-aneh"),
            ("Mode panel: public & private", "mode-panel-public--private"),
            ("1. Gate otomatis (CI)", "1-gate-otomatis-ci"),
            ("Standar shadcn/ui", "standar-shadcnui"),
            (
                "Fase 5: Landing page & situs dokumentasi",
                "fase-5-landing-page--situs-dokumentasi",
            ),
            ("07 · Desain Web UI", "07--desain-web-ui"),
            ("`rakitra.toml` & snake_case", "rakitratoml--snake_case"),
            ("Ünïcödé Heading", "ünïcödé-heading"),
            ("  padded  ", "padded"),
        ];
        for (heading, expected) in cases {
            assert_eq!(slug(heading), expected, "{heading}");
        }
    }

    #[test]
    fn anchors_numbers_duplicates_and_skips_code() {
        let md = "# Title\n## Setup\n```\n# not a heading\n```\n### Setup\n####### seven\n#nospace\n## Setup ##\n";
        assert_eq!(anchors(md), ["title", "setup", "setup-1", "setup-2"]);
    }

    // percent_decode

    #[test]
    fn percent_decode_decodes_utf8_sequences() {
        assert_eq!(percent_decode("a%20b%C3%A9").as_deref(), Some("a bé"));
        assert_eq!(percent_decode("plain.md").as_deref(), Some("plain.md"));
    }

    #[test]
    fn percent_decode_rejects_bad_sequences() {
        for bad in ["%", "%2", "%zz", "%FF", "a%2"] {
            assert_eq!(percent_decode(bad), None, "{bad}");
        }
    }

    // check_link

    fn tree() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("docs/dev")).unwrap();
        fs::write(root.join("README.md"), "# Rakitra\n## Mulai cepat\n").unwrap();
        fs::write(root.join("docs/a.md"), "# A\n## Bagian satu\n").unwrap();
        fs::write(root.join("docs/dev/b.md"), "# B\n").unwrap();
        fs::write(root.join("docs/with space.md"), "# S\n").unwrap();
        fs::write(root.join("LICENSE"), "text").unwrap();
        dir
    }

    #[test]
    fn check_link_accepts_existing_targets() {
        let dir = tree();
        let root = dir.path();
        let file = root.join("docs/a.md");
        for target in [
            "dev/b.md",
            "../README.md",
            "../README.md#mulai-cepat",
            "#bagian-satu",
            "#BAGIAN-SATU",
            "/LICENSE",
            "../LICENSE#L3",
            "with%20space.md",
            "dev/",
            "https://example.org/x.md",
            "http://localhost/missing",
            "mailto:security@rakitra.org",
            "#",
        ] {
            assert_eq!(check_link(root, &file, target), None, "{target}");
        }
    }

    #[test]
    fn check_link_reports_missing_file() {
        let dir = tree();
        let file = dir.path().join("docs/a.md");
        assert_eq!(
            check_link(dir.path(), &file, "nope.md"),
            Some(Reason::MissingFile)
        );
        assert_eq!(
            check_link(dir.path(), &file, "nope.md#x"),
            Some(Reason::MissingFile)
        );
    }

    #[test]
    fn check_link_reports_missing_anchor() {
        let dir = tree();
        let file = dir.path().join("docs/a.md");
        assert_eq!(
            check_link(dir.path(), &file, "../README.md#nope"),
            Some(Reason::MissingAnchor("nope".into()))
        );
        assert_eq!(
            check_link(dir.path(), &file, "#nope"),
            Some(Reason::MissingAnchor("nope".into()))
        );
    }

    #[test]
    fn check_link_reports_paths_leaving_the_repository() {
        let dir = tree();
        let file = dir.path().join("docs/a.md");
        for target in ["../../etc/passwd", "/../outside.md", "dev/../../../x.md"] {
            assert_eq!(
                check_link(dir.path(), &file, target),
                Some(Reason::OutsideRepository),
                "{target}"
            );
        }
    }

    #[test]
    fn check_link_reports_bad_percent_encoding() {
        let dir = tree();
        let file = dir.path().join("docs/a.md");
        assert_eq!(
            check_link(dir.path(), &file, "a%zz.md"),
            Some(Reason::BadEncoding)
        );
    }

    #[test]
    fn check_link_anchor_into_unreadable_markdown_is_missing_anchor() {
        let dir = tree();
        fs::create_dir(dir.path().join("docs/dir.md")).unwrap();
        let file = dir.path().join("docs/a.md");
        assert_eq!(
            check_link(dir.path(), &file, "dir.md#x"),
            Some(Reason::MissingAnchor("x".into()))
        );
    }

    #[test]
    fn reason_messages() {
        assert_eq!(Reason::MissingFile.to_string(), "no such file");
        assert_eq!(
            Reason::MissingAnchor("x".into()).to_string(),
            "no heading for `#x`"
        );
        assert_eq!(
            Reason::OutsideRepository.to_string(),
            "points outside the repository"
        );
        assert_eq!(Reason::BadEncoding.to_string(), "invalid percent-encoding");
    }

    // command

    #[test]
    fn command_rejects_arguments() {
        let result = command(&["x"], Path::new("/"), &mut Vec::new());
        assert!(matches!(result, Err(Error::Usage(_))), "{result:?}");
    }
}
