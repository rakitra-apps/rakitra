//! The native services of a server (ADR 0053): what the init system runs,
//! besides the apps of Rakitra.

use serde::{Deserialize, Serialize};

/// The longest name of a service.
pub const MAX_SERVICE_UNIT: usize = 128;

/// The name of a service of the init system, with or without `.service`:
/// letters, digits, `_`, `.`, `-`, `@` and `:`, starting with a letter or
/// digit, so it is never read as an option or a path.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct UnitName(String);

/// A text that is not the name of a service.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error(
    "a service name is 1 to {MAX_SERVICE_UNIT} letters, digits, `_`, `.`, `-`, \
     `@` or `:`, and starts with a letter or digit"
)]
pub struct BadUnitName;

impl UnitName {
    /// The name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for UnitName {
    type Error = BadUnitName;

    fn try_from(name: String) -> Result<Self, Self::Error> {
        let fits = name.len() <= MAX_SERVICE_UNIT
            && name.starts_with(|first: char| first.is_ascii_alphanumeric())
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-' | '@' | ':'));
        if fits {
            Ok(Self(name))
        } else {
            Err(BadUnitName)
        }
    }
}

impl std::str::FromStr for UnitName {
    type Err = BadUnitName;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        Self::try_from(name.to_owned())
    }
}

impl From<UnitName> for String {
    fn from(name: UnitName) -> Self {
        name.0
    }
}

impl std::fmt::Display for UnitName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// What is done to a service.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnitAction {
    /// Start it now.
    Start,
    /// Stop it now.
    Stop,
    /// Stop and start it.
    Restart,
    /// Start it at boot.
    Enable,
    /// Do not start it at boot.
    Disable,
}

/// One service of a server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnitInfo {
    /// Its name, without `.service`.
    pub name: String,
    /// Its state, such as `active`, `inactive` or `failed`.
    pub state: String,
    /// Whether it starts at boot, as the init system words it, such as
    /// `enabled`, `disabled` or `static`.
    pub boot: String,
    /// Whether Rakitra refuses to stop or disable it.
    pub protected: bool,
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_never_an_option_or_a_path() {
        for good in ["nginx", "getty@tty1", "a.service", "x:y-z_1"] {
            assert!(good.parse::<UnitName>().is_ok(), "{good}");
        }
        let long = "a".repeat(MAX_SERVICE_UNIT + 1);
        for bad in ["", "-x", "../x", "a/b", "a b", "a\\x2d", "é", long.as_str()] {
            assert_eq!(bad.parse::<UnitName>(), Err(BadUnitName), "{bad}");
        }
    }
}
