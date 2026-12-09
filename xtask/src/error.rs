//! Errors that stop an xtask command before it can give a verdict.

use std::fmt;
use std::io;
use std::path::PathBuf;

/// Why a command could not run to completion.
#[derive(Debug)]
pub(crate) enum Error {
    /// The command line was not understood.
    Usage(String),
    /// Reading a file, writing output or starting a process failed.
    Io {
        /// What was being done when the I/O failed.
        context: String,
        /// The underlying I/O error.
        source: io::Error,
    },
    /// The coverage report is not valid llvm-cov JSON.
    Json(serde_json::Error),
    /// The coverage report names a file outside the workspace.
    OutsideWorkspace(PathBuf),
}

impl Error {
    /// Wraps an I/O error with what was being done when it happened.
    pub(crate) fn io(context: impl Into<String>, source: io::Error) -> Self {
        Self::Io {
            context: context.into(),
            source,
        }
    }

    /// Whether the user should be shown the usage text.
    pub(crate) fn is_usage(&self) -> bool {
        matches!(self, Self::Usage(_))
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Usage(msg) => f.write_str(msg),
            Self::Io { context, .. } => write!(f, "{context}"),
            Self::Json(_) => f.write_str("coverage report is not valid llvm-cov json"),
            Self::OutsideWorkspace(path) => {
                write!(
                    f,
                    "coverage report names a file outside the workspace: {}",
                    path.display()
                )
            }
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            Self::Json(source) => Some(source),
            Self::Usage(_) | Self::OutsideWorkspace(_) => None,
        }
    }
}

impl From<serde_json::Error> for Error {
    fn from(source: serde_json::Error) -> Self {
        Self::Json(source)
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error as _;

    use super::*;

    #[test]
    fn display_usage_shows_message_verbatim() {
        assert_eq!(
            Error::Usage("missing command".into()).to_string(),
            "missing command"
        );
    }

    #[test]
    fn display_io_shows_context_and_keeps_source() {
        let err = Error::io("reading report.json", io::Error::other("disk gone"));

        assert_eq!(err.to_string(), "reading report.json");
        assert_eq!(
            err.source().map(ToString::to_string).as_deref(),
            Some("disk gone")
        );
    }

    #[test]
    fn display_json_hides_parser_detail_but_keeps_source() {
        let err = Error::from(serde_json::from_str::<u8>("x").unwrap_err());

        assert_eq!(
            err.to_string(),
            "coverage report is not valid llvm-cov json"
        );
        assert!(err.source().is_some());
    }

    #[test]
    fn display_outside_workspace_names_path() {
        let err = Error::OutsideWorkspace(PathBuf::from("/rustc/lib.rs"));

        assert_eq!(
            err.to_string(),
            "coverage report names a file outside the workspace: /rustc/lib.rs"
        );
        assert!(err.source().is_none());
    }

    #[test]
    fn is_usage_only_for_usage_variant() {
        assert!(Error::Usage(String::new()).is_usage());
        assert!(!Error::OutsideWorkspace(PathBuf::new()).is_usage());
    }
}
