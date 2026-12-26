//! The loopback port an app listens on.
//!
//! Rakitra gives every app a port from 20000 to 29999 on `127.0.0.1`; only
//! the proxy is reachable from outside (`docs/02-runtime.md`). A port
//! outside that range is never handed to an app, so the type refuses it.

use std::fmt;
use std::str::FromStr;

use crate::text::{DecimalError, decimal};

/// Why a value is not a valid app port.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ParsePortError {
    /// Not a whole number written in plain digits.
    #[error("port is not a whole number")]
    NotANumber,
    /// A number outside 20000 to 29999.
    #[error("port must be between 20000 and 29999")]
    OutOfRange,
}

/// A port from the app range, 20000 to 29999.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AppPort(u16);

impl AppPort {
    /// The lowest port an app gets.
    pub const MIN: Self = Self(20_000);
    /// The highest port an app gets.
    pub const MAX: Self = Self(29_999);

    /// The port number.
    #[must_use]
    pub const fn get(self) -> u16 {
        self.0
    }
}

impl TryFrom<u16> for AppPort {
    type Error = ParsePortError;

    fn try_from(port: u16) -> Result<Self, Self::Error> {
        if (Self::MIN.0..=Self::MAX.0).contains(&port) {
            Ok(Self(port))
        } else {
            Err(ParsePortError::OutOfRange)
        }
    }
}

impl From<AppPort> for u16 {
    fn from(port: AppPort) -> Self {
        port.0
    }
}

impl FromStr for AppPort {
    type Err = ParsePortError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let number = decimal(text).map_err(|error| match error {
            DecimalError::Malformed => ParsePortError::NotANumber,
            DecimalError::TooLarge => ParsePortError::OutOfRange,
        })?;
        let port = u16::try_from(number).map_err(|_| ParsePortError::OutOfRange)?;
        Self::try_from(port)
    }
}

impl fmt::Display for AppPort {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

impl serde::Serialize for AppPort {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_u16(self.0)
    }
}

impl<'de> serde::Deserialize<'de> for AppPort {
    /// Reads a number, as JSON and TOML write ports; a string is refused.
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let port = u16::deserialize(deserializer)?;
        Self::try_from(port).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn accepts_the_app_range_and_nothing_else() {
        let accepted = [20_000, 20_001, 25_000, 29_998, 29_999];
        for port in accepted {
            assert_eq!(AppPort::try_from(port).map(AppPort::get), Ok(port));
        }
        let refused = [0, 1, 80, 443, 1023, 1024, 3000, 19_999, 30_000, 65_535];
        for port in refused {
            assert_eq!(
                AppPort::try_from(port),
                Err(ParsePortError::OutOfRange),
                "{port}"
            );
        }
        assert_eq!(AppPort::MIN.get(), 20_000);
        assert_eq!(AppPort::MAX.get(), 29_999);
        assert_eq!(u16::from(AppPort::MAX), 29_999);
    }

    #[test]
    fn parses_plain_digits_and_prints_them_back() {
        let port: AppPort = "20000".parse().unwrap();
        assert_eq!(port, AppPort::MIN);
        assert_eq!(port.to_string(), "20000");
        assert_eq!("29999".parse(), Ok(AppPort::MAX));
    }

    #[test]
    fn refuses_other_spellings_and_numbers() {
        let not_a_number = [
            "",
            " 20000",
            "20000 ",
            "+20000",
            "-1",
            "020000",
            "2e4",
            "0x4e20",
            "20_000",
            "20000.0",
            "２００００",
            "20000\0",
            "port",
        ];
        for text in not_a_number {
            assert_eq!(
                text.parse::<AppPort>(),
                Err(ParsePortError::NotANumber),
                "{text:?}"
            );
        }
        let out_of_range = [
            "0",
            "19999",
            "30000",
            "65535",
            "65536",
            "99999999999999999999",
        ];
        for text in out_of_range {
            assert_eq!(
                text.parse::<AppPort>(),
                Err(ParsePortError::OutOfRange),
                "{text:?}"
            );
        }
    }

    #[test]
    fn error_messages_are_lowercase_and_never_echo_input() {
        assert_eq!(
            ParsePortError::NotANumber.to_string(),
            "port is not a whole number"
        );
        assert_eq!(
            ParsePortError::OutOfRange.to_string(),
            "port must be between 20000 and 29999"
        );
    }

    #[test]
    fn serde_uses_a_number() {
        let port = AppPort::try_from(20_480).unwrap();
        assert_eq!(serde_json::to_string(&port).unwrap(), "20480");
        assert_eq!(serde_json::from_str::<AppPort>("20480").unwrap(), port);

        let error = serde_json::from_str::<AppPort>("3000").unwrap_err();
        assert_eq!(
            error.to_string(),
            // Checked after the number was read, so serde_json has no
            // position to add.
            "port must be between 20000 and 29999"
        );
        assert!(serde_json::from_str::<AppPort>("\"20480\"").is_err());
        assert!(serde_json::from_str::<AppPort>("-1").is_err());
        assert!(serde_json::from_str::<AppPort>("70000").is_err());
        assert!(serde_json::from_str::<AppPort>("20480.0").is_err());
    }

    proptest! {
        #[test]
        fn every_port_is_refused_or_in_range(port in any::<u16>()) {
            match AppPort::try_from(port) {
                Ok(app) => {
                    prop_assert!((20_000..=29_999).contains(&port));
                    prop_assert_eq!(app.to_string().parse::<AppPort>(), Ok(app));
                }
                Err(error) => {
                    prop_assert!(!(20_000..=29_999).contains(&port));
                    prop_assert_eq!(error, ParsePortError::OutOfRange);
                }
            }
        }

        #[test]
        fn accepted_text_is_canonical(text in "[0-9+ -]{0,8}|\\PC{0,8}") {
            if let Ok(port) = text.parse::<AppPort>() {
                prop_assert_eq!(port.to_string(), text);
            }
        }
    }
}
