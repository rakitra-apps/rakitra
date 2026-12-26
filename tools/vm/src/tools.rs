//! Finds the host programs by absolute path in fixed directories, never
//! through `PATH`, so what runs does not depend on the caller's
//! environment.

use std::path::PathBuf;

use thiserror::Error;

/// Where host programs are looked for, in this order.
const DIRS: [&str; 3] = ["/usr/local/bin", "/usr/bin", "/bin"];

/// A host program that is not installed.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{name} is not installed in {dirs}; see tools/vm/README.md for what the system tests need")]
pub struct ToolError {
    /// The program.
    pub name: String,
    /// The directories searched, separated by `:`.
    pub dirs: String,
}

/// The directories host programs are found in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tools {
    dirs: Vec<PathBuf>,
}

impl Default for Tools {
    fn default() -> Self {
        Self::in_dirs(DIRS.iter().map(PathBuf::from).collect())
    }
}

impl Tools {
    /// Looks in `dirs` instead of the system directories.
    #[must_use]
    pub const fn in_dirs(dirs: Vec<PathBuf>) -> Self {
        Self { dirs }
    }

    /// The absolute path of the program `name`: the first regular file of
    /// that name in the directories.
    ///
    /// # Errors
    ///
    /// [`ToolError`] when no directory has it.
    pub fn find(&self, name: &str) -> Result<PathBuf, ToolError> {
        self.dirs
            .iter()
            .map(|dir| dir.join(name))
            .find(|path| path.is_file())
            .ok_or_else(|| ToolError {
                name: name.to_owned(),
                dirs: self
                    .dirs
                    .iter()
                    .map(|dir| dir.to_string_lossy())
                    .collect::<Vec<_>>()
                    .join(":"),
            })
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn default_searches_the_system_directories_in_order() {
        assert_eq!(
            Tools::default(),
            Tools::in_dirs(vec![
                "/usr/local/bin".into(),
                "/usr/bin".into(),
                "/bin".into()
            ])
        );
        assert_eq!(
            Tools::default().find("env").unwrap(),
            PathBuf::from("/usr/bin/env")
        );
    }

    #[test]
    fn find_takes_the_first_directory_that_has_the_program() {
        let first = rakitra_testkit::private_dir().unwrap();
        let second = rakitra_testkit::private_dir().unwrap();
        fs::write(second.path().join("qemu-img"), "").unwrap();
        fs::write(first.path().join("ssh"), "").unwrap();
        fs::write(second.path().join("ssh"), "").unwrap();
        let tools = Tools::in_dirs(vec![first.path().into(), second.path().into()]);
        assert_eq!(tools.find("ssh").unwrap(), first.path().join("ssh"));
        assert_eq!(
            tools.find("qemu-img").unwrap(),
            second.path().join("qemu-img")
        );
    }

    #[test]
    fn find_skips_a_directory_of_that_name() {
        let dir = rakitra_testkit::private_dir().unwrap();
        fs::create_dir(dir.path().join("ssh")).unwrap();
        let tools = Tools::in_dirs(vec![dir.path().into()]);
        assert!(tools.find("ssh").is_err());
    }

    #[test]
    fn find_names_the_missing_program_and_where_it_looked() {
        let tools = Tools::in_dirs(vec!["/nonexistent/a".into(), "/nonexistent/b".into()]);
        let error = tools.find("qemu-system-x86_64").unwrap_err();
        assert_eq!(
            error,
            ToolError {
                name: "qemu-system-x86_64".into(),
                dirs: "/nonexistent/a:/nonexistent/b".into()
            }
        );
        assert!(
            error.to_string().starts_with(
                "qemu-system-x86_64 is not installed in /nonexistent/a:/nonexistent/b"
            )
        );
    }
}
