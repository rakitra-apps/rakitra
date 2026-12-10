//! The cloud images the system tests boot, pinned by URL and SHA-512
//! (ADR 0006), and how they are fetched and checked.
//!
//! Changing an image is a reviewed change to [`IMAGES`]. Where a distro
//! signs its checksums, the new SHA-512 is taken only after that signature
//! was checked against the distro's key; how, per distro, is in
//! `tools/vm/README.md`.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use thiserror::Error;

use crate::exec::{Cmd, ExecError, Runner};
use crate::tools::{ToolError, Tools};

/// How long one image may take to download.
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(3600);

/// The largest image curl accepts, in bytes: 4 GiB. A server that sends
/// more cannot fill the disk; the pinned images are well under 1 GiB.
const MAX_IMAGE_BYTES: &str = "4294967296";

/// How long hashing one image may take.
const HASH_TIMEOUT: Duration = Duration::from_secs(600);

/// The init system an image boots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Init {
    /// systemd.
    Systemd,
    /// `OpenRC`.
    OpenRc,
}

/// One pinned cloud image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Image {
    /// The name the CLI and the gates use, such as `debian-12`.
    pub name: &'static str,
    /// Where the image is downloaded from: an immutable, dated URL.
    pub url: &'static str,
    /// The SHA-512 of the image file, in lowercase hex.
    pub sha512: &'static str,
    /// The init system it boots.
    pub init: Init,
}

impl Image {
    /// The file name the image is cached under: the last part of its URL.
    #[must_use]
    pub fn file_name(&self) -> &'static str {
        self.url.rsplit('/').next().unwrap_or(self.url)
    }
}

/// The tier 1 images (docs/09-platform-support.md), for `x86_64`.
pub const IMAGES: &[Image] = &[
    Image {
        name: "debian-12",
        url: "https://cloud.debian.org/images/cloud/bookworm/20261209-2687/debian-12-genericcloud-amd64-20261209-2687.qcow2",
        sha512: "b2d62a18c4b9101f7c554b23488933d8bd7dffcfc5c0da3126b541601381bab4cd63fd12c75b25dd1cd3fbbcc43a98f796815daedd8f0e73c96e504c047292ab",
        init: Init::Systemd,
    },
    Image {
        name: "debian-13",
        url: "https://cloud.debian.org/images/cloud/trixie/20261209-2687/debian-13-genericcloud-amd64-20261209-2687.qcow2",
        sha512: "5edd7292735159fc16780bd3a4316e35a3efd1cfd0bf4f8696ebb59142c764d793a4b274bbae704c7cf63b8de8dc8bff03ac8ec2c4f6e1d5e7bd0d13607afb9b",
        init: Init::Systemd,
    },
    Image {
        name: "ubuntu-22.04",
        url: "https://cloud-images.ubuntu.com/releases/jammy/release-20261109/ubuntu-22.04-server-cloudimg-amd64.img",
        sha512: "b9a2defc5cd55af23b9a216a23cc91eb9092970f7574f2d59bc544a1ebf75b31386a3dda3f6e89bd73231ac33c4a7278abd2a7d09bc2855b15353d723bef1b79",
        init: Init::Systemd,
    },
    Image {
        name: "ubuntu-24.04",
        url: "https://cloud-images.ubuntu.com/releases/noble/release-20261017/ubuntu-24.04-server-cloudimg-amd64.img",
        sha512: "a4522881be8c71c3d656a377099055910907f3a35766c55146dc674b38c0704bae6811d89d511ac0d5f485d408708a61080e8b2486978608c9286efa6a4bf039",
        init: Init::Systemd,
    },
    Image {
        name: "alpine-3.25",
        url: "https://dl-cdn.alpinelinux.org/alpine/v3.25/releases/cloud/alpine-3.25.0-x86_64-cloudinit-r0.qcow2",
        sha512: "af5290eea096885627ee65ec2642cdcf5fcd7737dfc0cb6c2bf5a7a4089639ba9d49a6f07fe535f87715f5efa687403474017d75e219bb505bc0b838697d22b2",
        init: Init::OpenRc,
    },
];

/// The image called `name`.
#[must_use]
pub fn find(name: &str) -> Option<&'static Image> {
    IMAGES.iter().find(|image| image.name == name)
}

/// Why an image could not be fetched or checked.
#[derive(Debug, Error)]
pub enum ImageError {
    /// A host program is missing.
    #[error(transparent)]
    Tool(#[from] ToolError),
    /// A host program could not be run.
    #[error(transparent)]
    Exec(#[from] ExecError),
    /// The download failed.
    #[error("downloading {url} failed: {stderr}")]
    Download {
        /// The URL.
        url: &'static str,
        /// What curl said.
        stderr: String,
    },
    /// sha512sum failed or printed something else than a hash.
    #[error("cannot hash {}: {detail}", path.display())]
    Hash {
        /// The file.
        path: PathBuf,
        /// What went wrong.
        detail: String,
    },
    /// The file is not the pinned image. It has been deleted.
    #[error("{} does not match its pinned SHA-512 and was deleted (got {actual})", path.display())]
    Mismatch {
        /// The file.
        path: PathBuf,
        /// Its SHA-512.
        actual: String,
    },
    /// A file in the cache cannot be read, moved or removed.
    #[error("cannot use {}", path.display())]
    Cache {
        /// The file.
        path: PathBuf,
        /// What failed.
        #[source]
        source: io::Error,
    },
}

/// The SHA-512 that `sha512sum` printed for its stdin: 128 lowercase hex
/// digits followed by `  -`.
fn parse_sha512sum(stdout: &str) -> Option<&str> {
    let hash = stdout.strip_suffix("  -\n")?;
    (hash.len() == 128 && hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
        .then_some(hash)
}

/// Checks that the file at `path` has the SHA-512 `expected`, and deletes
/// it when it does not.
///
/// # Errors
///
/// [`ImageError::Mismatch`] for another file, [`ImageError::Hash`] when it
/// cannot be hashed.
pub fn verify(
    runner: &mut dyn Runner,
    tools: &Tools,
    path: &Path,
    expected: &str,
) -> Result<(), ImageError> {
    let output = runner.run(
        &Cmd::new(tools.find("sha512sum")?).stdin(path),
        HASH_TIMEOUT,
    )?;
    let stdout = output.stdout_text();
    let actual = match parse_sha512sum(&stdout) {
        Some(hash) if output.success() => hash,
        _ => {
            return Err(ImageError::Hash {
                path: path.to_owned(),
                detail: format!("{:?}: {}", output.code, output.stderr_text().trim()),
            });
        }
    };
    if actual == expected {
        return Ok(());
    }
    fs::remove_file(path).map_err(|source| ImageError::Cache {
        path: path.to_owned(),
        source,
    })?;
    Err(ImageError::Mismatch {
        path: path.to_owned(),
        actual: actual.to_owned(),
    })
}

/// The verified image in `cache`, downloaded first when it is not there.
///
/// # Errors
///
/// [`ImageError`] when it cannot be downloaded, or the file is not the
/// pinned image.
pub fn fetch(
    runner: &mut dyn Runner,
    tools: &Tools,
    image: &Image,
    cache: &Path,
) -> Result<PathBuf, ImageError> {
    let path = cache.join(image.file_name());
    if path.exists() {
        verify(runner, tools, &path, image.sha512)?;
        return Ok(path);
    }
    let cache_error = |path: &Path| {
        let path = path.to_owned();
        move |source| ImageError::Cache { path, source }
    };
    fs::create_dir_all(cache).map_err(cache_error(cache))?;
    let part = cache.join(format!("{}.part", image.file_name()));
    let curl = Cmd::new(tools.find("curl")?)
        .args([
            "--proto",
            "=https",
            "--tlsv1.2",
            "--fail",
            "--silent",
            "--show-error",
        ])
        .args(["--location", "--max-filesize", MAX_IMAGE_BYTES, "--output"])
        .arg(&part)
        .arg(image.url);
    let output = runner.run(&curl, DOWNLOAD_TIMEOUT)?;
    if !output.success() {
        // A partial download is never kept; it may not exist at all.
        let _ = fs::remove_file(&part);
        return Err(ImageError::Download {
            url: image.url,
            stderr: output.stderr_text().trim().to_owned(),
        });
    }
    verify(runner, tools, &part, image.sha512)?;
    fs::rename(&part, &path).map_err(cache_error(&path))?;
    Ok(path)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use crate::exec::Output;
    use crate::fake::{FakeRunner, fake_tools};

    /// SHA-512 of "abc", from FIPS 180-2 appendix C.
    const ABC: &str = "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f";

    fn hashed(hash: &str) -> Output {
        Output {
            code: Some(0),
            stdout: format!("{hash}  -\n").into_bytes(),
            stderr: vec![],
        }
    }

    #[test]
    fn images_are_unique_dated_https_urls_with_a_sha512() {
        let mut names = std::collections::HashSet::new();
        for image in IMAGES {
            assert!(names.insert(image.name), "{} twice", image.name);
            assert!(image.url.starts_with("https://"), "{}", image.url);
            assert!(!image.url.contains("latest"), "{}", image.url);
            assert!(
                parse_sha512sum(&format!("{}  -\n", image.sha512)).is_some(),
                "{}",
                image.name
            );
        }
    }

    #[test]
    fn images_cover_every_tier_one_distro() {
        let names: Vec<_> = IMAGES.iter().map(|image| image.name).collect();
        assert_eq!(
            names,
            [
                "debian-12",
                "debian-13",
                "ubuntu-22.04",
                "ubuntu-24.04",
                "alpine-3.25"
            ]
        );
        assert_eq!(find("alpine-3.25").unwrap().init, Init::OpenRc);
        assert_eq!(find("debian-12").unwrap().init, Init::Systemd);
    }

    #[test]
    fn find_knows_only_the_pinned_names() {
        assert_eq!(
            find("ubuntu-24.04").map(|image| image.name),
            Some("ubuntu-24.04")
        );
        for name in ["", "debian", "Debian-12", "debian-12 ", "debian-12\0"] {
            assert_eq!(find(name), None, "{name:?}");
        }
    }

    #[test]
    fn file_name_is_the_last_part_of_the_url() {
        assert_eq!(
            find("debian-13").unwrap().file_name(),
            "debian-13-genericcloud-amd64-20261209-2687.qcow2"
        );
        let bare = Image {
            name: "x",
            url: "image.qcow2",
            sha512: ABC,
            init: Init::Systemd,
        };
        assert_eq!(bare.file_name(), "image.qcow2");
    }

    #[test]
    fn parse_sha512sum_reads_a_hash_of_stdin() {
        assert_eq!(parse_sha512sum(&format!("{ABC}  -\n")), Some(ABC));
    }

    #[test]
    fn parse_sha512sum_refuses_anything_else() {
        let upper = ABC.to_uppercase();
        let short = &ABC[1..];
        let long = format!("{ABC}0");
        let not_hex = ABC.replace('a', "g");
        for text in [
            String::new(),
            format!("{ABC}  -"),
            format!("{ABC} *-\n"),
            format!("{ABC}  file\n"),
            format!("{upper}  -\n"),
            format!("{short}  -\n"),
            format!("{long}  -\n"),
            format!("{not_hex}  -\n"),
        ] {
            assert_eq!(parse_sha512sum(&text), None, "{text:?}");
        }
    }

    #[test]
    fn verify_accepts_the_pinned_hash_and_feeds_the_file_to_sha512sum() {
        let (dir, tools) = fake_tools();
        let file = dir.path().join("image");
        fs::write(&file, "x").unwrap();
        let mut runner = FakeRunner::new(|_| Ok(hashed(ABC)));
        verify(&mut runner, &tools, &file, ABC).unwrap();
        assert!(file.exists());
        let call = &runner.calls[0];
        assert_eq!(call.program(), dir.path().join("sha512sum"));
        assert_eq!(call.stdin_file(), Some(file.as_path()));
        assert!(call.argv().is_empty(), "the file goes to stdin, not argv");
    }

    #[test]
    fn verify_deletes_a_file_with_another_hash() {
        let (dir, tools) = fake_tools();
        let file = dir.path().join("image");
        fs::write(&file, "x").unwrap();
        let other = "0".repeat(128);
        let mut runner = FakeRunner::new(move |_| Ok(hashed(&other)));
        let error = verify(&mut runner, &tools, &file, ABC).unwrap_err();
        assert!(
            matches!(error, ImageError::Mismatch { ref path, ref actual } if *path == file && *actual == "0".repeat(128))
        );
        assert!(!file.exists());
    }

    #[test]
    fn verify_reports_a_failed_hash_and_keeps_the_file() {
        let (dir, tools) = fake_tools();
        let file = dir.path().join("image");
        fs::write(&file, "x").unwrap();
        for output in [
            Output {
                code: Some(1),
                stdout: vec![],
                stderr: b"read error\n".to_vec(),
            },
            Output {
                code: Some(1),
                ..hashed(ABC)
            },
            Output {
                code: Some(0),
                stdout: b"nonsense\n".to_vec(),
                stderr: vec![],
            },
        ] {
            let mut runner = FakeRunner::new(move |_| Ok(output.clone()));
            let error = verify(&mut runner, &tools, &file, ABC).unwrap_err();
            assert!(matches!(error, ImageError::Hash { ref path, .. } if *path == file));
        }
        assert!(file.exists());
        let mut runner = FakeRunner::new(|_| {
            Ok(Output {
                code: Some(1),
                stdout: vec![],
                stderr: b"read error\n".to_vec(),
            })
        });
        let message = verify(&mut runner, &tools, &file, ABC)
            .unwrap_err()
            .to_string();
        assert!(message.ends_with("Some(1): read error"), "{message}");
    }

    #[test]
    fn verify_reports_a_mismatch_it_cannot_delete() {
        let (dir, tools) = fake_tools();
        let missing = dir.path().join("gone");
        let mut runner = FakeRunner::new(|_| Ok(hashed(&"1".repeat(128))));
        let error = verify(&mut runner, &tools, &missing, ABC).unwrap_err();
        assert!(matches!(error, ImageError::Cache { ref path, .. } if *path == missing));
    }

    #[test]
    fn verify_needs_sha512sum() {
        let dir = rakitra_testkit::private_dir().unwrap();
        let tools = Tools::in_dirs(vec![dir.path().to_owned()]);
        let mut runner = FakeRunner::silent();
        let error = verify(&mut runner, &tools, Path::new("/x"), ABC).unwrap_err();
        assert!(matches!(error, ImageError::Tool(_)));
        assert!(runner.calls.is_empty(), "nothing runs without sha512sum");
    }

    #[test]
    fn fetch_downloads_over_https_only_then_verifies_and_moves_into_place() {
        let (dir, tools) = fake_tools();
        let cache = dir.path().join("cache");
        let image = Image {
            name: "t",
            url: "https://example.org/a/t.qcow2",
            sha512: ABC,
            init: Init::Systemd,
        };
        let mut runner = FakeRunner::new(|cmd| {
            if cmd.program().ends_with("curl") {
                let part = cmd
                    .argv()
                    .iter()
                    .skip_while(|arg| *arg != "--output")
                    .nth(1)
                    .unwrap();
                fs::write(part, "image").unwrap();
                Ok(Output {
                    code: Some(0),
                    ..Output::default()
                })
            } else {
                Ok(hashed(ABC))
            }
        });
        let path = fetch(&mut runner, &tools, &image, &cache).unwrap();
        assert_eq!(path, cache.join("t.qcow2"));
        assert_eq!(fs::read_to_string(&path).unwrap(), "image");
        assert!(!cache.join("t.qcow2.part").exists());
        let curl = &runner.calls[0];
        assert_eq!(
            curl.argv(),
            [
                "--proto",
                "=https",
                "--tlsv1.2",
                "--fail",
                "--silent",
                "--show-error",
                "--location",
                "--max-filesize",
                "4294967296",
                "--output",
                cache.join("t.qcow2.part").to_str().unwrap(),
                "https://example.org/a/t.qcow2",
            ]
        );
        assert_eq!(
            runner.calls[1].stdin_file(),
            Some(cache.join("t.qcow2.part").as_path())
        );
    }

    #[test]
    fn fetch_reuses_a_cached_image_after_verifying_it() {
        let (dir, tools) = fake_tools();
        let image = Image {
            name: "t",
            url: "https://example.org/t.qcow2",
            sha512: ABC,
            init: Init::Systemd,
        };
        fs::write(dir.path().join("t.qcow2"), "cached").unwrap();
        let mut runner = FakeRunner::new(|_| Ok(hashed(ABC)));
        let path = fetch(&mut runner, &tools, &image, dir.path()).unwrap();
        assert_eq!(path, dir.path().join("t.qcow2"));
        assert_eq!(runner.calls.len(), 1);
        assert!(runner.calls[0].program().ends_with("sha512sum"));
    }

    #[test]
    fn fetch_deletes_a_cached_image_that_was_changed() {
        let (dir, tools) = fake_tools();
        let image = Image {
            name: "t",
            url: "https://example.org/t.qcow2",
            sha512: ABC,
            init: Init::Systemd,
        };
        fs::write(dir.path().join("t.qcow2"), "tampered").unwrap();
        let mut runner = FakeRunner::new(|_| Ok(hashed(&"2".repeat(128))));
        let error = fetch(&mut runner, &tools, &image, dir.path()).unwrap_err();
        assert!(matches!(error, ImageError::Mismatch { .. }));
        assert!(!dir.path().join("t.qcow2").exists());
    }

    #[test]
    fn fetch_drops_a_failed_download() {
        let (dir, tools) = fake_tools();
        let image = Image {
            name: "t",
            url: "https://example.org/t.qcow2",
            sha512: ABC,
            init: Init::Systemd,
        };
        let mut runner = FakeRunner::new(|cmd| {
            let part = cmd
                .argv()
                .iter()
                .skip_while(|arg| *arg != "--output")
                .nth(1)
                .unwrap();
            fs::write(part, "half").unwrap();
            Ok(Output {
                code: Some(22),
                stdout: vec![],
                stderr: b"curl: (22) 404\n".to_vec(),
            })
        });
        let error = fetch(&mut runner, &tools, &image, dir.path()).unwrap_err();
        assert!(
            matches!(error, ImageError::Download { url: "https://example.org/t.qcow2", ref stderr } if stderr == "curl: (22) 404")
        );
        assert!(!dir.path().join("t.qcow2.part").exists());
        assert!(!dir.path().join("t.qcow2").exists());
    }

    #[test]
    fn fetch_never_keeps_a_download_with_the_wrong_hash() {
        let (dir, tools) = fake_tools();
        let image = Image {
            name: "t",
            url: "https://example.org/t.qcow2",
            sha512: ABC,
            init: Init::Systemd,
        };
        let mut runner = FakeRunner::new(|cmd| {
            if cmd.program().ends_with("curl") {
                let part = cmd
                    .argv()
                    .iter()
                    .skip_while(|arg| *arg != "--output")
                    .nth(1)
                    .unwrap();
                fs::write(part, "evil").unwrap();
                Ok(Output {
                    code: Some(0),
                    ..Output::default()
                })
            } else {
                Ok(hashed(&"3".repeat(128)))
            }
        });
        let error = fetch(&mut runner, &tools, &image, dir.path()).unwrap_err();
        assert!(matches!(error, ImageError::Mismatch { .. }));
        assert!(!dir.path().join("t.qcow2.part").exists());
        assert!(!dir.path().join("t.qcow2").exists());
    }

    #[test]
    fn fetch_reports_a_cache_it_cannot_create() {
        let (dir, tools) = fake_tools();
        let blocker = dir.path().join("file");
        fs::write(&blocker, "").unwrap();
        let image = Image {
            name: "t",
            url: "https://example.org/t.qcow2",
            sha512: ABC,
            init: Init::Systemd,
        };
        let mut runner = FakeRunner::silent();
        let error = fetch(&mut runner, &tools, &image, &blocker.join("cache")).unwrap_err();
        assert!(
            matches!(error, ImageError::Cache { ref path, .. } if *path == blocker.join("cache"))
        );
    }

    #[test]
    fn fetch_reports_a_download_it_cannot_move_into_place() {
        let (dir, tools) = fake_tools();
        let image = Image {
            name: "t",
            url: "https://example.org/t.qcow2",
            sha512: ABC,
            init: Init::Systemd,
        };
        // curl "succeeds" without writing the file, so there is nothing to move.
        let mut runner = FakeRunner::new(|cmd| {
            if cmd.program().ends_with("curl") {
                Ok(Output {
                    code: Some(0),
                    ..Output::default()
                })
            } else {
                Ok(hashed(ABC))
            }
        });
        let error = fetch(&mut runner, &tools, &image, dir.path()).unwrap_err();
        assert!(
            matches!(error, ImageError::Cache { ref path, .. } if *path == dir.path().join("t.qcow2"))
        );
    }
}
