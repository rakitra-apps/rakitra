//! The instance's own view of the file system: a private mount namespace in
//! which everything is read-only except the app's data and a private `/tmp`,
//! and `/dev` holds only the few devices an app needs (ADR 0039). This is
//! what systemd's `ProtectSystem=strict`, `PrivateTmp=`, and
//! `PrivateDevices=` give a unit.

use std::ffi::CString;
use std::io;
use std::path::{Path, PathBuf};

use rustix::fs::{CWD, FileType, Mode, StatVfsMountFlags, makedev, mknodat};
use rustix::mount::{
    MountFlags, MountPropagationFlags, mount, mount_bind, mount_change, mount_remount,
};
use rustix::thread::UnshareFlags;

use crate::plan::Plan;

/// The size of the private `/tmp`: its pages count against the app's
/// memory limit, so this is only a ceiling.
pub const TMP_SIZE: &str = "size=128m,mode=1777";

/// The devices an app sees, with their major and minor numbers.
pub const DEVICES: [(&str, u32, u32); 5] = [
    ("null", 1, 3),
    ("zero", 1, 5),
    ("full", 1, 7),
    ("random", 1, 8),
    ("urandom", 1, 9),
];

/// Why the file system could not be arranged.
#[derive(Debug, thiserror::Error)]
pub enum MountError {
    /// A system call failed.
    #[error("{what}: {source}")]
    Call {
        /// What was being done, with the path.
        what: String,
        /// What the system said.
        source: io::Error,
    },
    /// `/proc/self/mountinfo` has a line that is not understood.
    #[error("a line of the mount table is malformed")]
    MountInfo,
}

fn call(what: impl Into<String>) -> impl FnOnce(io::Error) -> MountError {
    let what = what.into();
    move |source| MountError::Call { what, source }
}

/// Runs `list` in order, stopping at the first call the system refuses.
fn steps(list: &[(String, &dyn Fn() -> rustix::io::Result<()>)]) -> Result<(), MountError> {
    for (what, step) in list {
        step()
            .map_err(io::Error::from)
            .map_err(call(what.as_str()))?;
    }
    Ok(())
}

/// Undoes the escapes of `mountinfo` paths: a space, tab, newline, and
/// backslash are written as `\040`, `\011`, `\012`, and `\134`.
fn unescape(field: &str) -> Option<String> {
    let bytes = field.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while let Some(&byte) = bytes.get(index) {
        if byte == b'\\' {
            let digits = bytes.get(index.saturating_add(1)..index.saturating_add(4))?;
            let text = std::str::from_utf8(digits).ok()?;
            out.push(u8::from_str_radix(text, 8).ok()?);
            index = index.saturating_add(4);
        } else {
            out.push(byte);
            index = index.saturating_add(1);
        }
    }
    String::from_utf8(out).ok()
}

/// The mount points in the text of `/proc/self/mountinfo`, in order and
/// without repeats.
///
/// # Errors
///
/// [`MountError::MountInfo`] for a line with fewer than five fields, a bad
/// escape, or a mount point that is not an absolute path.
pub fn mount_points(text: &str) -> Result<Vec<PathBuf>, MountError> {
    let mut points: Vec<PathBuf> = Vec::new();
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        let field = line.split(' ').nth(4).ok_or(MountError::MountInfo)?;
        let point = unescape(field)
            .map(PathBuf::from)
            .filter(|point| point.is_absolute())
            .ok_or(MountError::MountInfo)?;
        if !points.contains(&point) {
            points.push(point);
        }
    }
    Ok(points)
}

/// The mount points to make read-only: all but `keep`, which stay writable.
#[must_use]
pub fn read_only_points(points: &[PathBuf], keep: &[&Path]) -> Vec<PathBuf> {
    points
        .iter()
        .filter(|point| !keep.contains(&point.as_path()))
        .cloned()
        .collect()
}

/// The mount points of `points` that can still be reached once something of
/// ours lies over each of `covered`: what was mounted strictly below one of
/// them is hidden, so there is nothing there to make read-only (and looking
/// at it fails, as `/dev/pts` does under the private `/dev`).
#[must_use]
pub fn uncovered_points(points: Vec<PathBuf>, covered: &[&Path]) -> Vec<PathBuf> {
    points
        .into_iter()
        .filter(|point| {
            !covered
                .iter()
                .any(|top| point != top && point.starts_with(top))
        })
        .collect()
}

/// The flags a mount already has, as `mount` takes them, so that making it
/// read-only does not also drop `nosuid` or `noexec`.
#[must_use]
pub fn kept_flags(have: StatVfsMountFlags) -> MountFlags {
    [
        (StatVfsMountFlags::NOSUID, MountFlags::NOSUID),
        (StatVfsMountFlags::NODEV, MountFlags::NODEV),
        (StatVfsMountFlags::NOEXEC, MountFlags::NOEXEC),
        (StatVfsMountFlags::NOATIME, MountFlags::NOATIME),
        (StatVfsMountFlags::NODIRATIME, MountFlags::NODIRATIME),
        (StatVfsMountFlags::RELATIME, MountFlags::RELATIME),
    ]
    .into_iter()
    .filter(|(flag, _)| have.contains(*flag))
    .fold(MountFlags::empty(), |all, (_, kept)| all.union(kept))
}

/// Makes the mount at `point` read-only, keeping its other flags.
pub(crate) fn make_read_only(point: &Path) -> Result<(), MountError> {
    let have = rustix::fs::statvfs(point)
        .map_err(io::Error::from)
        .map_err(call(format!("looking at the mount {}", point.display())))?;
    mount_remount(
        point,
        MountFlags::BIND
            .union(MountFlags::RDONLY)
            .union(kept_flags(have.f_flag)),
        c"",
    )
    .map_err(io::Error::from)
    .map_err(call(format!("making {} read-only", point.display())))
}

/// Mounts a tmpfs on `target`.
pub(crate) fn tmpfs(target: &Path, data: &str) -> Result<(), MountError> {
    let data = CString::new(data).map_err(|_| MountError::MountInfo)?;
    mount(
        "tmpfs",
        target,
        "tmpfs",
        MountFlags::NOSUID.union(MountFlags::NODEV),
        Some(data.as_c_str()),
    )
    .map_err(io::Error::from)
    .map_err(call(format!("mounting a tmpfs on {}", target.display())))
}

/// The names under `/dev` that are links to the process's own descriptors.
const DEV_LINKS: [(&str, &str); 4] = [
    ("fd", "/proc/self/fd"),
    ("stdin", "/proc/self/fd/0"),
    ("stdout", "/proc/self/fd/1"),
    ("stderr", "/proc/self/fd/2"),
];

/// Puts a private `/dev` in place: a tmpfs with the devices of [`DEVICES`]
/// and the links of [`DEV_LINKS`].
fn private_dev() -> Result<(), MountError> {
    let dev = Path::new("/dev");
    tmpfs(dev, "mode=755,size=64k")?;
    for (name, major, minor) in DEVICES {
        mknodat(
            CWD,
            dev.join(name),
            FileType::CharacterDevice,
            Mode::from_raw_mode(0o666),
            makedev(major, minor),
        )
        .map_err(io::Error::from)
        .map_err(call(format!("making /dev/{name}")))?;
    }
    for (name, target) in DEV_LINKS {
        std::os::unix::fs::symlink(target, dev.join(name))
            .map_err(call(format!("linking /dev/{name}")))?;
    }
    Ok(())
}

/// Gives the process its own mount namespace and arranges it as `plan` says.
///
/// Needs root. Run it before the identity changes.
///
/// # Errors
///
/// A [`MountError`] for the first call that fails; nothing is left half
/// done that matters, since the namespace dies with the process.
pub fn apply(plan: &Plan) -> Result<(), MountError> {
    enter_namespace()?;
    // Writable spots first, so the walk below leaves them alone.
    bind_writable(plan)?;
    private_dev()?;
    bind_proc_sys()?;
    seal(plan)
}

/// A private mount namespace of the process's own.
pub(crate) fn enter_namespace() -> Result<(), MountError> {
    steps(&[
        ("unsharing the mount namespace".to_owned(), &|| {
            // Only NEWNS: the one flag `unshare` is safe with, which is why
            // rustix marks the function deprecated in favour of an unsafe
            // one.
            #[allow(
                deprecated,
                reason = "CLONE_NEWNS only; the unsafe variant adds nothing"
            )]
            rustix::thread::unshare(UnshareFlags::NEWNS)
        }),
        ("making the mounts private".to_owned(), &|| {
            mount_change(
                "/",
                MountPropagationFlags::PRIVATE.union(MountPropagationFlags::REC),
            )
        }),
    ])
}

/// The app's data directory as a mount of its own, and a private `/tmp`.
pub(crate) fn bind_writable(plan: &Plan) -> Result<(), MountError> {
    steps(&[(format!("binding {}", plan.data_dir.display()), &|| {
        mount_bind(&plan.data_dir, &plan.data_dir)
    })])?;
    tmpfs(Path::new("/tmp"), TMP_SIZE)
}

/// `/proc/sys` as a mount of its own, so it can be made read-only.
pub(crate) fn bind_proc_sys() -> Result<(), MountError> {
    bind_tree("/proc/sys")
}

/// `tree` as a mount of its own, when the system has it.
pub(crate) fn bind_tree(tree: &str) -> Result<(), MountError> {
    if !Path::new(tree).exists() {
        return Ok(());
    }
    steps(&[(format!("binding {tree}"), &|| mount_bind(tree, tree))])
}

/// Makes every mount read-only but the data directory and `/tmp`.
pub(crate) fn seal(plan: &Plan) -> Result<(), MountError> {
    let table =
        std::fs::read_to_string("/proc/self/mountinfo").map_err(call("reading the mount table"))?;
    seal_table(plan, &table)
}

/// [`seal`] for the mounts of `table`, in the form of `/proc/self/mountinfo`.
pub(crate) fn seal_table(plan: &Plan, table: &str) -> Result<(), MountError> {
    let writable = [plan.data_dir.as_path(), Path::new("/tmp")];
    let covered = [
        writable[0],
        writable[1],
        Path::new("/dev"),
        Path::new("/proc/sys"),
    ];
    let points = uncovered_points(mount_points(table)?, &covered);
    for point in read_only_points(&points, &writable) {
        make_read_only(&point)?;
    }
    Ok(())
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn what_lies_below_a_covered_point_is_left_out_and_the_point_itself_stays() {
        let points = [
            "/",
            "/dev",
            "/dev/pts",
            "/dev/shm",
            "/devices",
            "/proc/sys/fs/x",
        ]
        .map(PathBuf::from)
        .to_vec();

        let left = uncovered_points(points, &[Path::new("/dev"), Path::new("/proc/sys")]);

        assert_eq!(left, ["/", "/dev", "/devices"].map(PathBuf::from));
    }

    const TABLE: &str = "\
22 1 8:1 / / rw,relatime shared:1 - ext4 /dev/sda1 rw
23 22 0:5 / /proc rw,nosuid shared:2 - proc proc rw
24 22 0:6 / /dev rw shared:3 - devtmpfs udev rw
25 22 8:1 /var/lib /var/lib/with\\040space rw - ext4 /dev/sda1 rw
26 22 0:7 / /proc rw - proc proc rw
";

    #[test]
    fn mount_points_come_in_order_without_repeats_and_unescaped() {
        let points = mount_points(TABLE).unwrap();

        assert_eq!(
            points,
            [
                PathBuf::from("/"),
                PathBuf::from("/proc"),
                PathBuf::from("/dev"),
                PathBuf::from("/var/lib/with space"),
            ]
        );
    }

    #[test]
    fn escapes_for_a_tab_a_newline_and_a_backslash_are_undone() {
        assert_eq!(
            unescape("a\\011b\\012c\\134d").as_deref(),
            Some("a\tb\nc\\d")
        );
        assert_eq!(unescape("plain").as_deref(), Some("plain"));
        // An escape cut inside a multi-byte character is not text.
        assert_eq!(unescape("\\é€"), None);
    }

    #[test]
    fn a_bad_escape_a_short_line_or_a_relative_mount_point_is_refused() {
        for text in [
            "1 2 3 4\n",
            "1 2 3 4 /a\\04\n",
            "1 2 3 4 /a\\9zz\n",
            "1 2 3 4 /a\\\n",
            "1 2 3 4 relative\n",
            "1 2 3 4 ./a\n",
        ] {
            assert!(
                matches!(mount_points(text), Err(MountError::MountInfo)),
                "{text:?}"
            );
        }
        assert!(
            mount_points("").unwrap().is_empty(),
            "{:?}",
            mount_points("").unwrap()
        );
        assert!(
            mount_points("\n \n").unwrap().is_empty(),
            "{:?}",
            mount_points("\n \n").unwrap()
        );
    }

    #[test]
    fn the_writable_mounts_are_left_out_of_the_read_only_list() {
        let points = [
            PathBuf::from("/"),
            PathBuf::from("/tmp"),
            PathBuf::from("/var/lib/rakitra-apps/web"),
            PathBuf::from("/proc"),
        ];

        let list = read_only_points(
            &points,
            &[Path::new("/var/lib/rakitra-apps/web"), Path::new("/tmp")],
        );

        assert_eq!(list, [PathBuf::from("/"), PathBuf::from("/proc")]);
        assert!(
            read_only_points(&[], &[]).is_empty(),
            "{:?}",
            read_only_points(&[], &[])
        );
    }

    #[test]
    fn existing_flags_are_kept_and_unknown_ones_dropped() {
        let have =
            StatVfsMountFlags::NOSUID | StatVfsMountFlags::NOEXEC | StatVfsMountFlags::RDONLY;

        let kept = kept_flags(have);

        assert_eq!(kept, MountFlags::NOSUID | MountFlags::NOEXEC);
        assert_eq!(kept_flags(StatVfsMountFlags::empty()), MountFlags::empty());
        assert_eq!(
            kept_flags(StatVfsMountFlags::all()),
            MountFlags::NOSUID
                | MountFlags::NODEV
                | MountFlags::NOEXEC
                | MountFlags::NOATIME
                | MountFlags::NODIRATIME
                | MountFlags::RELATIME
        );
    }

    #[test]
    fn the_devices_are_the_five_every_app_needs() {
        let names: Vec<_> = DEVICES.iter().map(|(name, _, _)| *name).collect();

        assert_eq!(names, ["null", "zero", "full", "random", "urandom"]);
    }
}
