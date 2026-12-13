//! The toolchains a build may use, pinned with their checksums (ADR 0012).
//!
//! The list is part of the binary: a toolchain is trusted because its
//! SHA-256 was written here and reviewed, not because the download came over
//! TLS. Adding a version means releasing Rakitra. Each archive was checked
//! against the upstream checksum file when it was pinned: `SHASUMS256.txt`
//! for Node, `https://go.dev/dl/?mode=json` for Go.

use std::fmt;

use rakitra_core::ReleasePath;

use crate::node_range::NodeRange;

/// A release version: `major.minor.patch`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Version {
    major: u32,
    minor: u32,
    patch: u32,
}

impl Version {
    /// The version `major.minor.patch`.
    #[must_use]
    pub const fn new(major: u32, minor: u32, patch: u32) -> Self {
        Self {
            major,
            minor,
            patch,
        }
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// Which toolchain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ToolchainKind {
    /// Node.js, with the npm it ships.
    Node,
    /// Go.
    Go,
}

impl ToolchainKind {
    /// Its name in directory names, such as `node`.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Node => "node",
            Self::Go => "go",
        }
    }
}

/// A CPU architecture Rakitra runs on (docs/09-platform-support.md).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Arch {
    /// `x86_64`.
    X86_64,
    /// aarch64.
    Aarch64,
}

impl Arch {
    /// The architecture named by Rust's `target_arch`, if Rakitra runs on it.
    #[must_use]
    pub fn from_target(arch: &str) -> Option<Self> {
        match arch {
            "x86_64" => Some(Self::X86_64),
            "aarch64" => Some(Self::Aarch64),
            _ => None,
        }
    }

    /// The architecture this binary was built for.
    #[must_use]
    pub fn current() -> Option<Self> {
        Self::from_target(std::env::consts::ARCH)
    }
}

/// One pinned toolchain version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Toolchain(&'static Pin);

impl Toolchain {
    /// Which toolchain it is.
    #[must_use]
    pub const fn kind(self) -> ToolchainKind {
        self.0.kind
    }

    /// Its version.
    #[must_use]
    pub const fn version(self) -> Version {
        self.0.version
    }

    /// The name of its directory under the toolchains directory, such as
    /// `node@24.24.0`.
    #[must_use]
    pub fn dir_name(self) -> String {
        format!("{}@{}", self.kind().name(), self.version())
    }

    /// A file inside it, as a path under the toolchains directory, such as
    /// `node@24.24.0/bin/node`.
    pub(crate) fn file(self, inside: &str) -> ReleasePath {
        crate::fixed(&format!("{}/{inside}", self.dir_name()))
    }

    /// Where to download it for `arch`, and the archive's SHA-256.
    #[must_use]
    pub const fn artifact(self, arch: Arch) -> Artifact {
        match arch {
            Arch::X86_64 => self.0.x86_64,
            Arch::Aarch64 => self.0.aarch64,
        }
    }

    /// The newest pinned Node release in `range` (from `engines.node`), or
    /// the newest of all when there is no range, it matches none, or it
    /// cannot be read (ADR 0012).
    #[must_use]
    pub fn node(range: Option<&str>) -> Self {
        let range = range.and_then(NodeRange::parse);
        // NODE is sorted oldest first (a test checks it).
        let picked =
            range.and_then(|range| NODE.iter().rev().find(|pin| range.matches(pin.version)));
        let [.., newest] = &NODE;
        Self(picked.unwrap_or(newest))
    }

    /// The newest pinned Node release in `range`, written for Rakitra in
    /// `rakitra.toml`: `None` when it cannot be read or matches none, so
    /// that a mistake there shows instead of picking another version
    /// (ADR 0013). npm reads an empty range, or an empty alternative
    /// between `||`, as "any version"; here that is refused, since it is
    /// more likely a slip than a wish for the newest.
    #[must_use]
    pub fn node_in(range: &str) -> Option<Self> {
        if range.split("||").any(|part| part.trim().is_empty()) {
            return None;
        }
        let range = NodeRange::parse(range)?;
        NODE.iter()
            .rev()
            .find(|pin| range.matches(pin.version))
            .map(Self)
    }

    /// The pinned Node versions, oldest first.
    pub fn node_versions() -> impl Iterator<Item = Version> {
        NODE.iter().map(|pin| pin.version)
    }

    /// The newest pinned Go release. Go keeps its compatibility promise, so
    /// the newest builds any module that asks for an older one.
    #[must_use]
    pub const fn go() -> Self {
        let [.., newest] = &GO;
        Self(newest)
    }
}

/// Where a toolchain archive comes from and what it must hash to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Artifact {
    /// The `https://` URL of the `.tar.gz`.
    pub url: &'static str,
    /// The archive's SHA-256, in lowercase hex.
    pub sha256: &'static str,
    /// The leading directories inside the archive, such as `go/`, which
    /// extraction drops.
    pub strip: usize,
}

/// One pinned version and its archives.
#[derive(Debug, PartialEq, Eq, Hash)]
struct Pin {
    kind: ToolchainKind,
    version: Version,
    x86_64: Artifact,
    aarch64: Artifact,
}

/// The pinned Node LTS lines, oldest first, pinned 2026-12-13 like Go
/// below.
const NODE: [Pin; 3] = [
    Pin {
        kind: ToolchainKind::Node,
        version: Version::new(22, 24, 0),
        x86_64: Artifact {
            url: "https://nodejs.org/dist/v22.24.0/node-v22.24.0-linux-x64.tar.gz",
            sha256: "041b90ba23e6cdf953295aa9eb437e4eba1e161eb492d52b63c1860ae428a463",
            strip: 1,
        },
        aarch64: Artifact {
            url: "https://nodejs.org/dist/v22.24.0/node-v22.24.0-linux-arm64.tar.gz",
            sha256: "c43161714546e5d65752727747aa2cec49248b03429bc26d406a8c1b097cee85",
            strip: 1,
        },
    },
    Pin {
        kind: ToolchainKind::Node,
        version: Version::new(24, 24, 0),
        x86_64: Artifact {
            url: "https://nodejs.org/dist/v24.24.0/node-v24.24.0-linux-x64.tar.gz",
            sha256: "dde10a3a9dc4b3a942ecd0aef322dd9ed3ad869eebe7988cfba8101efd6ea937",
            strip: 1,
        },
        aarch64: Artifact {
            url: "https://nodejs.org/dist/v24.24.0/node-v24.24.0-linux-arm64.tar.gz",
            sha256: "b6f6681e3560e4d61ffbcd6686e25640624276f4b6b28015647bbeee0fb9a5a8",
            strip: 1,
        },
    },
    Pin {
        kind: ToolchainKind::Node,
        version: Version::new(26, 15, 0),
        x86_64: Artifact {
            url: "https://nodejs.org/dist/v26.15.0/node-v26.15.0-linux-x64.tar.gz",
            sha256: "a531f5c08156828506cb0db029ef0ed4c4411482a2961763bcb1408ff2dbc0c0",
            strip: 1,
        },
        aarch64: Artifact {
            url: "https://nodejs.org/dist/v26.15.0/node-v26.15.0-linux-arm64.tar.gz",
            sha256: "7fee839b2ac4e5f1ed4cf56c2e484b317e9ca8e06b7829fa10ba465a98251e67",
            strip: 1,
        },
    },
];

/// The pinned Go releases, oldest first.
const GO: [Pin; 2] = [
    Pin {
        kind: ToolchainKind::Go,
        version: Version::new(1, 26, 12),
        x86_64: Artifact {
            url: "https://dl.google.com/go/go1.26.12.linux-amd64.tar.gz",
            sha256: "625e6b3f7170876645a980a9c5813c1bba8b3182ba2d06f002b8dcbb599b9f1f",
            strip: 1,
        },
        aarch64: Artifact {
            url: "https://dl.google.com/go/go1.26.12.linux-arm64.tar.gz",
            sha256: "f9d17b1a3568a74cf5ff519f43de64dd6b90460fb0fc875324b3df8aba991428",
            strip: 1,
        },
    },
    Pin {
        kind: ToolchainKind::Go,
        version: Version::new(1, 27, 5),
        x86_64: Artifact {
            url: "https://dl.google.com/go/go1.27.5.linux-amd64.tar.gz",
            sha256: "174b28eaedab04ef98bf14ee72d24122d14f66fcde618c76028b61d9f88fff91",
            strip: 1,
        },
        aarch64: Artifact {
            url: "https://dl.google.com/go/go1.27.5.linux-arm64.tar.gz",
            sha256: "6646f0fca41f88090aef3ebbfc2b93a80b33c329f16f8a140302809eea0ebbdb",
            strip: 1,
        },
    },
];

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn every_pin_names_its_own_version_over_https_with_a_sha256() {
        for pin in NODE.iter().chain(&GO) {
            let version = pin.version.to_string();
            let short = version.trim_end_matches(".0");
            for (artifact, arch) in [(pin.x86_64, "x64"), (pin.aarch64, "arm64")] {
                assert!(artifact.url.starts_with("https://"), "{}", artifact.url);
                assert!(artifact.url.ends_with(".tar.gz"), "{}", artifact.url);
                assert!(
                    artifact.url.contains(&version) || artifact.url.contains(short),
                    "{} does not name {version}",
                    artifact.url
                );
                let arch_name = if pin.kind == ToolchainKind::Go && arch == "x64" {
                    "amd64"
                } else {
                    arch
                };
                assert!(artifact.url.contains(&format!("linux-{arch_name}.tar.gz")));
                assert_eq!(artifact.sha256.len(), 64);
                assert!(
                    artifact
                        .sha256
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                );
                assert_eq!(artifact.strip, 1);
            }
            assert_ne!(pin.x86_64.sha256, pin.aarch64.sha256);
        }
    }

    #[test]
    fn node_follows_engines_and_falls_back_to_the_newest() {
        let picked = |range| Toolchain::node(range).version().to_string();
        assert_eq!(picked(None), "26.15.0");
        assert_eq!(picked(Some("^22")), "22.24.0");
        assert_eq!(picked(Some(">=20 <25")), "24.24.0");
        assert_eq!(picked(Some("22.x || 24.x")), "24.24.0");
        // Matches nothing pinned, or cannot be read: the newest.
        assert_eq!(picked(Some("^18")), "26.15.0");
        assert_eq!(picked(Some("latest")), "26.15.0");
        assert_eq!(Toolchain::node(None).kind(), ToolchainKind::Node);
    }

    #[test]
    fn go_is_the_newest_pinned() {
        let go = Toolchain::go();
        assert_eq!(go.kind(), ToolchainKind::Go);
        assert_eq!(go.dir_name(), "go@1.27.5");
        assert_eq!(go.file("bin/go").as_str(), "go@1.27.5/bin/go");
    }

    #[test]
    fn artifacts_follow_the_architecture() {
        let node = Toolchain::node(Some("24"));
        assert!(
            node.artifact(Arch::X86_64)
                .url
                .ends_with("linux-x64.tar.gz")
        );
        assert!(
            node.artifact(Arch::Aarch64)
                .url
                .ends_with("linux-arm64.tar.gz")
        );
        assert_eq!(Arch::from_target("x86_64"), Some(Arch::X86_64));
        assert_eq!(Arch::from_target("aarch64"), Some(Arch::Aarch64));
        assert_eq!(Arch::from_target("riscv64"), None);
        assert_eq!(Arch::current(), Arch::from_target(std::env::consts::ARCH));
    }

    #[test]
    fn each_list_is_of_its_kind_and_sorted_oldest_first() {
        for (list, kind) in [
            (&NODE[..], ToolchainKind::Node),
            (&GO[..], ToolchainKind::Go),
        ] {
            assert!(list.iter().all(|pin| pin.kind == kind));
            assert!(
                list.windows(2)
                    .all(|pair| pair[0].version < pair[1].version)
            );
        }
    }

    #[test]
    fn versions_order_by_number_not_text() {
        assert!(Version::new(1, 27, 5) > Version::new(1, 9, 99));
        assert_eq!(Version::new(22, 24, 0).to_string(), "22.24.0");
        assert_eq!(ToolchainKind::Go.name(), "go");
    }
}
