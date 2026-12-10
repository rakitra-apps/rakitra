//! Runs `git` with separate arguments, never through a shell.

use std::path::Path;
use std::process::Command;

use crate::error::Error;

/// Runs `git <args>` in `root` and returns its stdout.
///
/// # Errors
///
/// [`Error::Io`] if `git` cannot be started and [`Error::Git`] if it exits
/// with a failure status.
pub(crate) fn run(root: &Path, args: &[&str]) -> Result<String, Error> {
    let output = Command::new("git")
        .args(args)
        .current_dir(root)
        .output()
        .map_err(|e| Error::io(format!("running git {}", args.first().unwrap_or(&"")), e))?;
    if !output.status.success() {
        return Err(Error::Git {
            status: output.status.to_string(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn run_returns_stdout_on_success() {
        let out = run(Path::new("/"), &["--version"]).unwrap();
        assert!(out.starts_with("git version "), "{out}");
    }

    #[test]
    fn run_failure_is_git_error_with_stderr() {
        let err = run(Path::new("/"), &["no-such-subcommand"]).unwrap_err();
        assert!(
            matches!(&err, Error::Git { stderr, .. } if stderr.contains("no-such-subcommand")),
            "{err:?}"
        );
    }

    #[test]
    fn run_in_missing_directory_is_io_error_naming_subcommand() {
        let err = run(Path::new("/nonexistent/rakitra"), &["status"]).unwrap_err();
        assert!(
            matches!(&err, Error::Io { context, .. } if context == "running git status"),
            "{err:?}"
        );
    }
}
