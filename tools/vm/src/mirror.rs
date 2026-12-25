//! A local apk mirror inside the guest, so that the Alpine installer's own
//! `apk add` runs while the VM stays without a network (ADR 0006).
//!
//! The host downloads the repositories' signed indexes, the guest's `apk`
//! works out which packages [`PACKAGES`] needs, and the host fetches exactly
//! those. `apk` in the guest checks the index signatures with the keys of the
//! pinned image and every package against its index, so nothing here is
//! trusted for more than carrying bytes.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use thiserror::Error;

use crate::exec::Cmd;
use crate::guest::{Vm, VmError};
use crate::tools::Tools;

/// The release of the `alpine` image in [`crate::image::IMAGES`].
const URL: &str = "https://dl-cdn.alpinelinux.org/alpine/v3.25";

/// The repositories of the release that hold [`PACKAGES`].
const REPOSITORIES: [&str; 2] = ["main", "community"];

/// What `packaging/install-files.sh` installs on Alpine.
pub const PACKAGES: [&str; 5] = ["git", "nftables", "libcap-utils", "su-exec", "shadow"];

/// Where the mirror is in the guest.
const GUEST: &str = "/root/mirror";

/// No index or package of [`PACKAGES`] comes near this many bytes.
const MAX_BYTES: &str = "33554432";

const DOWNLOAD_TIMEOUT: Duration = Duration::from_mins(5);

/// Why the mirror could not be made.
#[derive(Debug, Error)]
pub enum MirrorError {
    /// The VM or a host program could not be used.
    #[error(transparent)]
    Vm(#[from] VmError),
    /// A file could not be fetched.
    #[error("cannot download {url}: {stderr}")]
    Download {
        /// Where from.
        url: String,
        /// What curl printed.
        stderr: String,
    },
    /// The cache cannot be written.
    #[error("{path}: {source}")]
    Cache {
        /// The file or directory.
        path: PathBuf,
        /// What happened.
        source: std::io::Error,
    },
    /// The guest named something that is not a package of the mirror.
    #[error("apk listed {line:?}, which is not a package of the mirror")]
    Listing {
        /// What it printed.
        line: String,
    },
}

/// The repository and file name in a line of `apk fetch --url`. The guest
/// chooses both, so they become a host path and a URL only when plain.
fn package(line: &str) -> Option<(&'static str, &str)> {
    let rest = line.strip_prefix(GUEST)?.strip_prefix('/')?;
    let (repository, file) = rest.split_once("/x86_64/")?;
    let repository = REPOSITORIES.into_iter().find(|r| *r == repository)?;
    let plain = file.strip_suffix(".apk").is_some()
        && !file.starts_with(['.', '-'])
        && file
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b));
    plain.then_some((repository, file))
}

/// The package in a line such as `(1/9) Installing git (2.56.1-r0)`.
fn planned(line: &str) -> Option<&str> {
    let mut words = line.strip_prefix('(')?.split_whitespace();
    match words.nth(1)? {
        "Installing" | "Upgrading" | "Downgrading" | "Replacing" => words.next(),
        _ => None,
    }
}

/// Fetches `url` to `path`; a partial file is never left at `path`.
fn download(vm: &mut Vm<'_>, curl: &Path, url: &str, path: &Path) -> Result<(), MirrorError> {
    let mut part = path.as_os_str().to_owned();
    part.push(".part");
    let part = PathBuf::from(part);
    let cmd = Cmd::new(curl)
        .args([
            "--proto",
            "=https",
            "--tlsv1.2",
            "--fail",
            "--silent",
            "--show-error",
        ])
        .args(["--location", "--max-filesize", MAX_BYTES, "--output"])
        .arg(&part)
        .arg(url);
    let output = vm.host(&cmd, DOWNLOAD_TIMEOUT)?;
    if !output.success() {
        // It may not exist at all.
        let _ = fs::remove_file(&part);
        return Err(MirrorError::Download {
            url: url.to_owned(),
            stderr: output.stderr_text().trim().to_owned(),
        });
    }
    fs::rename(&part, path).map_err(|source| MirrorError::Cache {
        path: path.to_owned(),
        source,
    })
}

/// Puts the mirror into the guest and makes it `apk`'s only source. Packages
/// are kept in `cache`; the indexes are fetched every time. Returns how many
/// packages were sent.
///
/// # Errors
///
/// [`MirrorError`] for the first step that did not work.
pub fn provision(vm: &mut Vm<'_>, tools: &Tools, cache: &Path) -> Result<usize, MirrorError> {
    let curl = tools.find("curl").map_err(VmError::from)?;
    for repository in REPOSITORIES {
        let local = cache.join(repository);
        fs::create_dir_all(&local).map_err(|source| MirrorError::Cache {
            path: local.clone(),
            source,
        })?;
        let remote = format!("{GUEST}/{repository}/x86_64");
        vm.check(&["mkdir", "-p", &remote])?;
        let index = local.join("APKINDEX.tar.gz");
        let url = format!("{URL}/{repository}/x86_64/APKINDEX.tar.gz");
        download(vm, &curl, &url, &index)?;
        vm.upload(&index, &format!("{remote}/APKINDEX.tar.gz"))?;
    }
    let sources = REPOSITORIES.map(|r| format!("{GUEST}/{r}\n")).concat();
    vm.check(&[
        "sh",
        "-c",
        &format!("printf '%s' '{sources}' > /etc/apk/repositories"),
    ])?;
    vm.check(&["apk", "update"])?;
    // What `apk add` would install, `install_if` packages included, which
    // `apk fetch --recursive` leaves out.
    let mut add = vec!["apk", "add", "--simulate"];
    add.extend(PACKAGES);
    let plan = vm.check(&add)?;
    let mut fetch = vec!["apk", "fetch", "--simulate", "--url"];
    for name in plan.lines().filter_map(planned) {
        // Never an option of the next command.
        if name.starts_with('-') {
            return Err(MirrorError::Listing {
                line: name.to_owned(),
            });
        }
        fetch.push(name);
    }
    let listing = vm.check(&fetch)?;
    let mut sent = 0_usize;
    for line in listing.lines() {
        let Some((repository, file)) = package(line) else {
            return Err(MirrorError::Listing {
                line: line.to_owned(),
            });
        };
        let local = cache.join(repository).join(file);
        if !local.is_file() {
            let url = format!("{URL}/{repository}/x86_64/{file}");
            download(vm, &curl, &url, &local)?;
        }
        vm.upload(&local, &format!("{GUEST}/{repository}/x86_64/{file}"))?;
        sent = sent.saturating_add(1);
    }
    Ok(sent)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    use crate::fake::{failed, fake_tools, ok, with_vm, with_vm_host};
    use crate::image::IMAGES;

    const LISTING: &str = "/root/mirror/main/x86_64/git-2.56.1-r0.apk\n\
        /root/mirror/community/x86_64/shadow-4.20.5-r0.apk\n";

    const PLAN: &str = "(1/2) Installing git (2.56.1-r0)\n\
        (2/2) Upgrading shadow (4.20.4-r0 -> 4.20.5-r0)\n\
        Executing busybox-1.38.0-r13.trigger\n\
        OK: 40 MiB in 50 packages\n";

    fn listing(line: &str) -> crate::exec::Output {
        if line.contains("'--simulate' 'git'") {
            ok(PLAN)
        } else if line.contains("'fetch'") {
            ok(LISTING)
        } else {
            ok("")
        }
    }

    #[test]
    fn the_mirror_carries_what_apk_asks_for() {
        let cache = rakitra_testkit::private_dir().unwrap();
        let (_dir, tools) = fake_tools();
        let (result, lines) = with_vm(
            |line, _| Ok(listing(line)),
            |vm| provision(vm, &tools, cache.path()),
        );
        assert_eq!(result.unwrap(), 2);
        assert!(cache.path().join("main/git-2.56.1-r0.apk").is_file());
        assert!(
            cache
                .path()
                .join("community/shadow-4.20.5-r0.apk")
                .is_file()
        );
        assert!(lines.iter().any(|l| l.contains("> /etc/apk/repositories")));
        assert!(lines.iter().any(|l| l.contains("'apk' 'update'")));
        assert!(
            lines.iter().any(|l| l.ends_with("'--url' 'git' 'shadow'")),
            "{lines:?}"
        );
    }

    #[test]
    fn a_planned_package_that_looks_like_an_option_is_refused() {
        let cache = rakitra_testkit::private_dir().unwrap();
        let (_dir, tools) = fake_tools();
        let (result, _) = with_vm(
            |line, _| {
                Ok(if line.contains("'--simulate' 'git'") {
                    ok("(1/1) Installing --output (1)\n")
                } else {
                    ok("")
                })
            },
            |vm| provision(vm, &tools, cache.path()),
        );
        assert!(matches!(result, Err(MirrorError::Listing { .. })));
    }

    #[test]
    fn a_cached_package_is_not_fetched_again() {
        let cache = rakitra_testkit::private_dir().unwrap();
        fs::create_dir(cache.path().join("main")).unwrap();
        fs::write(cache.path().join("main/git-2.56.1-r0.apk"), "cached").unwrap();
        let (_dir, tools) = fake_tools();
        let (result, _) = with_vm(
            |line, _| Ok(listing(line)),
            |vm| provision(vm, &tools, cache.path()),
        );
        assert_eq!(result.unwrap(), 2);
        let kept = fs::read_to_string(cache.path().join("main/git-2.56.1-r0.apk")).unwrap();
        assert_eq!(kept, "cached");
    }

    #[test]
    fn a_line_that_is_not_a_package_of_the_mirror_is_refused() {
        for line in [
            "",
            "fetch https://example.test/git.apk",
            "/root/mirror/testing/x86_64/git.apk",
            "/root/mirror/main/aarch64/git.apk",
            "/root/mirror/main/x86_64/../../etc/passwd",
            "/root/mirror/main/x86_64/a/b.apk",
            "/root/mirror/main/x86_64/.hidden.apk",
            "/root/mirror/main/x86_64/-o.apk",
            "/root/mirror/main/x86_64/git.tar",
            "/root/mirror/main/x86_64/g it.apk",
            "/root/mirror/main/x86_64/git?x=.apk",
        ] {
            assert_eq!(package(line), None, "{line:?}");
        }
        let cache = rakitra_testkit::private_dir().unwrap();
        let (_dir, tools) = fake_tools();
        let (result, _) = with_vm(
            |line, _| {
                Ok(if line.contains("'fetch'") {
                    ok("/etc/shadow\n")
                } else {
                    ok("")
                })
            },
            |vm| provision(vm, &tools, cache.path()),
        );
        assert!(matches!(result, Err(MirrorError::Listing { .. })));
    }

    #[test]
    fn a_failed_download_leaves_nothing_behind() {
        let cache = rakitra_testkit::private_dir().unwrap();
        let (_dir, tools) = fake_tools();
        let (result, _) = with_vm_host(
            |_, _| Ok(ok("")),
            |_| Ok(failed(22, "404")),
            |vm| provision(vm, &tools, cache.path()),
        );
        assert!(
            matches!(&result, Err(MirrorError::Download { stderr, .. }) if stderr == "404"),
            "{result:?}"
        );
        assert_eq!(fs::read_dir(cache.path().join("main")).unwrap().count(), 0);
    }

    #[test]
    fn a_cache_that_cannot_be_written_is_named() {
        let dir = rakitra_testkit::private_dir().unwrap();
        let file = dir.path().join("file");
        fs::write(&file, "").unwrap();
        let (_dir, tools) = fake_tools();
        let (result, _) = with_vm(|_, _| Ok(ok("")), |vm| provision(vm, &tools, &file));
        assert!(matches!(result, Err(MirrorError::Cache { .. })));
    }

    #[test]
    fn a_download_that_leaves_no_file_is_an_error() {
        let cache = rakitra_testkit::private_dir().unwrap();
        let (_dir, tools) = fake_tools();
        let (result, _) = with_vm_host(
            |_, _| Ok(ok("")),
            |_| Ok(ok("")),
            |vm| provision(vm, &tools, cache.path()),
        );
        assert!(matches!(result, Err(MirrorError::Cache { .. })));
    }

    #[test]
    fn the_packages_and_release_are_the_installers_and_the_images() {
        let script = include_str!("../../../packaging/install-files.sh");
        let added = format!("apk add --no-cache {}", PACKAGES.join(" "));
        assert!(script.contains(&added), "{added}");
        let image = IMAGES.iter().find(|i| i.name == "alpine-3.25").unwrap();
        assert!(image.url.starts_with(&format!("{URL}/")));
    }
}
