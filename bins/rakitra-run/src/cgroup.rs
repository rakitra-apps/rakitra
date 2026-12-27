//! The instance's cgroup v2: its memory, CPU, and process limits, which
//! systemd sets with `MemoryMax=`, `CPUQuota=`, and `TasksMax=` (ADR 0039).
//!
//! The functions take the cgroup root as an argument, so the writes are
//! tested against a plain directory; the check that the root really is a
//! cgroup v2 mount is separate and only the real launch runs it.

use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::io::{self, Write as _};
use std::os::unix::fs::chown;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::plan::{CGROUP_PARENT, Plan};

/// What `statfs` reports for a cgroup v2 mount (`CGROUP2_SUPER_MAGIC`).
const CGROUP2_MAGIC: i64 = 0x6367_7270;

/// The controllers an instance's limits need.
const CONTROLLERS: [&str; 3] = ["memory", "cpu", "pids"];

/// Why the cgroup was not set up.
#[derive(Debug, thiserror::Error)]
pub enum CgroupError {
    /// A file or directory could not be read or written.
    #[error("{what}: {source}")]
    Io {
        /// What was being done, with the path.
        what: String,
        /// What the system said.
        source: io::Error,
    },
    /// The root is not a cgroup v2 mount.
    #[error("{0} is not a cgroup v2 mount; OpenRC needs rc_cgroup_mode=\"unified\"")]
    NotUnified(String),
    /// The kernel lacks a controller the limits need.
    #[error("the {0} cgroup controller is not available")]
    NoController(&'static str),
}

fn io_error(what: impl Into<String>) -> impl FnOnce(io::Error) -> CgroupError {
    let what = what.into();
    move |source| CgroupError::Io { what, source }
}

/// Checks that `root` is a cgroup v2 mount.
///
/// # Errors
///
/// [`CgroupError::NotUnified`] for any other file system, [`CgroupError::Io`]
/// when it cannot be looked at.
pub fn ensure_unified(root: &Path) -> Result<(), CgroupError> {
    let stat = rustix::fs::statfs(root)
        .map_err(|errno| io_error(format!("looking at {}", root.display()))(errno.into()))?;
    if stat.f_type == CGROUP2_MAGIC {
        Ok(())
    } else {
        Err(CgroupError::NotUnified(root.display().to_string()))
    }
}

/// Writes `text` to the existing control file `path`, in one `write`, as the
/// kernel reads each file.
fn write_control(path: &Path, text: &str) -> Result<(), CgroupError> {
    let mut file = OpenOptions::new()
        .write(true)
        .open(path)
        .map_err(io_error(format!("opening {}", path.display())))?;
    file.write_all(text.as_bytes())
        .map_err(io_error(format!("writing {}", path.display())))
}

/// Creates `path` unless it is there.
fn make_dir(path: &Path) -> Result<(), CgroupError> {
    match fs::create_dir(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(io_error(format!("creating {}", path.display()))(error)),
    }
}

/// Lets `dir`'s children use the controllers the limits need.
fn delegate(dir: &Path) -> Result<(), CgroupError> {
    let available = fs::read_to_string(dir.join("cgroup.controllers")).map_err(io_error(
        format!("reading {}/cgroup.controllers", dir.display()),
    ))?;
    let enable = CONTROLLERS
        .iter()
        .map(|&name| {
            if available.split_whitespace().any(|have| have == name) {
                Ok(format!("+{name}"))
            } else {
                Err(CgroupError::NoController(name))
            }
        })
        .collect::<Result<Vec<_>, _>>()?
        .join(" ");
    write_control(&dir.join("cgroup.subtree_control"), &enable)
}

/// Sets up the instance's cgroup under `root`, limits it as `plan` says, and
/// moves the calling process into it.
///
/// A cgroup left by an earlier run of the same instance is reused: its
/// limits are written again.
///
/// # Errors
///
/// A [`CgroupError`] when a controller is missing or a write fails.
pub fn apply(root: &Path, plan: &Plan) -> Result<(), CgroupError> {
    let name = plan.cgroup.file_name().unwrap_or_default();
    join(root, name, plan.memory_max, &plan.cpu_max, plan.pids_max).map(|_| ())
}

/// Sets up `rakitra/<name>` under `root` with these limits, moves the calling
/// process into it, and returns it.
///
/// # Errors
///
/// A [`CgroupError`] when a controller is missing or a write fails.
pub fn join(
    root: &Path,
    name: &OsStr,
    memory_max: Option<u64>,
    cpu_max: &str,
    pids_max: u32,
) -> Result<PathBuf, CgroupError> {
    let parent = root.join(CGROUP_PARENT);
    make_dir(&parent)?;
    delegate(root)?;
    delegate(&parent)?;
    let instance = parent.join(name);
    make_dir(&instance)?;
    let memory = memory_max.map_or_else(|| "max".to_owned(), |bytes| bytes.to_string());
    let pids = pids_max.to_string();
    for (file, text) in [
        ("memory.max", memory.as_str()),
        ("cpu.max", cpu_max),
        ("pids.max", pids.as_str()),
        ("cgroup.procs", "0"),
    ] {
        write_control(&instance.join(file), text)?;
    }
    Ok(instance)
}

/// How many times a cgroup is tried to be removed, and how long between
/// tries: the kernel kills its processes at once, but they leave only when
/// they next run.
const REMOVE_TRIES: u32 = 50;
const REMOVE_WAIT: Duration = Duration::from_millis(100);

/// Kills what an earlier run left in the cgroup `rakitra/<name>` and removes
/// it with its children, so that processes can join it again. A cgroup with
/// controllers enabled for its children accepts none itself.
///
/// # Errors
///
/// [`CgroupError::Io`] when it cannot be emptied or removed.
pub fn reset(root: &Path, name: &OsStr) -> Result<(), CgroupError> {
    let dir = root.join(CGROUP_PARENT).join(name);
    if !dir.is_dir() {
        return Ok(());
    }
    let kill = dir.join("cgroup.kill");
    if kill.exists() {
        write_control(&kill, "1")?;
    }
    let mut tries = REMOVE_TRIES;
    loop {
        match remove_tree(&dir) {
            Ok(()) => return Ok(()),
            Err(error) if tries == 0 => {
                return Err(io_error(format!("removing {}", dir.display()))(error));
            }
            Err(_) => {
                tries = tries.saturating_sub(1);
                std::thread::sleep(REMOVE_WAIT);
            }
        }
    }
}

/// Removes the cgroup `dir` after its children. Its control files go with it.
fn remove_tree(dir: &Path) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            remove_tree(&entry.path())?;
        }
    }
    fs::remove_dir(dir)
}

/// Lets the user `uid` make and fill cgroups under `dir`, as systemd's
/// `Delegate=yes` does. The limits of `dir` stay root's.
///
/// # Errors
///
/// [`CgroupError::Io`] when an owner cannot be set.
pub fn hand_over(dir: &Path, uid: u32, gid: u32) -> Result<(), CgroupError> {
    for path in [
        dir.to_owned(),
        dir.join("cgroup.procs"),
        dir.join("cgroup.subtree_control"),
        dir.join("cgroup.threads"),
    ] {
        chown(&path, Some(uid), Some(gid))
            .map_err(io_error(format!("handing over {}", path.display())))?;
    }
    Ok(())
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use rakitra_ipc::helper::UnitSpec;

    use super::*;

    fn plan(memory: &str, cpu: &str) -> Plan {
        let spec: UnitSpec = serde_json::from_str(&format!(
            r#"{{"app":"web","port":20001,"release":"0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e9f","program":{{"release":"bin/server"}},"args":[],"memory":{memory},"cpu":{cpu}}}"#
        ))
        .unwrap();
        Plan::new(&spec)
    }

    /// A directory that looks like a cgroup v2 root: the controllers file,
    /// and the control files the kernel makes in every cgroup.
    fn fake_root(controllers: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("cgroup.controllers"), controllers).unwrap();
        fs::write(dir.path().join("cgroup.subtree_control"), "").unwrap();
        dir
    }

    /// What a mkdir in a real cgroup does: the kernel adds the files.
    fn populate(dir: &Path, with_limits: bool) {
        fs::create_dir_all(dir).unwrap();
        for name in [
            "cgroup.controllers",
            "cgroup.subtree_control",
            "cgroup.procs",
        ] {
            let path = dir.join(name);
            if !path.exists() {
                // The kernel's cgroup.procs lists processes: empty here.
                let text = if name == "cgroup.procs" {
                    ""
                } else {
                    "cpu memory pids io"
                };
                fs::write(path, text).unwrap();
            }
        }
        if with_limits {
            for name in ["memory.max", "cpu.max", "pids.max"] {
                fs::write(dir.join(name), "").unwrap();
            }
        }
    }

    #[test]
    fn a_left_cgroup_is_removed_with_its_children() {
        let root = tempfile::tempdir().unwrap();
        let cgroup = root.path().join("rakitra/web--20001");
        fs::create_dir_all(cgroup.join("runtime/runtime")).unwrap();

        reset(root.path(), OsStr::new("web--20001")).unwrap();

        assert!(!cgroup.exists());
        reset(root.path(), OsStr::new("web--20001")).unwrap();
    }

    #[test]
    fn a_cgroup_that_stays_busy_is_reported_after_the_kill() {
        let root = tempfile::tempdir().unwrap();
        let cgroup = root.path().join("rakitra/web--20001");
        fs::create_dir_all(&cgroup).unwrap();
        // A file that is not a control file keeps the directory, as a
        // process that does not leave would.
        fs::write(cgroup.join("cgroup.kill"), "").unwrap();

        let error = reset(root.path(), OsStr::new("web--20001")).unwrap_err();

        assert!(error.to_string().contains("removing"), "{error}");
        assert_eq!(fs::read_to_string(cgroup.join("cgroup.kill")).unwrap(), "1");
    }

    #[test]
    fn a_cgroup_is_handed_over_only_when_it_has_its_control_files() {
        let dir = tempfile::tempdir().unwrap();
        let uid = rustix::process::getuid().as_raw();
        let gid = rustix::process::getgid().as_raw();

        assert!(hand_over(dir.path(), uid, gid).is_err());
        for file in ["cgroup.procs", "cgroup.subtree_control", "cgroup.threads"] {
            fs::write(dir.path().join(file), "").unwrap();
        }
        hand_over(dir.path(), uid, gid).unwrap();
    }

    #[test]
    fn the_limits_are_written_and_the_process_is_moved_in() {
        let root = fake_root("cpu memory pids io");
        let parent = root.path().join("rakitra");
        let instance = parent.join("web--20001");
        populate(&parent, false);
        populate(&instance, true);

        apply(root.path(), &plan(r#""256M""#, r#""50%""#)).unwrap();

        let read = |name: &str| fs::read_to_string(instance.join(name)).unwrap();
        assert_eq!(read("memory.max"), (256 * 1024 * 1024).to_string());
        assert_eq!(read("cpu.max"), "50000 100000");
        assert_eq!(read("pids.max"), "512");
        assert_eq!(read("cgroup.procs"), "0");
        let delegated = fs::read_to_string(root.path().join("cgroup.subtree_control")).unwrap();
        assert_eq!(delegated, "+memory +cpu +pids");
    }

    #[test]
    fn no_limits_means_max() {
        let root = fake_root("cpu memory pids");
        let parent = root.path().join("rakitra");
        let instance = parent.join("web--20001");
        populate(&parent, false);
        populate(&instance, true);

        apply(root.path(), &plan("null", "null")).unwrap();

        assert_eq!(
            fs::read_to_string(instance.join("memory.max")).unwrap(),
            "max"
        );
        assert_eq!(
            fs::read_to_string(instance.join("cpu.max")).unwrap(),
            "max 100000"
        );
    }

    #[test]
    fn a_missing_controller_stops_the_launch() {
        for (have, missing) in [
            ("cpu memory", "pids"),
            ("cpu pids", "memory"),
            ("memory pids", "cpu"),
            ("", "memory"),
        ] {
            let root = fake_root(have);

            let error = apply(root.path(), &plan("null", "null")).unwrap_err();

            assert!(
                matches!(error, CgroupError::NoController(name) if name == missing),
                "{have}: {error}"
            );
        }
    }

    #[test]
    fn a_missing_control_file_is_an_error_not_a_new_file() {
        let root = fake_root("cpu memory pids");
        let parent = root.path().join("rakitra");
        populate(&parent, false);

        // The instance's directory is made empty: no memory.max in it.
        let error = apply(root.path(), &plan("null", "null")).unwrap_err();

        assert!(matches!(error, CgroupError::Io { .. }), "{error}");
        assert!(!parent.join("web--20001/memory.max").exists());
    }

    #[test]
    fn an_ordinary_directory_is_not_a_cgroup_mount() {
        let dir = tempfile::tempdir().unwrap();

        assert!(matches!(
            ensure_unified(dir.path()),
            Err(CgroupError::NotUnified(_))
        ));
        assert!(matches!(
            ensure_unified(&dir.path().join("none")),
            Err(CgroupError::Io { .. })
        ));
    }

    #[test]
    fn every_control_file_that_cannot_be_written_stops_the_launch() {
        use std::os::unix::fs::PermissionsExt;

        for broken in ["memory.max", "cpu.max", "pids.max", "cgroup.procs"] {
            let root = fake_root("cpu memory pids");
            let parent = root.path().join("rakitra");
            let instance = parent.join("web--20001");
            populate(&parent, false);
            populate(&instance, true);
            // A directory cannot be opened for writing.
            fs::remove_file(instance.join(broken)).unwrap();
            fs::create_dir(instance.join(broken)).unwrap();

            let error = apply(root.path(), &plan("null", "null")).unwrap_err();

            assert!(
                matches!(&error, CgroupError::Io { what, .. } if what.contains(broken)),
                "{broken}: {error}"
            );
        }

        // The parent without its controllers file, and one that closed.
        let root = fake_root("cpu memory pids");
        let parent = root.path().join("rakitra");
        fs::create_dir(&parent).unwrap();
        let error = apply(root.path(), &plan("null", "null")).unwrap_err();
        assert!(
            matches!(&error, CgroupError::Io { what, .. } if what.contains("cgroup.controllers")),
            "{error}"
        );
        populate(&parent, false);
        fs::set_permissions(&parent, fs::Permissions::from_mode(0o500)).unwrap();
        let error = apply(root.path(), &plan("null", "null")).unwrap_err();
        fs::set_permissions(&parent, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(
            matches!(&error, CgroupError::Io { what, .. } if what.contains("creating")),
            "{error}"
        );
    }

    #[test]
    fn a_parent_that_cannot_be_made_stops_the_launch() {
        let root = fake_root("cpu memory pids");
        fs::write(root.path().join("rakitra"), "").unwrap();

        let error = apply(root.path(), &plan("null", "null")).unwrap_err();

        // An existing name is taken for the cgroup, and the next step fails.
        assert!(matches!(error, CgroupError::Io { .. }), "{error}");
        let gone = root.path().join("sub");
        assert!(make_dir(&gone.join("deeper")).is_err());
    }
}
