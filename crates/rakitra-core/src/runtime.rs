//! How an app runs: natively, or as a container of an image (ADR 0045).
//!
//! An image reference and a port become arguments of the command the helper
//! composes, so both are parsed here, once.

use std::fmt;
use std::num::NonZeroU16;
use std::str::FromStr;

/// The most bytes an image reference may have.
pub const MAX_IMAGE_REF_LEN: usize = 255;

/// The most characters a tag may have.
const MAX_TAG_LEN: usize = 128;

/// The hex digits of a SHA-256 digest.
const SHA256_HEX_LEN: usize = 64;

/// Why a string is not an image reference. The message never repeats it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error(
    "an image names its registry host and a path in lowercase, then an optional :tag \
     or @sha256 digest, in at most 255 bytes (docker.io/library/nginx:1.27)"
)]
pub struct ParseImageRefError;

/// An image of a registry, such as `docker.io/library/nginx:1.27`.
///
/// The registry host is always written out, so the reference means the same
/// image whatever the server's configuration searches.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct ImageRef(Box<str>);

impl ImageRef {
    /// The reference as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ImageRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for ImageRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("ImageRef").field(&self.0).finish()
    }
}

impl FromStr for ImageRef {
    type Err = ParseImageRefError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        if text.len() <= MAX_IMAGE_REF_LEN && is_image_ref(text) {
            Ok(Self(text.into()))
        } else {
            Err(ParseImageRefError)
        }
    }
}

/// Whether `text` is `host/path[:tag][@sha256:hex]`.
fn is_image_ref(text: &str) -> bool {
    let (name, digest) = match text.split_once('@') {
        Some((name, digest)) => (name, Some(digest)),
        None => (text, None),
    };
    let Some((host, path)) = name.split_once('/') else {
        return false;
    };
    let (path, tag) = match path.split_once(':') {
        Some((path, tag)) => (path, Some(tag)),
        None => (path, None),
    };
    is_registry(host)
        && path.split('/').all(is_path_component)
        && tag.is_none_or(is_tag)
        && digest.is_none_or(is_digest)
}

/// Whether `text` is a registry host, with an optional port. A first part
/// without a dot, a port or the name `localhost` is a path of a default
/// registry, not a host.
fn is_registry(text: &str) -> bool {
    let (host, port) = match text.split_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (text, None),
    };
    let label = |label: &str| {
        !label.is_empty()
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    };
    let port_ok = port.is_none_or(|port| port.parse::<ContainerPort>().is_ok());
    (host.contains('.') || port.is_some() || host == "localhost")
        && host.split('.').all(label)
        && port_ok
}

/// Whether `text` is one part of a repository path.
fn is_path_component(text: &str) -> bool {
    let alnum = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
    let bytes = text.as_bytes();
    bytes.first().copied().is_some_and(alnum)
        && bytes.last().copied().is_some_and(alnum)
        && bytes
            .iter()
            .all(|&byte| alnum(byte) || b"._-".contains(&byte))
        && !text.contains("..")
}

fn is_tag(text: &str) -> bool {
    let word = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_';
    text.len() <= MAX_TAG_LEN
        && text.bytes().next().is_some_and(word)
        && text.bytes().all(|byte| word(byte) || b".-".contains(&byte))
}

fn is_digest(text: &str) -> bool {
    text.strip_prefix("sha256:").is_some_and(|hex| {
        hex.len() == SHA256_HEX_LEN
            && hex
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    })
}

/// Why a value is not a container port. The message never repeats it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a container port is a number from 1 to 65535")]
pub struct ParseContainerPortError;

/// The port a process listens on inside its container. Unlike an
/// [`crate::AppPort`], which is the port on the host's loopback.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ContainerPort(NonZeroU16);

impl ContainerPort {
    /// The port number.
    #[must_use]
    pub fn get(self) -> u16 {
        self.0.get()
    }
}

impl TryFrom<u16> for ContainerPort {
    type Error = ParseContainerPortError;

    fn try_from(port: u16) -> Result<Self, Self::Error> {
        NonZeroU16::new(port)
            .map(Self)
            .ok_or(ParseContainerPortError)
    }
}

impl FromStr for ContainerPort {
    type Err = ParseContainerPortError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        crate::text::decimal(text)
            .ok()
            .and_then(|port| u16::try_from(port).ok())
            .and_then(NonZeroU16::new)
            .map(Self)
            .ok_or(ParseContainerPortError)
    }
}

impl fmt::Display for ContainerPort {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// What runs the container of an app.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ContainerEngine {
    /// Rootless Podman, as the app's own user.
    Podman,
    /// The Docker daemon, driven by the helper.
    Docker,
}

/// Why a string is not the name of an app runtime.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a runtime is native, podman or docker")]
pub struct ParseContainerEngineError;

impl ContainerEngine {
    /// The name it is stored and shown under.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Podman => "podman",
            Self::Docker => "docker",
        }
    }
}

impl FromStr for ContainerEngine {
    type Err = ParseContainerEngineError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text {
            "podman" => Ok(Self::Podman),
            "docker" => Ok(Self::Docker),
            _ => Err(ParseContainerEngineError),
        }
    }
}

/// The container of an app.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Container {
    /// What runs it.
    pub engine: ContainerEngine,
    /// The image it runs.
    pub image: ImageRef,
    /// The port its process listens on.
    pub port: ContainerPort,
}

/// How an app runs. It is chosen when the app is created.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub enum AppRuntime {
    /// A systemd service on the host, built from the app's source.
    #[default]
    Native,
    /// A container of an image.
    Container(Container),
}

impl AppRuntime {
    /// The name it is stored and shown under.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::Native => "native",
            Self::Container(container) => container.engine.as_str(),
        }
    }

    /// The container, when the app runs in one.
    #[must_use]
    pub fn container(&self) -> Option<&Container> {
        match self {
            Self::Native => None,
            Self::Container(container) => Some(container),
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn full_references_are_taken_as_they_are() {
        let digest = "a".repeat(SHA256_HEX_LEN);
        let tag = "v".repeat(MAX_TAG_LEN);
        let longest = format!("a.io/{}", "p".repeat(MAX_IMAGE_REF_LEN - 5));
        for text in [
            "docker.io/library/nginx",
            "docker.io/library/nginx:1.27",
            "ghcr.io/owner/my_app.web-1:latest",
            "localhost/app",
            "registry:5000/app",
            "Registry.Example.com:65535/a/b/c:V1.0-rc_1",
            &format!("quay.io/a/b@sha256:{digest}"),
            &format!("quay.io/a/b:1@sha256:{digest}"),
            &format!("a.io/app:{tag}"),
            &longest,
        ] {
            let image: ImageRef = text.parse().unwrap();
            assert_eq!(image.as_str(), text);
            assert_eq!(image.to_string(), text);
            assert_eq!(format!("{image:?}"), format!("ImageRef({text:?})"));
        }
    }

    #[test]
    fn short_or_unsafe_references_are_refused() {
        let digest = "a".repeat(SHA256_HEX_LEN);
        let too_long = format!("a.io/{}", "p".repeat(MAX_IMAGE_REF_LEN - 4));
        for text in [
            "",
            "nginx",
            "nginx:1.27",
            "library/nginx",
            "docker.io",
            "docker.io/",
            "docker.io//nginx",
            "docker.io/nginx/",
            "docker.io/Nginx",
            "docker.io/../etc",
            "docker.io/a..b",
            "docker.io/-a",
            "docker.io/a-",
            "docker.io/a b",
            "docker.io/a\n--privileged",
            "docker.io/a\0",
            "docker.io/é",
            "-v.io/a",
            "--privileged",
            "/etc/passwd",
            "https://docker.io/a",
            "docker-archive:/tmp/a",
            ".io/a",
            "a..io/a",
            "a-.io/a",
            "a.io:0/a",
            "a.io:65536/a",
            "a.io:/a",
            "a.io/app:",
            "a.io/app:.1",
            "a.io/app:-1",
            "a.io/app:a:b",
            "a.io/app@",
            "a.io/app@sha256:abc",
            "a.io/app@sha512:abc",
            &format!("a.io/app@sha256:{}", digest.to_uppercase()),
            &format!("a.io/app@sha256:{digest}a"),
            &format!("a.io/app:{}", "v".repeat(MAX_TAG_LEN + 1)),
            &too_long,
        ] {
            assert_eq!(
                text.parse::<ImageRef>(),
                Err(ParseImageRefError),
                "{text:?}"
            );
        }
    }

    #[test]
    fn a_container_port_is_any_port_but_zero() {
        for port in [1_u16, 80, 65535] {
            let parsed: ContainerPort = port.to_string().parse().unwrap();
            assert_eq!(parsed.get(), port);
            assert_eq!(parsed.to_string(), port.to_string());
            assert_eq!(ContainerPort::try_from(port), Ok(parsed));
        }
        assert_eq!(ContainerPort::try_from(0), Err(ParseContainerPortError));
        for text in ["", "0", "65536", "-1", "+80", " 80", "80a", "0080"] {
            assert_eq!(
                text.parse::<ContainerPort>(),
                Err(ParseContainerPortError),
                "{text:?}"
            );
        }
    }

    #[test]
    fn a_runtime_is_named_after_what_runs_it() {
        assert_eq!(AppRuntime::default(), AppRuntime::Native);
        assert_eq!(AppRuntime::Native.name(), "native");
        assert_eq!(AppRuntime::Native.container(), None);
        for engine in [ContainerEngine::Podman, ContainerEngine::Docker] {
            assert_eq!(engine.as_str().parse(), Ok(engine));
            let container = Container {
                engine,
                image: "docker.io/library/nginx".parse().unwrap(),
                port: "80".parse().unwrap(),
            };
            let runtime = AppRuntime::Container(container.clone());
            assert_eq!(runtime.name(), engine.as_str());
            assert_eq!(runtime.container(), Some(&container));
        }
        for text in ["", "native", "Podman", "podman "] {
            assert_eq!(
                text.parse::<ContainerEngine>(),
                Err(ParseContainerEngineError),
                "{text:?}"
            );
        }
    }
}
