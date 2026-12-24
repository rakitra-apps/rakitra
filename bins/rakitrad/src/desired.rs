//! The desired state a worker keeps on disk (ADR 0028).
//!
//! Main sends a worker the specification of what it runs (7.5). The worker
//! keeps every version it accepted as a file, so that when main is down or
//! the connection is gone it still knows what to run, and when a file is
//! cut short by a crash it falls back to the version before it.
//!
//! A version is a file `<version, 20 digits>.json` holding JSON; the name
//! carries the number so that choosing the newest needs no parsing. A file
//! is written under a temporary name, synced and renamed, so a name is only
//! ever taken by a whole file. Versions only go up.

use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use tracing::warn;

/// The most bytes one specification may have.
pub(crate) const SPEC_LIMIT: usize = 1024 * 1024;

/// How many versions are kept; older ones are deleted after a commit.
const KEEP: usize = 3;

/// How many names of the directory are looked at.
const SCAN_LIMIT: usize = 1000;

/// One version of the desired state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Desired {
    /// Its number.
    pub(crate) version: u64,
    /// The JSON it holds.
    pub(crate) spec: Vec<u8>,
}

/// The directory of versions.
#[derive(Debug)]
pub(crate) struct Store {
    dir: PathBuf,
}

fn name_of(version: u64) -> String {
    format!("{version:020}.json")
}

/// The version a file name stands for, if it is exactly one of ours.
fn version_of(name: &str) -> Option<u64> {
    let digits = name.strip_suffix(".json")?;
    if digits.len() == 20 && digits.bytes().all(|b| b.is_ascii_digit()) {
        digits.parse().ok()
    } else {
        None
    }
}

impl Store {
    /// Opens the store in `dir`, making it private to the user if it is
    /// new.
    ///
    /// # Errors
    ///
    /// When the directory cannot be made or is not one.
    pub(crate) fn open(dir: &Path) -> Result<Self> {
        match fs::DirBuilder::new().mode(0o700).create(dir) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error).context("creating the desired-state directory"),
        }
        let meta = fs::symlink_metadata(dir).context("reading the desired-state directory")?;
        ensure!(
            meta.is_dir(),
            "{} is not a directory (links are not followed)",
            dir.display()
        );
        Ok(Self {
            dir: dir.to_owned(),
        })
    }

    /// The versions present, newest first.
    fn versions(&self) -> Result<Vec<u64>> {
        let mut found = Vec::new();
        for entry in fs::read_dir(&self.dir)
            .context("listing the desired state")?
            .take(SCAN_LIMIT)
        {
            let entry = entry.context("listing the desired state")?;
            if let Some(version) = entry.file_name().to_str().and_then(version_of) {
                found.push(version);
            }
        }
        found.sort_unstable_by(|a, b| b.cmp(a));
        Ok(found)
    }

    /// The newest version that is whole: a file that is not valid JSON, or
    /// too large, is skipped (and reported) in favour of the one before.
    ///
    /// # Errors
    ///
    /// When the directory cannot be listed.
    pub(crate) fn latest(&self) -> Result<Option<Desired>> {
        for version in self.versions()? {
            match self.read(version) {
                Ok(spec) => return Ok(Some(Desired { version, spec })),
                Err(error) => {
                    warn!(
                        version,
                        error = format!("{error:#}"),
                        "skipping a desired-state file"
                    );
                }
            }
        }
        Ok(None)
    }

    fn read(&self, version: u64) -> Result<Vec<u8>> {
        let path = self.dir.join(name_of(version));
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(crate::keys::OPEN_FLAGS)
            .open(&path)
            .context("opening")?;
        let meta = file.metadata().context("reading the size")?;
        ensure!(meta.is_file(), "not a regular file");
        ensure!(
            usize::try_from(meta.len()).is_ok_and(|len| len <= SPEC_LIMIT),
            "too large"
        );
        let mut spec = Vec::new();
        std::io::Read::read_to_end(
            &mut std::io::Read::take(
                file,
                u64::try_from(SPEC_LIMIT)
                    .unwrap_or(u64::MAX)
                    .saturating_add(1),
            ),
            &mut spec,
        )
        .context("reading")?;
        ensure!(spec.len() <= SPEC_LIMIT, "too large");
        serde_json::from_slice::<serde_json::Value>(&spec).context("not JSON")?;
        Ok(spec)
    }

    /// Stores `spec` as `version`, which must be higher than every version
    /// present, and drops the versions beyond the newest [`KEEP`].
    ///
    /// # Errors
    ///
    /// When `spec` is not JSON or is too large, when `version` is not
    /// higher than one that exists, and when writing fails. Nothing is
    /// stored then.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "the agent stores what main sends from step 7.5")
    )]
    pub(crate) fn commit(&self, version: u64, spec: &[u8]) -> Result<()> {
        ensure!(spec.len() <= SPEC_LIMIT, "the specification is too large");
        serde_json::from_slice::<serde_json::Value>(spec)
            .context("the specification is not JSON")?;
        if let Some(&newest) = self.versions()?.first() {
            ensure!(
                version > newest,
                "version {version} is not newer than {newest}"
            );
        }
        let temporary = self.dir.join(format!(".{}.tmp", name_of(version)));
        let written = (|| -> std::io::Result<()> {
            let mut file = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&temporary)?;
            file.write_all(spec).and(file.sync_all())?;
            fs::rename(&temporary, self.dir.join(name_of(version)))
                .and_then(|()| File::open(&self.dir))
                .and_then(|dir| dir.sync_all())
        })();
        if let Err(error) = written {
            // A failed rename leaves the temporary file; it is not ours to
            // keep.
            let _ = fs::remove_file(&temporary);
            bail!("writing version {version}: {error}");
        }
        for old in self.versions().unwrap_or_default().into_iter().skip(KEEP) {
            if let Err(error) = fs::remove_file(self.dir.join(name_of(old))) {
                warn!(version = old, %error, "removing an old desired-state file failed");
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, Store) {
        let parent = tempfile::tempdir().unwrap();
        let store = Store::open(&parent.path().join("desired")).unwrap();
        (parent, store)
    }

    #[test]
    fn opening_a_store_that_already_exists_keeps_what_it_holds() {
        rakitra_testkit::log::init();
        let (parent, store) = store();
        store.commit(1, b"{}").unwrap();

        let again = Store::open(&parent.path().join("desired")).unwrap();

        assert_eq!(again.latest().unwrap().unwrap().version, 1);
    }

    #[test]
    fn the_size_limit_is_one_mebibyte() {
        assert_eq!(SPEC_LIMIT, 1_048_576);
    }

    #[test]
    fn an_empty_store_has_nothing() {
        rakitra_testkit::log::init();
        let (_parent, store) = store();

        assert_eq!(store.latest().unwrap(), None);
    }

    #[test]
    fn the_newest_version_wins() {
        rakitra_testkit::log::init();
        let (_parent, store) = store();
        store.commit(1, br#"{"apps":1}"#).unwrap();
        store.commit(2, br#"{"apps":2}"#).unwrap();

        let latest = store.latest().unwrap().unwrap();

        assert_eq!(latest.version, 2);
        assert_eq!(latest.spec, br#"{"apps":2}"#);
    }

    #[test]
    fn a_version_that_is_not_newer_is_refused() {
        rakitra_testkit::log::init();
        let (_parent, store) = store();
        store.commit(5, b"{}").unwrap();

        assert!(store.commit(5, b"{}").is_err());
        assert!(store.commit(4, b"{}").is_err());
        assert_eq!(store.latest().unwrap().unwrap().version, 5);
    }

    #[test]
    fn only_the_newest_few_are_kept() {
        rakitra_testkit::log::init();
        let (_parent, store) = store();
        for version in 1..=6 {
            store.commit(version, b"{}").unwrap();
        }

        assert_eq!(store.versions().unwrap(), vec![6, 5, 4]);
    }

    #[test]
    fn a_file_cut_short_falls_back_to_the_version_before() {
        rakitra_testkit::log::init();
        let (parent, store) = store();
        store.commit(1, br#"{"ok":true}"#).unwrap();
        store.commit(2, br#"{"ok":true}"#).unwrap();
        fs::write(
            parent.path().join("desired").join(name_of(2)),
            br#"{"ok":tr"#,
        )
        .unwrap();

        let latest = store.latest().unwrap().unwrap();

        assert_eq!(latest.version, 1);
    }

    #[test]
    fn a_specification_that_is_not_json_is_not_stored() {
        rakitra_testkit::log::init();
        let (_parent, store) = store();

        assert!(store.commit(1, b"not json").is_err());
        assert_eq!(store.latest().unwrap(), None);
    }

    #[test]
    fn a_specification_over_the_limit_is_not_stored() {
        rakitra_testkit::log::init();
        let (_parent, store) = store();
        let mut big = br#"{"x":""#.to_vec();
        big.resize(SPEC_LIMIT + 1, b'a');
        big.extend_from_slice(b"\"}");

        assert!(store.commit(1, &big).is_err());
    }

    #[test]
    fn other_names_in_the_directory_are_ignored() {
        rakitra_testkit::log::init();
        let (parent, store) = store();
        let dir = parent.path().join("desired");
        fs::write(dir.join("notes.json"), b"{}").unwrap();
        fs::write(dir.join("1.json"), b"{}").unwrap();
        fs::write(dir.join("00000000000000000009.json.bak"), b"{}").unwrap();

        assert_eq!(store.latest().unwrap(), None);
    }

    #[test]
    fn a_link_in_place_of_a_version_is_not_followed() {
        rakitra_testkit::log::init();
        let (parent, store) = store();
        let target = parent.path().join("secret.json");
        fs::write(&target, b"{}").unwrap();
        std::os::unix::fs::symlink(&target, parent.path().join("desired").join(name_of(3)))
            .unwrap();

        assert_eq!(store.latest().unwrap(), None);
    }

    #[test]
    fn the_directory_is_private_and_a_file_is_not_a_store() {
        rakitra_testkit::log::init();
        let parent = tempfile::tempdir().unwrap();
        let dir = parent.path().join("desired");
        Store::open(&dir).unwrap();
        let mode =
            std::os::unix::fs::PermissionsExt::mode(&fs::metadata(&dir).unwrap().permissions());
        fs::write(parent.path().join("file"), b"").unwrap();

        assert_eq!(mode & 0o777, 0o700);
        assert!(Store::open(&parent.path().join("file")).is_err());
    }

    #[test]
    fn a_name_of_the_right_length_with_a_letter_is_not_a_version() {
        assert_eq!(version_of("0000000000000000000a.json"), None);
        assert_eq!(version_of("00000000000000000007.json"), Some(7));
    }

    #[test]
    fn a_store_cannot_be_made_below_a_file() {
        rakitra_testkit::log::init();
        let parent = tempfile::tempdir().unwrap();
        let file = parent.path().join("file");
        fs::write(&file, b"x").unwrap();

        let error = Store::open(&file.join("desired")).unwrap_err();

        assert!(format!("{error:#}").contains("creating the desired-state directory"));
    }

    #[test]
    fn a_store_whose_directory_is_gone_cannot_list_or_commit() {
        rakitra_testkit::log::init();
        let (_parent, store) = store();
        fs::remove_dir(&store.dir).unwrap();

        assert!(store.latest().is_err());
        assert!(store.commit(1, b"{}").is_err());
    }

    #[test]
    fn a_commit_that_cannot_be_written_leaves_nothing_behind() {
        rakitra_testkit::log::init();
        let (_parent, store) = store();
        let temporary = store.dir.join(format!(".{}.tmp", name_of(1)));

        // A directory where the temporary file goes: it cannot be opened.
        fs::create_dir(&temporary).unwrap();
        assert!(store.commit(1, b"{}").is_err());
        fs::remove_dir(&temporary).unwrap();

        // A full disk: the write fails.
        std::os::unix::fs::symlink("/dev/full", &temporary).unwrap();
        let error = store.commit(1, b"{}").unwrap_err();
        assert!(
            format!("{error:#}").contains("writing version 1"),
            "{error:#}"
        );
        assert!(
            fs::symlink_metadata(&temporary).is_err(),
            "the link is removed"
        );
    }

    #[test]
    fn an_old_version_that_cannot_be_removed_does_not_fail_the_commit() {
        rakitra_testkit::log::init();
        let (_parent, store) = store();
        for old in 1..=3 {
            fs::create_dir(store.dir.join(name_of(old))).unwrap();
        }

        store.commit(9, b"{}").unwrap();

        assert_eq!(store.latest().unwrap().unwrap().version, 9);
        assert!(store.dir.join(name_of(1)).is_dir(), "the old one stays");
    }

    #[test]
    fn a_directory_in_place_of_a_version_is_skipped() {
        rakitra_testkit::log::init();
        let (_parent, store) = store();
        store.commit(1, b"{}").unwrap();
        fs::create_dir(store.dir.join(name_of(2))).unwrap();

        assert_eq!(store.latest().unwrap().unwrap().version, 1);
    }

    #[test]
    fn names_round_trip() {
        rakitra_testkit::log::init();
        assert_eq!(version_of(&name_of(42)), Some(42));
        assert_eq!(version_of(&name_of(u64::MAX)), Some(u64::MAX));
        assert_eq!(version_of("42.json"), None);
    }
}
