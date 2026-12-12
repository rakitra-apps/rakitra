use std::io::Write as _;
use std::time::Duration;

use flate2::Compression;
use flate2::write::GzEncoder;
use tempfile::TempDir;

use super::*;
use crate::fetch::tests::fake_curl;

/// A toolchain archive with `go/bin/go`, and the SHA-256 of it.
fn archive(dir: &Path) -> (PathBuf, &'static str) {
    let mut builder = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_gnu();
    header.set_mode(0o755);
    header.set_size(2);
    header.set_cksum();
    builder
        .append_data(&mut header, "go/bin/go", &b"go"[..])
        .unwrap();
    let tar = builder.into_inner().unwrap();
    let mut gz = GzEncoder::new(Vec::new(), Compression::fast());
    gz.write_all(&tar).unwrap();
    let bytes = gz.finish().unwrap();
    let path = dir.join("fixture.tar.gz");
    fs::write(&path, &bytes).unwrap();
    let sha = hash_file(&path).unwrap();
    (path, String::leak(sha))
}

struct Setup {
    work: TempDir,
    store: Toolchains,
    artifact: Artifact,
}

/// A store whose `curl` copies the fixture and counts its runs.
fn setup(body: Option<&str>) -> Setup {
    let work = tempfile::tempdir().unwrap();
    let (fixture, sha256) = archive(work.path());
    let count = work.path().join("runs");
    let body = body.map_or_else(
        || {
            format!(
                "echo run >> '{}'; cp '{}' \"$out\"",
                count.display(),
                fixture.display()
            )
        },
        str::to_owned,
    );
    let curl = Curl::new(fake_curl(work.path(), &body), Duration::from_secs(30));
    let store = Toolchains::new(work.path().join("toolchains"), Arch::X86_64, curl);
    Setup {
        work,
        store,
        artifact: Artifact {
            url: "https://example.org/go.tar.gz",
            sha256,
            strip: 1,
        },
    }
}

fn runs(setup: &Setup) -> usize {
    fs::read_to_string(setup.work.path().join("runs")).map_or(0, |text| text.lines().count())
}

fn leftovers(setup: &Setup) -> usize {
    fs::read_dir(setup.store.root().join(".download")).map_or(0, Iterator::count)
}

#[tokio::test]
async fn a_toolchain_is_installed_once_and_whole() {
    let setup = setup(None);
    let dir = setup
        .store
        .install("go@1.0.0", setup.artifact)
        .await
        .unwrap();
    assert_eq!(dir, setup.store.root().join("go@1.0.0"));
    assert_eq!(
        fs::read(dir.join("bin/go")).ok().as_deref(),
        Some(&b"go"[..])
    );
    assert_eq!(leftovers(&setup), 0);
    let again = setup.store.install("go@1.0.0", setup.artifact).await;
    assert_eq!(again.ok(), Some(dir));
    assert_eq!(runs(&setup), 1);
}

#[tokio::test]
async fn a_wrong_checksum_installs_nothing() {
    let setup = setup(None);
    let artifact = Artifact {
        sha256: "00",
        ..setup.artifact
    };
    let result = setup.store.install("go@1.0.0", artifact).await;
    assert!(
        matches!(result, Err(ToolchainError::Checksum)),
        "{result:?}"
    );
    assert!(!setup.store.root().join("go@1.0.0").exists());
    assert_eq!(leftovers(&setup), 0);
}

#[tokio::test]
async fn a_failed_download_installs_nothing() {
    let setup = setup(Some("echo partial > \"$out\"; exit 28"));
    let result = setup.store.install("go@1.0.0", setup.artifact).await;
    assert!(
        matches!(result, Err(ToolchainError::Download(_))),
        "{result:?}"
    );
    assert!(!setup.store.root().join("go@1.0.0").exists());
    assert_eq!(leftovers(&setup), 0);
}

#[tokio::test]
async fn an_archive_that_breaks_the_rules_installs_nothing() {
    let setup = setup(None);
    // Stripping three directories leaves nothing of `go/bin/go`.
    let artifact = Artifact {
        strip: 3,
        ..setup.artifact
    };
    let result = setup.store.install("go@1.0.0", artifact).await;
    assert!(
        matches!(result, Err(ToolchainError::Archive(_))),
        "{result:?}"
    );
    assert!(!setup.store.root().join("go@1.0.0").exists());
    assert_eq!(leftovers(&setup), 0);
}

#[tokio::test]
async fn leftovers_of_a_crash_are_cleared_first() {
    let setup = setup(None);
    let downloads = setup.store.root().join(".download");
    fs::create_dir_all(downloads.join("go@1.0.0.partial/bin")).unwrap();
    fs::write(downloads.join("go@1.0.0.tar.gz"), "half").unwrap();
    let result = setup.store.install("go@1.0.0", setup.artifact).await;
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(leftovers(&setup), 0);
}

#[tokio::test]
async fn a_file_with_a_toolchain_name_is_refused() {
    let setup = setup(None);
    fs::create_dir_all(setup.store.root()).unwrap();
    fs::write(setup.store.root().join("go@1.0.0"), "").unwrap();
    let result = setup.store.install("go@1.0.0", setup.artifact).await;
    match result {
        Err(error @ ToolchainError::NotADirectory(_)) => {
            assert_eq!(
                error.to_string(),
                "go@1.0.0 in the toolchains directory is not a directory"
            );
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(runs(&setup), 0);
}

#[tokio::test]
async fn a_toolchains_directory_that_cannot_be_made_is_an_io_error() {
    let work = tempfile::tempdir().unwrap();
    fs::write(work.path().join("file"), "").unwrap();
    let curl = Curl::new("/nonexistent", Duration::from_secs(1));
    let store = Toolchains::new(work.path().join("file/toolchains"), Arch::X86_64, curl);
    let result = store.ensure(Toolchain::go()).await;
    assert!(
        matches!(result, Err(ToolchainError::Io { .. })),
        "{result:?}"
    );
    let blocked = Toolchains::new(
        work.path().join("missing/toolchains"),
        Arch::Aarch64,
        Curl::new("/x", Duration::ZERO),
    );
    let result = blocked.ensure(Toolchain::go()).await;
    assert!(matches!(
        result,
        Err(ToolchainError::Io {
            what: "making the toolchains directory",
            ..
        })
    ));
}

#[tokio::test]
async fn ensure_downloads_the_pinned_artifact_for_the_architecture() {
    let setup = setup(Some("exit 6"));
    let result = setup.store.ensure(Toolchain::go()).await;
    assert!(matches!(result, Err(ToolchainError::Download(_))));
    let log = fs::read_to_string(setup.work.path().join("args")).unwrap_or_default();
    assert!(
        log.contains(Toolchain::go().artifact(Arch::X86_64).url),
        "{log}"
    );
    assert!(log.contains(&format!(".download/{}.tar.gz", Toolchain::go().dir_name())));
}

#[test]
fn hashes_are_lowercase_hex_sha256() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("abc");
    fs::write(&path, "abc").unwrap();
    assert_eq!(
        hash_file(&path).ok().as_deref(),
        Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
    );
    assert!(matches!(
        hash_file(&dir.path().join("missing")),
        Err(ToolchainError::Io { .. })
    ));
}

#[test]
fn removing_what_is_not_there_is_fine_and_other_failures_are_not() {
    let dir = tempfile::tempdir().unwrap();
    assert!(remove_file(&dir.path().join("missing")).is_ok());
    assert!(remove_tree(&dir.path().join("missing")).is_ok());
    assert!(remove_file(dir.path()).is_err());
    fs::write(dir.path().join("file"), "").unwrap();
    assert!(remove_tree(&dir.path().join("file")).is_err());
    assert!(matches!(
        installed(&dir.path().join("file/x"), "x"),
        Err(ToolchainError::Io { .. })
    ));
}

#[tokio::test]
async fn file_work_that_panics_is_an_io_error() {
    let result: Result<(), _> = blocking(|| panic!("boom")).await;
    assert!(matches!(
        result,
        Err(ToolchainError::Io {
            what: "file work",
            ..
        })
    ));
}

#[test]
fn the_fixed_limits_are_as_documented() {
    assert_eq!(MAX_ARCHIVE, 512 * 1024 * 1024);
    assert_eq!(EXTRACT.max_bytes, 2 * 1024 * 1024 * 1024);
    assert_eq!(EXTRACT.max_entries, 100_000);
    assert_eq!(EXTRACT.symlinks, Symlinks::Inside);
}
