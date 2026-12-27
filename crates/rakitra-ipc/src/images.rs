//! What names an image of an engine and a registry it is pulled from or
//! pushed to (ADR 0050).

use std::fmt;

use rakitra_core::ImageRef;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use zeroize::Zeroizing;

/// The most bytes of a user name of a registry.
const MAX_USER: usize = 256;

/// The most bytes of a password or token of a registry.
const MAX_PASSWORD: usize = 4 * 1024;

/// The shortest and longest ID of an image, in hexadecimal digits.
const ID_DIGITS: std::ops::RangeInclusive<usize> = 12..=64;

/// Why a text is not what was asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum BadImageText {
    /// Neither a full reference nor an ID.
    #[error("an image is a reference like docker.io/library/nginx:1.27, or an ID")]
    Image,
    /// No registry host.
    #[error("a registry is a host like docker.io or registry.example.com:5000")]
    Registry,
    /// No user name.
    #[error("a user name is 1 to {MAX_USER} characters without `:`")]
    User,
    /// No password.
    #[error("a password is 1 to {MAX_PASSWORD} characters on one line")]
    Password,
}

/// An image already on the server: its full reference, or its ID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ImageSelector(String);

impl ImageSelector {
    /// The text, which never starts with `-`.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for ImageSelector {
    type Error = BadImageText;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        let digits = text.strip_prefix("sha256:").unwrap_or(&text);
        let is_id = ID_DIGITS.contains(&digits.len())
            && digits.bytes().all(|byte| byte.is_ascii_hexdigit());
        if is_id || text.parse::<ImageRef>().is_ok() {
            Ok(Self(text))
        } else {
            Err(BadImageText::Image)
        }
    }
}

impl From<ImageSelector> for String {
    fn from(image: ImageSelector) -> Self {
        image.0
    }
}

/// The host of a registry, with its port when it has one.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct RegistryHost(String);

impl RegistryHost {
    /// The host.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for RegistryHost {
    type Error = BadImageText;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        // The same rules as the registry part of an image reference.
        if !text.contains('/') && format!("{text}/image").parse::<ImageRef>().is_ok() {
            Ok(Self(text))
        } else {
            Err(BadImageText::Registry)
        }
    }
}

impl From<RegistryHost> for String {
    fn from(host: RegistryHost) -> Self {
        host.0
    }
}

/// The user name of a registry. It has no `:`, which separates it from the
/// password where it is kept.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct RegistryUser(String);

impl RegistryUser {
    /// The name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for RegistryUser {
    type Error = BadImageText;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        let fits = !text.is_empty()
            && text.len() <= MAX_USER
            && !text.chars().any(|c| c == ':' || c.is_control());
        if fits {
            Ok(Self(text))
        } else {
            Err(BadImageText::User)
        }
    }
}

impl From<RegistryUser> for String {
    fn from(user: RegistryUser) -> Self {
        user.0
    }
}

/// The password or token of a registry: never printed, and cleared when
/// dropped.
#[derive(Clone, PartialEq, Eq)]
pub struct RegistryPassword(Zeroizing<String>);

impl RegistryPassword {
    /// The password. Keep it out of logs, messages and command lines.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for RegistryPassword {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RegistryPassword(..)")
    }
}

impl TryFrom<String> for RegistryPassword {
    type Error = BadImageText;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        let text = Zeroizing::new(text);
        let fits =
            !text.is_empty() && text.len() <= MAX_PASSWORD && !text.chars().any(char::is_control);
        if fits {
            Ok(Self(text))
        } else {
            Err(BadImageText::Password)
        }
    }
}

impl Serialize for RegistryPassword {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for RegistryPassword {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::try_from(String::deserialize(deserializer)?).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    fn image(text: &str) -> bool {
        ImageSelector::try_from(text.to_owned()).is_ok()
    }

    #[test]
    fn an_image_is_a_full_reference_or_an_id() {
        for good in [
            "docker.io/library/nginx:1.27",
            "0123456789ab",
            "sha256:0123456789abcdef",
        ] {
            assert!(image(good), "{good}");
        }
        for bad in ["", "nginx", "-f", "--all", "0123456789a", "sha256:xyz"] {
            assert!(!image(bad), "{bad}");
        }
    }

    #[test]
    fn a_registry_is_a_host_alone() {
        for good in ["docker.io", "registry.example.com:5000", "localhost"] {
            assert!(RegistryHost::try_from(good.to_owned()).is_ok(), "{good}");
        }
        for bad in ["", "-x", "docker.io/library", "a b", "https://docker.io"] {
            assert!(RegistryHost::try_from(bad.to_owned()).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_login_is_one_line_and_never_printed() {
        assert!(RegistryUser::try_from("ana".to_owned()).is_ok());
        for bad in ["", "a:b", "a\nb"] {
            assert!(RegistryUser::try_from(bad.to_owned()).is_err(), "{bad:?}");
        }
        assert!(RegistryPassword::try_from(String::new()).is_err());
        assert!(RegistryPassword::try_from("a\n".to_owned()).is_err());
        assert!(RegistryPassword::try_from("a".repeat(MAX_PASSWORD + 1)).is_err());
        let password = RegistryPassword::try_from("hunter2".to_owned()).unwrap();
        assert_eq!(format!("{password:?}"), "RegistryPassword(..)");
    }
}
