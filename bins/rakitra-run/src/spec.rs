//! Reading the spec file safely (ADR 0039).
//!
//! `rakitra-run` runs as root and the spec says what to run, so the file is
//! trusted only when root alone can have written it.

use std::fs::File;
use std::io::{self, Read as _};
use std::path::Path;

use rakitra_ipc::helper::{JobSpec, PodmanSpec, UnitSpec};
use rustix::fs::{FileType, Mode, OFlags};

use crate::plan::instance_name;

/// The largest spec file accepted, in bytes. A real one is a few hundred.
pub const MAX_SPEC_LEN: u64 = 64 * 1024;

/// Why a spec file was not accepted.
#[derive(Debug, thiserror::Error)]
pub enum SpecError {
    /// The file could not be opened or read.
    #[error("reading {path}: {source}")]
    Io {
        /// The spec file.
        path: String,
        /// What failed.
        source: io::Error,
    },
    /// The file is not what only root writes.
    #[error("{path} is {what}")]
    Untrusted {
        /// The spec file.
        path: String,
        /// Why it is not trusted.
        what: &'static str,
    },
    /// The file is not a valid spec.
    #[error("{path} is not a valid spec: {source}")]
    Invalid {
        /// The spec file.
        path: String,
        /// What the parser said.
        source: serde_json::Error,
    },
    /// A path the job names is not absolute.
    #[error("{path}: {what} is not an absolute path")]
    Relative {
        /// The job file.
        path: String,
        /// Which path.
        what: &'static str,
    },
    /// The file's name is not the instance the spec describes.
    #[error("{path} describes {expected}, which is not its name")]
    WrongName {
        /// The spec file.
        path: String,
        /// The name the file should have had.
        expected: String,
    },
}

/// Reads and checks the spec at `path`: a regular file reached without
/// following a symlink, owned by root, not writable by group or others,
/// at most [`MAX_SPEC_LEN`] bytes, named `<app>--<port>.json` after what it
/// holds.
///
/// # Errors
///
/// A [`SpecError`] for each way the file can be refused.
pub fn load(path: &Path) -> Result<UnitSpec, SpecError> {
    load_owned_by(path, 0)
}

/// [`load`] for a file owned by `owner`: root in production, the test's own
/// user in the tests, which cannot make a file owned by root.
fn load_owned_by(path: &Path, owner: u32) -> Result<UnitSpec, SpecError> {
    let (shown, text) = read_trusted(path, owner)?;
    let spec: UnitSpec = serde_json::from_slice(&text).map_err(|source| SpecError::Invalid {
        path: shown.clone(),
        source,
    })?;
    let expected = format!("{}.json", instance_name(&spec.app, spec.port.get()));
    check_name(path, shown, expected).map(|()| spec)
}

/// Reads and checks the job at `path` as [`load`] does a spec, named
/// `build-<app>.json` after what it holds.
///
/// # Errors
///
/// A [`SpecError`] for each way the file can be refused.
pub fn load_job(path: &Path) -> Result<JobSpec, SpecError> {
    load_job_owned_by(path, 0)
}

/// [`load_job`] for a file owned by `owner`, as [`load_owned_by`].
fn load_job_owned_by(path: &Path, owner: u32) -> Result<JobSpec, SpecError> {
    let (shown, text) = read_trusted(path, owner)?;
    let spec: JobSpec = serde_json::from_slice(&text).map_err(|source| SpecError::Invalid {
        path: shown.clone(),
        source,
    })?;
    for (what, value) in [
        ("the program", Some(spec.program.as_str())),
        ("the working directory", Some(spec.workdir.as_str())),
        ("the writable path", Some(spec.writable.as_str())),
        ("the env file", spec.env_file.as_deref()),
    ] {
        if let Some(value) = value
            && !Path::new(value).is_absolute()
        {
            return Err(SpecError::Relative { path: shown, what });
        }
    }
    if let Some(relative) = spec
        .readable
        .iter()
        .find(|path| !Path::new(path).is_absolute())
    {
        let _ = relative;
        return Err(SpecError::Relative {
            path: shown,
            what: "a readable path",
        });
    }
    let expected = format!("{}.json", crate::plan::job_cgroup_name(&spec.app));
    check_name(path, shown, expected).map(|()| spec)
}

/// Reads and checks the spec of a run of `podman` at `path` as [`load`] does
/// a spec, named after its cgroup.
///
/// # Errors
///
/// A [`SpecError`] for each way the file can be refused.
pub fn load_podman(path: &Path) -> Result<PodmanSpec, SpecError> {
    load_podman_owned_by(path, 0)
}

/// [`load_podman`] for a file owned by `owner`.
fn load_podman_owned_by(path: &Path, owner: u32) -> Result<PodmanSpec, SpecError> {
    let (shown, text) = read_trusted(path, owner)?;
    let spec: PodmanSpec = serde_json::from_slice(&text).map_err(|source| SpecError::Invalid {
        path: shown.clone(),
        source,
    })?;
    if !Path::new(&spec.home).is_absolute() {
        return Err(SpecError::Relative {
            path: shown,
            what: "the home directory",
        });
    }
    let expected = format!("{}.json", spec.cgroup.name(&spec.app));
    check_name(path, shown, expected).map(|()| spec)
}

/// Whether the file is named `expected`.
fn check_name(path: &Path, shown: String, expected: String) -> Result<(), SpecError> {
    if path.file_name().and_then(|name| name.to_str()) != Some(expected.as_str()) {
        return Err(SpecError::WrongName {
            path: shown,
            expected,
        });
    }
    Ok(())
}

/// The text of the file at `path` and its name for messages, once it is
/// known to be what only `owner` writes.
fn read_trusted(path: &Path, owner: u32) -> Result<(String, Vec<u8>), SpecError> {
    let shown = path.display().to_string();
    let io_error = |source| SpecError::Io {
        path: shown.clone(),
        source,
    };
    let fd = rustix::fs::open(
        path,
        OFlags::RDONLY
            .union(OFlags::NOFOLLOW)
            .union(OFlags::NONBLOCK)
            .union(OFlags::CLOEXEC),
        Mode::empty(),
    )
    .map_err(|errno| io_error(errno.into()))?;
    let stat = rustix::fs::fstat(&fd).map_err(|errno| io_error(errno.into()))?;
    let untrusted = |what| SpecError::Untrusted {
        path: shown.clone(),
        what,
    };
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
        return Err(untrusted("not a regular file"));
    }
    if stat.st_uid != owner {
        return Err(untrusted("not owned by root"));
    }
    if stat.st_mode & 0o022 != 0 {
        return Err(untrusted("writable by group or others"));
    }
    let mut text = Vec::new();
    File::from(fd)
        .take(MAX_SPEC_LEN.saturating_add(1))
        .read_to_end(&mut text)
        .map_err(io_error)?;
    if too_large(text.len()) {
        return Err(untrusted("too large"));
    }
    Ok((shown, text))
}

/// Whether a spec file of `len` bytes is past [`MAX_SPEC_LEN`].
fn too_large(len: usize) -> bool {
    u64::try_from(len).map_or(true, |len| len > MAX_SPEC_LEN)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    #[test]
    fn a_spec_of_exactly_the_most_bytes_is_read_and_one_more_is_not() {
        assert_eq!(super::MAX_SPEC_LEN, 65_536);
        assert!(!super::too_large(65_536));
        assert!(super::too_large(65_537));
    }

    use std::fs;
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    use super::*;

    const RELEASE: &str = "0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e9f";

    fn json() -> String {
        format!(
            r#"{{"app":"web","port":20001,"release":"{RELEASE}","program":{{"release":"bin/server"}},"args":[],"memory":null,"cpu":null}}"#
        )
    }

    fn write(dir: &Path, name: &str, text: &str, mode: u32) -> std::path::PathBuf {
        let path = dir.join(name);
        fs::write(&path, text).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        path
    }

    // The tests run as an ordinary user, so a file they make is never owned
    // by root: that one refusal is checked here, and the acceptance of a
    // root-owned file by the system test of 8.1d.
    #[test]
    fn a_podman_spec_is_named_after_its_cgroup_and_has_an_absolute_home() {
        let dir = tempfile::tempdir().unwrap();
        let text = |home: &str| {
            format!(
                r#"{{"app":"web","cgroup":"keeper","memory":null,"cpu_percent":null,"pids":64,"home":"{home}","env_file":false,"start":[],"stop":[]}}"#
            )
        };
        let good = write(dir.path(), "ctr-web.json", &text("/h"), 0o600);
        let named = write(dir.path(), "web.json", &text("/h"), 0o600);

        assert!(super::load_podman_owned_by(&good, me()).is_ok());
        assert!(matches!(
            super::load_podman_owned_by(&named, me()),
            Err(SpecError::WrongName { .. })
        ));
        let relative = write(dir.path(), "ctr-web.json", &text("h"), 0o600);
        assert!(matches!(
            super::load_podman_owned_by(&relative, me()),
            Err(SpecError::Relative { .. })
        ));
        let broken = write(dir.path(), "ctr-web.json", "{", 0o600);
        assert!(matches!(
            super::load_podman_owned_by(&broken, me()),
            Err(SpecError::Invalid { .. })
        ));
        assert!(matches!(
            super::load_podman_owned_by(&dir.path().join("none.json"), me()),
            Err(SpecError::Io { .. })
        ));
    }

    #[test]
    fn a_file_not_owned_by_root_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(dir.path(), "web--20001.json", &json(), 0o600);

        let error = load(&path).unwrap_err();

        if rustix::process::getuid().is_root() {
            assert!(load(&path).is_ok());
        } else {
            assert!(
                matches!(
                    error,
                    SpecError::Untrusted {
                        what: "not owned by root",
                        ..
                    }
                ),
                "{error}"
            );
        }
    }

    #[test]
    fn a_missing_file_a_symlink_and_a_directory_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let real = write(dir.path(), "web--20001.json", &json(), 0o600);
        let link = dir.path().join("link--20001.json");
        symlink(&real, &link).unwrap();

        assert!(matches!(
            load(&dir.path().join("none.json")),
            Err(SpecError::Io { .. })
        ));
        assert!(matches!(load(&link), Err(SpecError::Io { .. })));
        assert!(matches!(
            load(dir.path()),
            Err(SpecError::Untrusted {
                what: "not a regular file",
                ..
            })
        ));
    }

    #[test]
    fn a_file_others_can_write_is_refused_before_it_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(dir.path(), "web--20001.json", "{", 0o666);

        let error = load(&path).unwrap_err();

        assert!(matches!(error, SpecError::Untrusted { .. }), "{error}");
    }

    fn job_json(program: &str, readable: &str) -> String {
        format!(
            r#"{{"app":"web","program":"{program}","args":[],"workdir":"/tmp","readable":[{readable}],"writable":"/var/cache/x","env":[],"env_file":null,"memory":1,"cpu_percent":100,"pids":8}}"#
        )
    }

    #[test]
    fn a_job_must_name_only_absolute_paths() {
        let dir = tempfile::tempdir().unwrap();
        for (program, readable) in [("npm", ""), ("/bin/cp", r#""relative""#)] {
            let path = write(
                dir.path(),
                "build-web.json",
                &job_json(program, readable),
                0o600,
            );
            let error = load_job(&path).unwrap_err();
            // Not root in tests: the owner check comes first.
            if rustix::process::getuid().is_root() {
                assert!(matches!(error, SpecError::Relative { .. }), "{error}");
            } else {
                assert!(matches!(error, SpecError::Untrusted { .. }), "{error}");
            }
        }
    }

    #[test]
    fn a_job_file_that_is_not_trusted_is_refused_like_a_spec() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(
            dir.path(),
            "build-web.json",
            &job_json("/bin/cp", ""),
            0o666,
        );
        assert!(matches!(load_job(&path), Err(SpecError::Untrusted { .. })));
        assert!(matches!(
            load_job(&dir.path().join("none.json")),
            Err(SpecError::Io { .. })
        ));
    }

    fn me() -> u32 {
        rustix::process::getuid().as_raw()
    }

    #[test]
    fn a_spec_owned_by_the_trusted_user_and_named_after_itself_loads() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(dir.path(), "web--20001.json", &json(), 0o640);

        let spec = load_owned_by(&path, me()).unwrap();

        assert_eq!(spec.app.as_str(), "web");
        assert_eq!(spec.port.get(), 20001);
    }

    #[test]
    fn a_spec_of_another_owner_is_refused_even_when_it_is_well_formed() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(dir.path(), "web--20001.json", &json(), 0o600);

        let error = load_owned_by(&path, me().wrapping_add(1)).unwrap_err();

        assert!(
            matches!(
                error,
                SpecError::Untrusted {
                    what: "not owned by root",
                    ..
                }
            ),
            "{error}"
        );
    }

    #[test]
    fn a_spec_under_another_name_or_with_bad_json_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let renamed = write(dir.path(), "web--20002.json", &json(), 0o600);
        let broken = write(dir.path(), "web--20001.json", "{", 0o600);

        assert!(matches!(
            load_owned_by(&renamed, me()),
            Err(SpecError::WrongName { .. })
        ));
        assert!(matches!(
            load_owned_by(&broken, me()),
            Err(SpecError::Invalid { .. })
        ));
    }

    #[test]
    fn a_spec_longer_than_the_limit_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let big = " ".repeat(usize::try_from(MAX_SPEC_LEN).unwrap() + 1);
        let path = write(dir.path(), "web--20001.json", &big, 0o600);

        assert!(matches!(
            load_owned_by(&path, me()),
            Err(SpecError::Untrusted {
                what: "too large",
                ..
            })
        ));
    }

    #[test]
    fn a_job_with_absolute_paths_loads_and_a_relative_one_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let ok = write(
            dir.path(),
            "build-web.json",
            &job_json("/bin/cp", r#""/usr""#),
            0o600,
        );
        assert_eq!(load_job_owned_by(&ok, me()).unwrap().program, "/bin/cp");

        for (program, readable, what) in [
            ("npm", "", "the program"),
            ("/bin/cp", r#""relative""#, "a readable path"),
        ] {
            let path = write(
                dir.path(),
                "build-web.json",
                &job_json(program, readable),
                0o600,
            );
            match load_job_owned_by(&path, me()).unwrap_err() {
                SpecError::Relative { what: got, .. } => assert_eq!(got, what),
                other => panic!("{other}"),
            }
        }
    }

    #[test]
    fn a_job_under_another_name_or_with_bad_json_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let renamed = write(
            dir.path(),
            "build-api.json",
            &job_json("/bin/cp", ""),
            0o600,
        );
        let broken = write(dir.path(), "build-web.json", "{", 0o600);

        assert!(matches!(
            load_job_owned_by(&renamed, me()),
            Err(SpecError::WrongName { .. })
        ));
        assert!(matches!(
            load_job_owned_by(&broken, me()),
            Err(SpecError::Invalid { .. })
        ));
    }

    #[test]
    fn the_env_file_and_the_working_directory_must_be_absolute_too() {
        let dir = tempfile::tempdir().unwrap();
        let text = job_json("/bin/cp", "").replace(r#""env_file":null"#, r#""env_file":"rel.env""#);
        let path = write(dir.path(), "build-web.json", &text, 0o600);
        match load_job_owned_by(&path, me()).unwrap_err() {
            SpecError::Relative { what, .. } => assert_eq!(what, "the env file"),
            other => panic!("{other}"),
        }
        let text = job_json("/bin/cp", "").replace(r#""workdir":"/tmp""#, r#""workdir":"tmp""#);
        let path = write(dir.path(), "build-web.json", &text, 0o600);
        match load_job_owned_by(&path, me()).unwrap_err() {
            SpecError::Relative { what, .. } => assert_eq!(what, "the working directory"),
            other => panic!("{other}"),
        }
    }
}
