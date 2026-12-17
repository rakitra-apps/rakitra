//! The last route table the proxy was given, kept on disk (ADR 0017).
//!
//! `routes.json` in the state directory holds the table exactly as it came
//! over IPC. It is written before the table is used, so after a restart the
//! proxy serves what it served before, even while rakitrad is down. The
//! directory is the proxy's alone (`0700`), so nobody else can put a link
//! or another file in the way.

use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use rakitra_ipc::proxy::{PROXY_MAX_FRAME_LEN, RouteTable};

use crate::socket::{CleanDir, check_ancestors, create_private, failed};

/// The table's file name inside the state directory.
pub(crate) const ROUTES_FILE: &str = "routes.json";

/// Where a new table is written before it replaces the old one.
const TEMP_FILE: &str = "routes.json.tmp";

/// The file's mode: the proxy only.
const FILE_MODE: u32 = 0o600;

/// Any permission for group or others.
const SHARED: u32 = 0o077;

/// The largest file read or written: a table that fits in one IPC frame.
const MAX_FILE_LEN: usize = PROXY_MAX_FRAME_LEN;

/// A checked state directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StateDir {
    path: PathBuf,
    owner: u32,
}

impl StateDir {
    /// Checks the path to the state directory and the directory itself,
    /// creating it (mode `0700`) when it is missing.
    ///
    /// # Errors
    ///
    /// When a directory on the way is a link, belongs to someone other than
    /// root or `owner`, or can be changed by others; when the state
    /// directory is not a real directory of `owner`'s that only `owner` may
    /// use; or when the file system refuses.
    pub(crate) fn prepare(dir: &CleanDir, owner: u32) -> Result<Self> {
        let path = dir.as_path();
        check_ancestors(path, owner, "state directory")?;
        create_private(path)?;
        let meta = fs::symlink_metadata(path).with_context(failed("reading", path))?;
        ensure!(
            meta.file_type().is_dir(),
            "{} is not a directory; links are not followed",
            path.display()
        );
        ensure!(
            meta.uid() == owner,
            "{} belongs to uid {}, not to rakitra-proxy (uid {owner})",
            path.display(),
            meta.uid()
        );
        let mode = meta.mode() & 0o7777;
        ensure!(
            mode & SHARED == 0,
            "{} has mode {mode:o}; the state directory must be private to rakitra-proxy (0700)",
            path.display()
        );
        Ok(Self {
            path: path.to_owned(),
            owner,
        })
    }

    /// Where the table is kept.
    pub(crate) fn routes_file(&self) -> PathBuf {
        self.path.join(ROUTES_FILE)
    }

    /// Reads the table kept on disk, or `None` when there is none yet.
    ///
    /// # Errors
    ///
    /// When the file is not a regular file of the proxy's, is larger than
    /// 1 MiB, cannot be read, or is not a valid route table. The file is
    /// left as it is, to be looked at.
    pub(crate) fn load(&self) -> Result<Option<RouteTable>> {
        let path = self.routes_file();
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error).with_context(failed("reading", &path)),
        };
        ensure!(
            meta.file_type().is_file(),
            "{} is not a regular file; links are not followed",
            path.display()
        );
        ensure!(
            meta.uid() == self.owner,
            "{} belongs to uid {}, not to rakitra-proxy (uid {})",
            path.display(),
            meta.uid(),
            self.owner
        );
        // The directory is the proxy's alone, so the entry checked above is
        // the one opened here. The read stops one byte past the limit, so a
        // file that grew meanwhile is still caught.
        let mut bytes = Vec::new();
        File::open(&path)
            .and_then(|file| {
                file.take(
                    u64::try_from(MAX_FILE_LEN)
                        .unwrap_or(u64::MAX)
                        .saturating_add(1),
                )
                .read_to_end(&mut bytes)
            })
            .with_context(failed("reading", &path))?;
        ensure!(
            bytes.len() <= MAX_FILE_LEN,
            "{} is larger than {MAX_FILE_LEN} bytes",
            path.display()
        );
        let table = serde_json::from_slice(&bytes)
            .with_context(|| format!("{} is not a valid route table", path.display()))?;
        Ok(Some(table))
    }

    /// Writes `table` in place of the one kept on disk, so that it survives
    /// a crash or a power cut at any point: in a file of its own first,
    /// synced, then renamed over the old one, and the directory synced.
    ///
    /// # Errors
    ///
    /// When the table is larger than 1 MiB, or any step fails. The old file
    /// is then still in place, whole.
    pub(crate) fn save(&self, table: &RouteTable) -> Result<()> {
        let bytes = serde_json::to_vec(table).context("encoding the route table")?;
        ensure!(
            bytes.len() <= MAX_FILE_LEN,
            "the route table takes {} bytes, more than the {MAX_FILE_LEN} the proxy keeps",
            bytes.len()
        );
        let temp = self.path.join(TEMP_FILE);
        // Left over from a write that was cut short. Removing a link removes
        // the link itself, never what it points to.
        match fs::remove_file(&temp) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error).with_context(failed("removing", &temp)),
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(FILE_MODE)
            .open(&temp)
            .with_context(failed("creating", &temp))?;
        file.write_all(&bytes)
            .and_then(|()| file.sync_all())
            .with_context(failed("writing", &temp))?;
        drop(file);
        let target = self.routes_file();
        fs::rename(&temp, &target)
            .with_context(|| format!("renaming {} to {}", temp.display(), target.display()))?;
        sync_dir(&self.path)
    }
}

/// Makes a rename in `dir` durable.
fn sync_dir(dir: &Path) -> Result<()> {
    File::open(dir)
        .and_then(|dir| dir.sync_all())
        .with_context(failed("syncing", dir))
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
pub(crate) mod tests {
    use std::fs::Permissions;
    use std::os::unix::fs::{PermissionsExt, symlink};

    use super::*;
    use crate::socket::tests::{fixture, message, mode, own, stranger};

    /// A table with one route per host given, each to one upstream port.
    pub(crate) fn table(revision: u64, hosts: &[&str]) -> RouteTable {
        let routes: Vec<String> = hosts
            .iter()
            .enumerate()
            .map(|(at, host)| {
                format!(
                    r#"{{"app_id":"01890a5d-ac96-774b-bcce-b302099a{at:04x}","host":"{host}","path_prefix":"/","strip_prefix":false,"upstreams":[{{"loopback":2{at:04}}}]}}"#,
                )
            })
            .collect();
        serde_json::from_str(&format!(
            r#"{{"revision":{revision},"routes":[{}]}}"#,
            routes.join(",")
        ))
        .unwrap()
    }

    fn prepared() -> (tempfile::TempDir, StateDir) {
        let (parent, dir) = fixture();
        let state = StateDir::prepare(&dir, own()).unwrap();
        (parent, state)
    }

    #[test]
    fn a_missing_state_dir_is_created_private_and_holds_no_table() {
        let (_parent, state) = prepared();

        assert_eq!(mode(&state.path), 0o700);
        assert_eq!(state.load().unwrap(), None);
    }

    #[test]
    fn a_saved_table_is_loaded_back_as_it_was() {
        let (_parent, state) = prepared();
        let first = table(1, &["example.com", "*.example.com"]);
        let second = table(2, &["other.example"]);

        state.save(&first).unwrap();
        assert_eq!(state.load().unwrap(), Some(first));
        state.save(&second).unwrap();

        assert_eq!(state.load().unwrap(), Some(second));
        assert_eq!(mode(&state.routes_file()), 0o600);
        assert!(!state.path.join(TEMP_FILE).exists());
    }

    #[test]
    fn a_leftover_temporary_file_or_link_is_replaced_and_its_target_kept() {
        let (parent, state) = prepared();
        let target = parent.path().join("target");
        fs::write(&target, "keep").unwrap();
        symlink(&target, state.path.join(TEMP_FILE)).unwrap();

        state.save(&table(1, &["example.com"])).unwrap();
        fs::write(state.path.join(TEMP_FILE), "half a table").unwrap();
        state.save(&table(2, &["example.com"])).unwrap();

        assert_eq!(fs::read_to_string(&target).unwrap(), "keep");
        assert_eq!(state.load().unwrap().unwrap().revision(), 2);
    }

    #[test]
    fn a_state_dir_others_may_use_is_refused_and_left_alone() {
        for open in [0o710, 0o750, 0o701, 0o705, 0o2750, 0o770] {
            let (_parent, dir) = fixture();
            fs::create_dir(dir.as_path()).unwrap();
            fs::set_permissions(dir.as_path(), Permissions::from_mode(open)).unwrap();

            let text = message(StateDir::prepare(&dir, own()));

            assert!(
                text.ends_with(&format!(
                    "has mode {open:o}; the state directory must be private to rakitra-proxy (0700)"
                )),
                "{text}"
            );
            assert_eq!(mode(dir.as_path()), open);
        }
    }

    #[test]
    fn a_state_dir_that_is_a_link_a_file_or_another_users_is_refused() {
        let (parent, dir) = fixture();
        let real = parent.path().join("real");
        fs::create_dir(&real).unwrap();
        fs::set_permissions(&real, Permissions::from_mode(0o700)).unwrap();
        symlink(&real, dir.as_path()).unwrap();
        assert!(
            message(StateDir::prepare(&dir, own()))
                .ends_with("is not a directory; links are not followed")
        );

        let (_parent, dir) = fixture();
        fs::write(dir.as_path(), "").unwrap();
        assert!(
            message(StateDir::prepare(&dir, own()))
                .ends_with("is not a directory; links are not followed")
        );

        let (_parent, dir) = fixture();
        fs::create_dir(dir.as_path()).unwrap();
        let text = message(StateDir::prepare(&dir, stranger()));
        // The parent belongs to the test's uid, not to the stranger.
        assert!(
            text.ends_with(
                "every directory above the state directory must belong to root or rakitra-proxy"
            ),
            "{text}"
        );
    }

    #[test]
    fn a_state_dir_of_another_user_is_refused() {
        // Straight in the temporary directory, whose parents are root's, so
        // only the state directory itself belongs to the wrong user.
        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), Permissions::from_mode(0o700)).unwrap();
        let clean = CleanDir::new(dir.path()).unwrap();

        let text = message(StateDir::prepare(&clean, stranger()));

        assert!(
            text.ends_with(&format!(
                "belongs to uid {}, not to rakitra-proxy (uid {})",
                own(),
                stranger()
            )),
            "{text}"
        );
    }

    #[test]
    fn a_file_of_another_user_is_refused() {
        let (_parent, dir) = fixture();
        fs::create_dir(dir.as_path()).unwrap();
        // Prepared for the test's uid, then read as if by another.
        let state = StateDir {
            path: dir.as_path().to_owned(),
            owner: stranger(),
        };
        fs::write(state.routes_file(), "{}").unwrap();

        let text = message(state.load());

        assert!(
            text.ends_with(&format!(
                "belongs to uid {}, not to rakitra-proxy (uid {})",
                own(),
                stranger()
            )),
            "{text}"
        );
    }

    #[test]
    fn a_link_or_a_directory_in_place_of_the_file_is_refused_and_kept() {
        let (parent, state) = prepared();
        let target = parent.path().join("target");
        fs::write(&target, r#"{"revision":1,"routes":[]}"#).unwrap();
        symlink(&target, state.routes_file()).unwrap();

        let text = message(state.load());

        assert!(
            text.ends_with("is not a regular file; links are not followed"),
            "{text}"
        );
        assert!(
            fs::symlink_metadata(state.routes_file())
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }

    #[test]
    fn a_directory_that_cannot_be_opened_cannot_be_synced() {
        let (_parent, dir) = fixture();

        let text = message(sync_dir(dir.as_path()));

        assert!(text.starts_with("syncing "), "{text}");
        fs::create_dir(dir.as_path()).unwrap();
        sync_dir(dir.as_path()).unwrap();
    }

    #[test]
    fn a_corrupt_or_oversized_file_is_an_error_and_is_kept() {
        let (_parent, state) = prepared();
        let oversized = vec![b' '; MAX_FILE_LEN + 1];
        let cases: [(&[u8], &str); 4] = [
            (b"", "is not a valid route table"),
            (b"{\"revision\":1}", "is not a valid route table"),
            (
                b"{\"revision\":1,\"routes\":[],\"extra\":0}",
                "is not a valid route table",
            ),
            (&oversized, "is larger than 1048576 bytes"),
        ];
        for (bytes, expected) in cases {
            fs::write(state.routes_file(), bytes).unwrap();

            let text = message(state.load());

            assert!(text.contains(expected), "{text}");
            assert_eq!(fs::read(state.routes_file()).unwrap(), bytes);
        }
        // Exactly at the limit is read (and then fails only as JSON).
        let mut at_limit = br#"{"revision":7,"routes":[]}"#.to_vec();
        at_limit.resize(MAX_FILE_LEN, b' ');
        fs::write(state.routes_file(), &at_limit).unwrap();
        assert_eq!(state.load().unwrap().unwrap().revision(), 7);
    }

    #[test]
    fn an_unreadable_file_is_an_error() {
        let (_parent, state) = prepared();
        fs::write(state.routes_file(), "{}").unwrap();
        fs::set_permissions(state.routes_file(), Permissions::from_mode(0o000)).unwrap();

        assert!(message(state.load()).starts_with("reading "));

        fs::set_permissions(&state.path, Permissions::from_mode(0o000)).unwrap();
        let text = message(state.load());
        fs::set_permissions(&state.path, Permissions::from_mode(0o700)).unwrap();
        assert!(text.starts_with("reading "), "{text}");
    }

    #[test]
    fn a_table_too_large_to_keep_is_not_written() {
        let (_parent, state) = prepared();
        let long = format!("{}.example", "a".repeat(55));
        let hosts: Vec<String> = (0..10_000).map(|at| format!("h{at}{long}")).collect();
        let hosts: Vec<&str> = hosts.iter().map(String::as_str).collect();
        // Over 1 MiB, but within the route limit.
        let big = table(1, &hosts);

        let text = message(state.save(&big));

        assert!(
            text.contains("more than the 1048576 the proxy keeps"),
            "{text}"
        );
        assert_eq!(state.load().unwrap(), None);
    }

    #[test]
    fn a_failed_write_leaves_the_old_table_whole() {
        let (_parent, state) = prepared();
        let old = table(1, &["example.com"]);
        state.save(&old).unwrap();

        // A directory where the temporary file goes cannot be removed.
        fs::create_dir(state.path.join(TEMP_FILE)).unwrap();
        assert!(message(state.save(&table(2, &["a.example"]))).starts_with("removing "));
        fs::remove_dir(state.path.join(TEMP_FILE)).unwrap();

        // A directory nobody may write to takes no new file.
        fs::set_permissions(&state.path, Permissions::from_mode(0o500)).unwrap();
        let text = message(state.save(&table(3, &["a.example"])));
        fs::set_permissions(&state.path, Permissions::from_mode(0o700)).unwrap();
        assert!(text.starts_with("creating "), "{text}");

        assert_eq!(state.load().unwrap(), Some(old));
    }

    #[test]
    fn a_directory_in_place_of_the_file_stops_the_rename() {
        let (_parent, state) = prepared();
        fs::create_dir(state.routes_file()).unwrap();
        fs::write(state.routes_file().join("inside"), "").unwrap();

        let text = message(state.save(&table(1, &["example.com"])));

        assert!(text.starts_with("renaming "), "{text}");
        assert!(state.routes_file().join("inside").exists());
    }
}
