//! Development tasks for the Rakitra workspace.
//!
//! These are the gate checks behind `just check`. CI runs the same commands,
//! so a green local run predicts a green pipeline.

// Lets the branch coverage job leave test code out (docs/dev/testing.md#coverage).
#![cfg_attr(all(coverage_nightly, test), feature(coverage_attribute))]

mod changelog;
mod commits;
mod coverage;
mod error;
mod git;
mod links;
mod openapi;
mod policy;
mod tokens;

use std::ffi::OsString;
use std::io::Write;
use std::path::Path;
use std::process::ExitCode;

use crate::error::Error;

const USAGE: &str = "\
usage: xtask <command>

commands:
  coverage <llvm-cov.json> [--min <percent>] [--only <metric>]
      check line, region, function and branch coverage per crate and in
      total (default minimum 95); --only checks one of them
  changelog <base> [--release]
      check that CHANGELOG.md follows docs/dev/changelog.md and that
      sections released before <base> are untouched
      (--release allows moving entries into a new version)
  commits <base>
      check every commit in <base>..HEAD for conventional commit format
      and a DCO sign-off
  title <subject>
      check one subject line, such as a pull request title with the
      ` (#N)` a squash merge adds, for conventional commit format
  links
      check that relative links and #anchors in tracked Markdown files
      resolve (vendored .claude/ content is skipped)
  openapi [--check]
      write docs/api/openapi.json from rakitra-api (--check only reports
      whether the committed document is current)
  tokens [--check]
      check design/tokens.json (roles, values, WCAG contrast) and write the
      files made from it (--check only reports whether they are current)
  help
      show this text
";

/// Exit code for a check that ran and found problems, or could not run.
const FAILED: u8 = 1;
/// Exit code for a command line that could not be understood.
const USAGE_ERROR: u8 = 2;

/// Verdict of a check that ran to completion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// Nothing to report.
    Passed,
    /// The check found problems and printed them.
    Failed,
}

/// Runs one command and returns the process exit code.
///
/// `root` is the workspace root; findings go to `out`, errors to `err`.
pub fn run(args: &[OsString], root: &Path, out: &mut dyn Write, err: &mut dyn Write) -> ExitCode {
    match dispatch(args, root, out) {
        Ok(Outcome::Passed) => ExitCode::SUCCESS,
        Ok(Outcome::Failed) => ExitCode::from(FAILED),
        Err(e) => report_error(&e, err),
    }
}

/// Reports that the workspace root (the current directory) is unreadable.
pub fn startup_failed(source: std::io::Error, err: &mut dyn Write) -> ExitCode {
    report_error(&Error::io("reading the current directory", source), err)
}

fn report_error(e: &Error, err: &mut dyn Write) -> ExitCode {
    let causes = std::iter::successors(std::error::Error::source(e), |cause| cause.source());
    let mut text = format!("error: {e}\n");
    text.extend(causes.map(|cause| format!("  caused by: {cause}\n")));
    if e.is_usage() {
        text.push('\n');
        text.push_str(USAGE);
    }
    // If stderr itself is gone there is nowhere left to report to; the exit
    // code still tells the caller that the command failed.
    let _ = err.write_all(text.as_bytes());
    ExitCode::from(if e.is_usage() { USAGE_ERROR } else { FAILED })
}

fn dispatch(args: &[OsString], root: &Path, out: &mut dyn Write) -> Result<Outcome, Error> {
    let args = args
        .iter()
        .map(|a| {
            a.to_str()
                .ok_or_else(|| Error::Usage("arguments must be valid utf-8".into()))
        })
        .collect::<Result<Vec<_>, _>>()?;
    match args.as_slice() {
        ["coverage", rest @ ..] => coverage::command(rest, root, out),
        ["changelog", rest @ ..] => changelog::command(rest, root, out),
        ["commits", rest @ ..] => commits::command(rest, root, out),
        ["title", rest @ ..] => commits::title(rest, out),
        ["links", rest @ ..] => links::command(rest, root, out),
        ["openapi", rest @ ..] => openapi::command(rest, root, out),
        ["tokens", rest @ ..] => tokens::command(rest, root, out),
        ["help" | "--help" | "-h"] => {
            out.write_all(USAGE.as_bytes())
                .map_err(|e| Error::io("writing output", e))?;
            Ok(Outcome::Passed)
        }
        [] => Err(Error::Usage("missing command".into())),
        [other, ..] => Err(Error::Usage(format!("unknown command `{other}`"))),
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
pub(crate) mod test_support {
    use std::io::{self, Write};

    /// A writer whose reader has gone away.
    pub(crate) struct BrokenPipe;

    impl Write for BrokenPipe {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::from(io::ErrorKind::BrokenPipe))
        }

        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::from(io::ErrorKind::BrokenPipe))
        }
    }

    #[test]
    fn broken_pipe_fails_every_operation() {
        assert!(BrokenPipe.write(b"x").is_err());
        assert!(BrokenPipe.flush().is_err());
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    fn run_with(args: &[&str]) -> (ExitCode, String, String) {
        let args: Vec<OsString> = args.iter().map(OsString::from).collect();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run(&args, Path::new("/nonexistent"), &mut out, &mut err);
        (
            code,
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
        )
    }

    #[test]
    fn run_help_prints_usage_and_succeeds() {
        for flag in ["help", "--help", "-h"] {
            let (code, out, err) = run_with(&[flag]);
            assert_eq!(code, ExitCode::SUCCESS);
            assert_eq!(out, USAGE);
            assert_eq!(err, "");
        }
    }

    #[test]
    fn run_without_command_is_usage_error() {
        let (code, out, err) = run_with(&[]);

        assert_eq!(code, ExitCode::from(USAGE_ERROR));
        assert_eq!(out, "");
        assert_eq!(err, format!("error: missing command\n\n{USAGE}"));
    }

    #[test]
    fn run_unknown_command_is_usage_error() {
        let (code, _, err) = run_with(&["deploy", "x"]);

        assert_eq!(code, ExitCode::from(USAGE_ERROR));
        assert!(
            err.starts_with("error: unknown command `deploy`\n\nusage:"),
            "{err}"
        );
    }

    #[test]
    fn run_help_with_extra_argument_is_usage_error() {
        let (code, _, _) = run_with(&["help", "x"]);
        assert_eq!(code, ExitCode::from(USAGE_ERROR));
    }

    #[test]
    fn run_io_error_prints_cause_chain_without_usage() {
        let (code, _, err) = run_with(&["coverage", "/nonexistent/cov.json"]);

        assert_eq!(code, ExitCode::from(FAILED));
        assert!(
            err.starts_with("error: reading coverage report /nonexistent/cov.json\n  caused by: "),
            "{err}"
        );
        assert!(!err.contains("usage:"), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn run_non_utf8_argument_is_usage_error() {
        use std::os::unix::ffi::OsStringExt;

        let args = [OsString::from_vec(vec![b'h', 0xff])];
        let (mut out, mut err) = (Vec::new(), Vec::new());

        let code = run(&args, Path::new("/"), &mut out, &mut err);

        assert_eq!(code, ExitCode::from(USAGE_ERROR));
        assert!(
            String::from_utf8(err)
                .unwrap()
                .starts_with("error: arguments must be valid utf-8\n")
        );
    }

    #[test]
    fn run_help_with_broken_stdout_fails() {
        let (mut err, args) = (Vec::new(), [OsString::from("help")]);

        let code = run(
            &args,
            Path::new("/"),
            &mut test_support::BrokenPipe,
            &mut err,
        );

        assert_eq!(code, ExitCode::from(FAILED));
        assert!(
            String::from_utf8(err)
                .unwrap()
                .starts_with("error: writing output\n")
        );
    }

    #[test]
    fn startup_failed_reports_cause_and_fails() {
        let mut err = Vec::new();

        let code = startup_failed(std::io::Error::other("gone"), &mut err);

        assert_eq!(code, ExitCode::from(FAILED));
        assert_eq!(
            String::from_utf8(err).unwrap(),
            "error: reading the current directory\n  caused by: gone\n"
        );
    }

    #[test]
    fn run_error_with_broken_stderr_still_returns_code() {
        let code = run(
            &[],
            Path::new("/"),
            &mut Vec::new(),
            &mut test_support::BrokenPipe,
        );
        assert_eq!(code, ExitCode::from(USAGE_ERROR));
    }
}
