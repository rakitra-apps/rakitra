//! `xtask openapi`: writes `docs/api/openapi.json` from `rakitra-api`.
//!
//! A test in `rakitra-api` fails while the committed file differs from the
//! code, so the document clients read never drifts from the server.

use std::fs;
use std::io::{self, Write};
use std::path::Path;

use crate::Outcome;
use crate::error::Error;

/// Where the document lives, relative to the workspace root.
pub(crate) const DOCUMENT: &str = "docs/api/openapi.json";

/// Runs `xtask openapi [--check]`.
///
/// Without arguments it writes the document; with `--check` it only
/// reports whether the committed one is current.
pub(crate) fn command(args: &[&str], root: &Path, out: &mut dyn Write) -> Result<Outcome, Error> {
    let check = match args {
        [] => false,
        ["--check"] => true,
        _ => return Err(Error::Usage("openapi takes only --check".into())),
    };
    let generated = generate()?;
    let path = root.join(DOCUMENT);
    let current = match fs::read_to_string(&path) {
        Ok(text) => Some(text),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(Error::io(format!("reading {DOCUMENT}"), e)),
    };
    let (outcome, message) = match (current == Some(generated.clone()), check) {
        (true, _) => (Outcome::Passed, format!("{DOCUMENT} is up to date\n")),
        (false, true) => (
            Outcome::Failed,
            format!("{DOCUMENT} is out of date; run `cargo xtask openapi`\n"),
        ),
        (false, false) => {
            if let Some(dir) = path.parent() {
                fs::create_dir_all(dir).map_err(|e| Error::io("creating docs/api", e))?;
            }
            fs::write(&path, &generated)
                .map_err(|e| Error::io(format!("writing {DOCUMENT}"), e))?;
            (Outcome::Passed, format!("wrote {DOCUMENT}\n"))
        }
    };
    out.write_all(message.as_bytes())
        .map_err(|e| Error::io("writing output", e))?;
    Ok(outcome)
}

/// The document as committed: pretty JSON with a final newline.
fn generate() -> Result<String, Error> {
    rakitra_api::openapi()
        .to_pretty_json()
        .map(|text| text + "\n")
        .map_err(|e| Error::io("serializing the openapi document", io::Error::other(e)))
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;
    use crate::test_support::BrokenPipe;

    fn run(args: &[&str], root: &Path) -> (Result<Outcome, Error>, String) {
        let mut out = Vec::new();
        let result = command(args, root, &mut out);
        (result, String::from_utf8(out).unwrap())
    }

    #[test]
    fn writes_the_document_and_then_finds_it_current() {
        let root = tempfile::tempdir().unwrap();

        let (result, text) = run(&[], root.path());
        assert_eq!(result.unwrap(), Outcome::Passed);
        assert_eq!(text, "wrote docs/api/openapi.json\n");
        let written = fs::read_to_string(root.path().join(DOCUMENT)).unwrap();
        assert!(
            written.starts_with("{\n  \"openapi\": \"3.1.0\""),
            "{written}"
        );
        assert!(written.ends_with("}\n"));

        for args in [&[][..], &["--check"][..]] {
            let (result, text) = run(args, root.path());
            assert_eq!(result.unwrap(), Outcome::Passed);
            assert_eq!(text, "docs/api/openapi.json is up to date\n");
        }
    }

    #[test]
    fn check_reports_a_missing_or_stale_document_without_writing() {
        let root = tempfile::tempdir().unwrap();

        let (result, text) = run(&["--check"], root.path());
        assert_eq!(result.unwrap(), Outcome::Failed);
        assert_eq!(
            text,
            "docs/api/openapi.json is out of date; run `cargo xtask openapi`\n"
        );
        assert!(!root.path().join("docs").exists());

        fs::create_dir_all(root.path().join("docs/api")).unwrap();
        fs::write(root.path().join(DOCUMENT), "{}\n").unwrap();
        let (result, _) = run(&["--check"], root.path());
        assert_eq!(result.unwrap(), Outcome::Failed);
        assert_eq!(
            fs::read_to_string(root.path().join(DOCUMENT)).unwrap(),
            "{}\n"
        );
    }

    #[test]
    fn writing_replaces_a_stale_document() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join("docs/api")).unwrap();
        fs::write(root.path().join(DOCUMENT), "{}\n").unwrap();

        let (result, _) = run(&[], root.path());

        assert_eq!(result.unwrap(), Outcome::Passed);
        assert_eq!(
            fs::read_to_string(root.path().join(DOCUMENT)).unwrap(),
            generate().unwrap()
        );
    }

    #[test]
    fn other_arguments_are_usage_errors() {
        let root = tempfile::tempdir().unwrap();
        for args in [&["--fix"][..], &["--check", "--check"][..]] {
            let (result, _) = run(args, root.path());
            assert!(result.unwrap_err().is_usage(), "{args:?}");
        }
    }

    #[test]
    fn unreadable_or_unwritable_paths_are_errors() {
        let root = tempfile::tempdir().unwrap();
        // A directory where the file should be cannot be read as text.
        fs::create_dir_all(root.path().join(DOCUMENT)).unwrap();
        let (result, _) = run(&[], root.path());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .starts_with("reading docs/api"),
            "reading"
        );

        let root = tempfile::tempdir().unwrap();
        // A parent nobody may write to takes no new directory.
        let docs = root.path().join("docs");
        fs::create_dir(&docs).unwrap();
        fs::set_permissions(&docs, fs::Permissions::from_mode(0o500)).unwrap();
        let (result, _) = run(&[], root.path());
        fs::set_permissions(&docs, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(result.unwrap_err().to_string(), "creating docs/api");

        let root = tempfile::tempdir().unwrap();
        // A directory nobody may write to takes no new file.
        let dir = root.path().join("docs/api");
        fs::create_dir_all(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o500)).unwrap();
        let (result, _) = run(&[], root.path());
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(
            result.unwrap_err().to_string(),
            "writing docs/api/openapi.json"
        );
    }

    #[test]
    fn a_closed_output_is_an_error() {
        let root = tempfile::tempdir().unwrap();

        let error = command(&["--check"], root.path(), &mut BrokenPipe).unwrap_err();

        assert_eq!(error.to_string(), "writing output");
    }
}
