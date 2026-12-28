//! A local apt mirror inside the guest, so that the containers scenario can
//! install Podman while the VM stays without a network (ADR 0006).
//!
//! The host downloads the distribution's signed indexes, the guest's `apt`
//! works out which packages [`PACKAGES`] needs, and the host fetches exactly
//! those. `apt` in the guest checks the index signatures with the keyring of
//! the pinned image and every package against its index, so nothing here is
//! trusted for more than carrying bytes.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use thiserror::Error;

use crate::exec::Cmd;
use crate::guest::{Vm, VmError};
use crate::tools::Tools;

/// What a server needs to run container apps.
pub const PACKAGES: [&str; 4] = ["podman", "uidmap", "slirp4netns", "catatonit"];

/// Where the mirror is in the guest. Not under `/root`: apt's download user
/// must read it.
const GUEST: &str = "/var/lib/rakitra-mirror";

/// The components hold a `Packages` index of tens of megabytes at most.
const MAX_BYTES: &str = "67108864";

const DOWNLOAD_TIMEOUT: Duration = Duration::from_mins(5);

/// How long `apt-get` may take in the guest.
const APT_TIMEOUT: Duration = Duration::from_mins(15);

/// One archive of a distribution.
#[derive(Debug)]
struct Archive {
    /// Its directory in the mirror.
    dir: &'static str,
    url: &'static str,
    suites: &'static [&'static str],
    components: &'static [&'static str],
}

/// Where the packages of one image come from.
#[derive(Debug)]
struct Distro {
    image: &'static str,
    /// The keyring of the image that signs the indexes.
    keyring: &'static str,
    archives: &'static [Archive],
}

const DEBIAN_KEYRING: &str = "/usr/share/keyrings/debian-archive-keyring.gpg";
const UBUNTU_KEYRING: &str = "/usr/share/keyrings/ubuntu-archive-keyring.gpg";

const fn debian(dir: &'static str, url: &'static str, suites: &'static [&'static str]) -> Archive {
    Archive {
        dir,
        url,
        suites,
        components: &["main"],
    }
}

const fn ubuntu(suites: &'static [&'static str]) -> Archive {
    Archive {
        dir: "ubuntu",
        url: "https://archive.ubuntu.com/ubuntu",
        suites,
        components: &["main", "universe"],
    }
}

const DISTROS: &[Distro] = &[
    Distro {
        image: "debian-12",
        keyring: DEBIAN_KEYRING,
        archives: &[
            debian(
                "debian",
                "https://deb.debian.org/debian",
                &["bookworm", "bookworm-updates"],
            ),
            debian(
                "security",
                "https://security.debian.org/debian-security",
                &["bookworm-security"],
            ),
        ],
    },
    Distro {
        image: "debian-13",
        keyring: DEBIAN_KEYRING,
        archives: &[
            debian(
                "debian",
                "https://deb.debian.org/debian",
                &["trixie", "trixie-updates"],
            ),
            debian(
                "security",
                "https://security.debian.org/debian-security",
                &["trixie-security"],
            ),
        ],
    },
    Distro {
        image: "ubuntu-22.04",
        keyring: UBUNTU_KEYRING,
        archives: &[ubuntu(&["jammy", "jammy-updates", "jammy-security"])],
    },
    Distro {
        image: "ubuntu-24.04",
        keyring: UBUNTU_KEYRING,
        archives: &[ubuntu(&["noble", "noble-updates", "noble-security"])],
    },
];

/// Why the mirror could not be made or used.
#[derive(Debug, Error)]
pub enum AptError {
    /// The VM or a host program could not be used.
    #[error(transparent)]
    Vm(#[from] VmError),
    /// No archive is known for the image.
    #[error("no package archive is known for the image {0}")]
    Image(String),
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
    #[error("apt listed {line:?}, which is not a package of the mirror")]
    Listing {
        /// What it printed.
        line: String,
    },
}

/// `text` with its `%XX` escapes decoded; `None` for a broken one.
fn decode(text: &str) -> Option<String> {
    let mut parts = text.split('%');
    let mut decoded = parts.next()?.to_owned();
    for part in parts {
        let code = part.get(..2)?;
        decoded.push(char::from(u8::from_str_radix(code, 16).ok()?));
        decoded.push_str(part.get(2..)?);
    }
    Some(decoded)
}

/// The archive and pool path in a line of `apt-get --print-uris`. The guest
/// chooses both, so they become a host path and a URL only when plain.
fn package(distro: &'static Distro, line: &str) -> Option<(&'static Archive, String)> {
    let uri = line.strip_prefix("'file:")?.split_once('\'')?.0;
    let path = decode(uri)?;
    // apt may write `file:/x` or `file:///x`.
    let rest = path.trim_start_matches('/');
    let rest = rest
        .strip_prefix(GUEST.trim_start_matches('/'))?
        .strip_prefix('/')?;
    let (dir, file) = rest.split_once('/')?;
    let archive = distro.archives.iter().find(|a| a.dir == dir)?;
    let plain = file.starts_with("pool/")
        && file.strip_suffix(".deb").is_some()
        && !file.contains("..")
        && file
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._+-~/".contains(&b));
    plain.then(|| (archive, file.to_owned()))
}

/// Fetches `url` to `path`; a partial file is never left at `path`.
fn download(vm: &mut Vm<'_>, curl: &Path, url: &str, path: &Path) -> Result<(), AptError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|source| AptError::Cache {
            path: parent.to_owned(),
            source,
        })?;
    }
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
        return Err(AptError::Download {
            url: url.to_owned(),
            stderr: output.stderr_text().trim().to_owned(),
        });
    }
    fs::rename(&part, path).map_err(|source| AptError::Cache {
        path: path.to_owned(),
        source,
    })
}

/// Sends `local` to `relative` in the guest's mirror.
fn send(vm: &mut Vm<'_>, local: &Path, relative: &str) -> Result<(), AptError> {
    let remote = format!("{GUEST}/{relative}");
    if let Some((dir, _)) = remote.rsplit_once('/') {
        vm.check(&["mkdir", "-p", dir])?;
    }
    vm.upload(local, &remote)?;
    Ok(())
}

/// `apt-get` with the mirror as its only source.
fn apt_get<'a>(sources: &'a str, args: &[&'a str]) -> Vec<&'a str> {
    let mut line = vec![
        "apt-get",
        "-o",
        sources,
        "-o",
        "Dir::Etc::sourceparts=-",
        "-o",
        "DPkg::Lock::Timeout=120",
        "-o",
        "APT::Update::Error-Mode=any",
        // The mirror holds no translations, and a missing one fails `update`.
        "-o",
        "Acquire::Languages=none",
        // Nor command-not-found's lists, which Ubuntu asks for.
        "-o",
        "Acquire::IndexTargets::deb::CNF::DefaultEnabled=false",
        // Nor AppStream's metadata.
        "-o",
        "Acquire::IndexTargets::deb::DEP-11::DefaultEnabled=false",
    ];
    line.extend_from_slice(args);
    line
}

/// Installs `packages` in the guest from the archives of `image`. Packages
/// are kept in `cache`; the indexes are fetched every time. Returns how many
/// packages were sent.
///
/// # Errors
///
/// [`AptError`] for the first step that did not work.
pub fn install(
    vm: &mut Vm<'_>,
    tools: &Tools,
    image: &str,
    cache: &Path,
    packages: &[&str],
) -> Result<usize, AptError> {
    let distro = DISTROS
        .iter()
        .find(|distro| distro.image == image)
        .ok_or_else(|| AptError::Image(image.to_owned()))?;
    let curl = tools.find("curl").map_err(VmError::from)?;
    let mut sources = String::new();
    for archive in distro.archives {
        for suite in archive.suites {
            let mut files = vec![format!("dists/{suite}/InRelease")];
            files.extend(
                archive
                    .components
                    .iter()
                    .map(|c| format!("dists/{suite}/{c}/binary-amd64/Packages.xz")),
            );
            for file in files {
                let relative = format!("{}/{file}", archive.dir);
                let local = cache.join(&relative);
                download(vm, &curl, &format!("{}/{file}", archive.url), &local)?;
                send(vm, &local, &relative)?;
            }
            let components = archive.components.join(" ");
            sources.push_str(
                &[
                    "deb [signed-by=",
                    distro.keyring,
                    "] file:",
                    GUEST,
                    "/",
                    archive.dir,
                    " ",
                    suite,
                    " ",
                    &components,
                    "\n",
                ]
                .concat(),
            );
        }
    }
    let list = format!("{GUEST}/sources.list");
    vm.check(&["sh", "-c", &format!("printf '%s' '{sources}' > {list}")])?;
    let only = format!("Dir::Etc::sourcelist={list}");
    vm.check_within(&apt_get(&only, &["update"]), APT_TIMEOUT)?;

    let mut plan = apt_get(&only, &["install", "-y", "-qq", "--print-uris"]);
    plan.extend(packages);
    let listing = vm.check_within(&plan, APT_TIMEOUT)?;
    let mut sent = 0_usize;
    for line in listing.lines().filter(|line| line.starts_with('\'')) {
        let Some((archive, file)) = package(distro, line) else {
            return Err(AptError::Listing {
                line: line.to_owned(),
            });
        };
        let relative = format!("{}/{file}", archive.dir);
        let local = cache.join(&relative);
        if !local.is_file() {
            download(vm, &curl, &format!("{}/{file}", archive.url), &local)?;
        }
        send(vm, &local, &relative)?;
        sent = sent.saturating_add(1);
    }

    let mut add = vec!["env", "DEBIAN_FRONTEND=noninteractive"];
    add.extend(apt_get(&only, &["install", "-y", "-qq"]));
    add.extend(packages);
    vm.check_within(&add, APT_TIMEOUT)?;
    Ok(sent)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    use crate::fake::{failed, fake_tools, ok, with_vm, with_vm_host};
    use crate::image::IMAGES;
    use crate::image::Init;

    const LINE: &str = "'file:/var/lib/rakitra-mirror/debian/pool/main/p/podman/podman_4.3%2bds1_amd64.deb' \
                        podman_4.3.1_amd64.deb 100 SHA256:00";

    fn debian_12() -> &'static Distro {
        DISTROS.iter().find(|d| d.image == "debian-12").unwrap()
    }

    #[test]
    fn every_systemd_image_has_archives() {
        for image in IMAGES.iter().filter(|image| image.init == Init::Systemd) {
            assert!(
                DISTROS.iter().any(|d| d.image == image.name),
                "{}",
                image.name
            );
        }
    }

    #[test]
    fn a_listed_package_becomes_an_archive_and_a_pool_path() {
        let (archive, file) = package(debian_12(), LINE).unwrap();
        assert_eq!(archive.dir, "debian");
        assert_eq!(file, "pool/main/p/podman/podman_4.3+ds1_amd64.deb");
    }

    #[test]
    fn a_line_that_could_leave_the_mirror_is_refused() {
        for line in [
            "'file:/var/lib/rakitra-mirror/debian/pool/../../etc/x.deb' x 1",
            "'file:/var/lib/rakitra-mirror/debian/pool/%2e%2e/x.deb' x 1",
            "'file:/var/lib/rakitra-mirror/other/pool/x.deb' x 1",
            "'file:/var/lib/rakitra-mirror/debian/dists/x.deb' x 1",
            "'file:/etc/debian/pool/x.deb' x 1",
            "'file:/var/lib/rakitra-mirror/debian/pool/x;y.deb' x 1",
            "'file:/var/lib/rakitra-mirror/debian/pool/x%2' x 1",
            "'https://example.org/pool/x.deb' x 1",
            "",
        ] {
            assert!(package(debian_12(), line).is_none(), "{line}");
        }
    }

    #[test]
    fn the_mirror_carries_what_apt_asks_for() {
        let cache = rakitra_testkit::private_dir().unwrap();
        let (_dir, tools) = fake_tools();
        let (result, lines) = with_vm(
            |line, _| {
                Ok(if line.contains("'--print-uris'") {
                    ok(&format!("{LINE}\n"))
                } else {
                    ok("")
                })
            },
            |vm| install(vm, &tools, "debian-12", cache.path(), &PACKAGES),
        );
        assert_eq!(result.unwrap(), 1);
        assert!(
            cache
                .path()
                .join("debian/pool/main/p/podman/podman_4.3+ds1_amd64.deb")
                .is_file()
        );
        assert!(
            cache
                .path()
                .join("security/dists/bookworm-security/InRelease")
                .is_file()
        );
        assert!(
            lines
                .iter()
                .any(|l| l.contains("signed-by=/usr/share/keyrings/debian-archive-keyring.gpg"))
        );
        assert!(
            lines
                .iter()
                .any(|l| l.ends_with("'podman' 'uidmap' 'slirp4netns' 'catatonit'")),
            "{lines:?}"
        );
        for unmirrored in ["CNF", "DEP-11"] {
            let off = format!("IndexTargets::deb::{unmirrored}::DefaultEnabled=false");
            assert!(lines.iter().any(|line| line.contains(&off)), "{lines:?}");
        }
    }

    #[test]
    fn an_unknown_image_has_no_archive() {
        let cache = rakitra_testkit::private_dir().unwrap();
        let (_dir, tools) = fake_tools();
        let (result, _) = with_vm(
            |_, _| Ok(ok("")),
            |vm| install(vm, &tools, "alpine-3.25", cache.path(), &PACKAGES),
        );
        assert!(matches!(result, Err(AptError::Image(_))));
    }

    #[test]
    fn a_failed_download_leaves_nothing_behind() {
        let cache = rakitra_testkit::private_dir().unwrap();
        let (_dir, tools) = fake_tools();
        let (result, _) = with_vm_host(
            |_, _| Ok(ok("")),
            |_| Ok(failed(22, "404")),
            |vm| install(vm, &tools, "debian-12", cache.path(), &PACKAGES),
        );
        assert!(matches!(result, Err(AptError::Download { .. })));
    }

    #[test]
    fn a_broken_escape_or_another_archive_is_no_package() {
        for line in [
            "'file:/var/lib/rakitra-mirror/debian/pool/x%.deb' x 1",
            "'file:/var/lib/rakitra-mirror/debian/pool/x%zz.deb' x 1",
            "'file:/var/lib/rakitra-mirror/other/pool/x.deb' x 1",
            "'file:/var/lib/rakitra-mirror/debian/x.deb' x 1",
            "'file:/var/lib/rakitra-mirror/debian/pool/x.txt' x 1",
            "'file:/var/lib/rakitra-mirror/debian/pool/../x.deb' x 1",
            "'file:/var/lib/rakitra-mirror/debian' x 1",
            "'file:/var/lib/rakitra-mirrorx/debian/pool/x.deb' x 1",
            "'file:/var/lib/rakitra-mirror/debian/pool/x.deb",
        ] {
            assert!(package(debian_12(), line).is_none(), "{line}");
        }
    }

    #[test]
    fn a_cache_that_cannot_be_written_stops_the_install() {
        let cache = rakitra_testkit::private_dir().unwrap();
        let blocked = cache.path().join("blocked");
        std::fs::write(&blocked, "").unwrap();
        let (_dir, tools) = fake_tools();
        let (result, _) = with_vm(
            |_, _| Ok(ok("")),
            |vm| install(vm, &tools, "debian-12", &blocked, &PACKAGES),
        );
        assert!(matches!(result, Err(AptError::Cache { .. })), "{result:?}");
    }

    #[test]
    fn a_vm_that_stops_working_at_any_step_fails_the_install() {
        for broken in 0.. {
            let cache = rakitra_testkit::private_dir().unwrap();
            let (_dir, tools) = fake_tools();
            let (result, lines) = with_vm(
                move |line, index| {
                    if index == broken {
                        return Err(crate::fake::unrunnable());
                    }
                    Ok(if line.contains("'--print-uris'") {
                        ok(&format!("{LINE}\n"))
                    } else {
                        ok("")
                    })
                },
                |vm| install(vm, &tools, "debian-12", cache.path(), &PACKAGES),
            );
            if lines.len() <= broken {
                break;
            }
            assert!(result.is_err(), "step {broken}: {}", lines[broken]);
        }
    }

    #[test]
    fn a_listing_that_is_not_of_the_mirror_stops_the_install() {
        let cache = rakitra_testkit::private_dir().unwrap();
        let (_dir, tools) = fake_tools();
        let (result, _) = with_vm(
            |line, _| {
                Ok(if line.contains("'--print-uris'") {
                    ok("note\n'file:/etc/passwd' x 1\n")
                } else {
                    ok("")
                })
            },
            |vm| install(vm, &tools, "debian-12", cache.path(), &PACKAGES),
        );
        assert!(
            matches!(result, Err(AptError::Listing { .. })),
            "{result:?}"
        );
    }

    #[test]
    fn a_package_already_cached_is_not_downloaded_again() {
        let cache = rakitra_testkit::private_dir().unwrap();
        let (_dir, tools) = fake_tools();
        for _ in 0..2 {
            let (result, _) = with_vm(
                |line, _| {
                    Ok(if line.contains("'--print-uris'") {
                        ok(&format!("{LINE}\n"))
                    } else {
                        ok("")
                    })
                },
                |vm| install(vm, &tools, "debian-12", cache.path(), &PACKAGES),
            );
            assert_eq!(result.unwrap(), 1);
        }
    }
}
