//! Names of the environment variables an app is given.
//!
//! A name is what POSIX shells accept: ASCII letters, digits and `_`, not
//! starting with a digit, so every name can be read back by the app however
//! it is started. Case is kept: `Api_Key` and `API_KEY` are two variables.
//!
//! Rakitra sets `PORT` and every `RAKITRA_*` variable itself, so a user may
//! not. `LD_*` and similar names are allowed: they only reach the app's own
//! process, which runs as its own user with no new privileges.

use std::fmt;
use std::str::FromStr;

/// Why a string is not a valid environment variable name.
///
/// The messages never repeat the rejected input: it comes from outside and
/// may end up in a log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ParseEnvVarNameError {
    /// The name is empty.
    #[error("env var name is empty")]
    Empty,
    /// The name has a character other than ASCII letters, digits and `_`.
    #[error("env var name may only contain A-Z, a-z, 0-9 and _")]
    InvalidCharacter,
    /// The name starts with a digit.
    #[error("env var name must not start with a digit")]
    StartsWithDigit,
    /// The name is longer than 128 characters.
    #[error("env var name is longer than 128 characters")]
    TooLong,
    /// The name is one Rakitra sets itself.
    #[error("env var name is reserved: rakitra sets PORT and every RAKITRA_* variable")]
    Reserved,
}

/// The name of an environment variable an app may be given.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EnvVarName(Box<str>);

impl EnvVarName {
    /// The most characters a name may have.
    pub const MAX_LEN: usize = 128;

    /// The name as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Names Podman, its helpers or systemd read to decide what they do.
const ENGINE_NAMES: [&str; 5] = [
    "PATH",
    "HOME",
    "TMPDIR",
    "NOTIFY_SOCKET",
    "REGISTRY_AUTH_FILE",
];

/// The prefixes of such names.
const ENGINE_PREFIXES: [&str; 12] = [
    "LD_",
    "XDG_",
    "CONTAINER_",
    "CONTAINERS_",
    "PODMAN_",
    "STORAGE_",
    "DOCKER_",
    "BUILDAH_",
    "NETAVARK_",
    "DBUS_",
    "LISTEN_",
    "SYSTEMD_",
];

impl EnvVarName {
    /// Whether the variable would change what the container engine does, as
    /// well as reaching the app: its values are in the environment of the
    /// `podman` that starts the container, so a container app may not have
    /// it (ADR 0045).
    #[must_use]
    pub fn steers_container_engine(&self) -> bool {
        ENGINE_NAMES.contains(&self.as_str())
            || ENGINE_PREFIXES
                .iter()
                .any(|prefix| self.as_str().starts_with(prefix))
    }
}

impl AsRef<str> for EnvVarName {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for EnvVarName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for EnvVarName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "EnvVarName({:?})", self.0)
    }
}

impl FromStr for EnvVarName {
    type Err = ParseEnvVarNameError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let Some(first) = text.bytes().next() else {
            return Err(ParseEnvVarNameError::Empty);
        };
        if !text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        {
            return Err(ParseEnvVarNameError::InvalidCharacter);
        }
        if first.is_ascii_digit() {
            return Err(ParseEnvVarNameError::StartsWithDigit);
        }
        // Every byte is ASCII by now, so bytes and characters agree.
        if text.len() > Self::MAX_LEN {
            return Err(ParseEnvVarNameError::TooLong);
        }
        if text == "PORT" || text.starts_with("RAKITRA_") {
            return Err(ParseEnvVarNameError::Reserved);
        }
        Ok(Self(text.into()))
    }
}

impl serde::Serialize for EnvVarName {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> serde::Deserialize<'de> for EnvVarName {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        crate::text::deserialize(deserializer, "an env var name")
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn name(text: &str) -> Result<EnvVarName, ParseEnvVarNameError> {
        text.parse()
    }

    #[test]
    fn accepts_shell_variable_names() {
        for text in [
            "DATABASE_URL",
            "api_key",
            "Api_Key",
            "_",
            "_PRIVATE",
            "X1",
            "LD_PRELOAD",
            "port",
            "Port",
            "PORTS",
            "MY_PORT",
            "RAKITRA",
            "rakitra_x",
            "XRAKITRA_Y",
        ] {
            let parsed = name(text).unwrap();
            assert_eq!(parsed.as_str(), text);
            assert_eq!(parsed.to_string(), text);
            assert_eq!(AsRef::<str>::as_ref(&parsed), text);
        }
    }

    #[test]
    fn case_is_kept() {
        assert_ne!(name("API_KEY").unwrap(), name("api_key").unwrap());
    }

    #[test]
    fn rejects_each_broken_rule_with_its_own_error() {
        let cases = [
            ("", ParseEnvVarNameError::Empty),
            ("1PASSWORD", ParseEnvVarNameError::StartsWithDigit),
            ("9", ParseEnvVarNameError::StartsWithDigit),
            ("MY-VAR", ParseEnvVarNameError::InvalidCharacter),
            ("MY.VAR", ParseEnvVarNameError::InvalidCharacter),
            ("MY VAR", ParseEnvVarNameError::InvalidCharacter),
            ("A=B", ParseEnvVarNameError::InvalidCharacter),
            ("PORT", ParseEnvVarNameError::Reserved),
            ("RAKITRA_", ParseEnvVarNameError::Reserved),
            ("RAKITRA_APP", ParseEnvVarNameError::Reserved),
        ];
        for (text, error) in cases {
            assert_eq!(name(text), Err(error), "{text:?}");
        }
    }

    #[test]
    fn rejects_weird_text() {
        let cases = [
            " KEY",
            "KEY ",
            "KEY\n",
            "KEY\0",
            "KEY\r\nX",
            "KEY\t",
            "KÉY",
            "ΚEY",
            "KEY\u{200b}",
            "\u{feff}KEY",
            "$KEY",
            "${KEY}",
            "$(id)",
            "KEY;ls",
            "`id`",
            "%s",
        ];
        for text in cases {
            assert_eq!(
                name(text),
                Err(ParseEnvVarNameError::InvalidCharacter),
                "{text:?}"
            );
        }
        for sample in rakitra_testkit::strategy::WEIRD {
            assert!(name(sample).is_err(), "{sample:?}");
        }
    }

    #[test]
    fn length_is_checked_at_the_limit_and_one_past_it() {
        assert!(name(&"A".repeat(128)).is_ok());
        assert_eq!(name(&"A".repeat(129)), Err(ParseEnvVarNameError::TooLong));
        assert_eq!(
            name(&"A".repeat(10_000_000)),
            Err(ParseEnvVarNameError::TooLong)
        );
    }

    #[test]
    fn error_messages_are_lowercase_and_never_echo_input() {
        let messages = [
            ParseEnvVarNameError::Empty,
            ParseEnvVarNameError::InvalidCharacter,
            ParseEnvVarNameError::StartsWithDigit,
            ParseEnvVarNameError::TooLong,
            ParseEnvVarNameError::Reserved,
        ]
        .map(|error| error.to_string());
        assert_eq!(
            messages,
            [
                "env var name is empty",
                "env var name may only contain A-Z, a-z, 0-9 and _",
                "env var name must not start with a digit",
                "env var name is longer than 128 characters",
                "env var name is reserved: rakitra sets PORT and every RAKITRA_* variable",
            ]
        );
    }

    #[test]
    fn debug_and_serde_use_the_text() {
        let parsed = name("DATABASE_URL").unwrap();
        assert_eq!(format!("{parsed:?}"), "EnvVarName(\"DATABASE_URL\")");
        assert_eq!(serde_json::to_string(&parsed).unwrap(), "\"DATABASE_URL\"");
        assert_eq!(
            serde_json::from_str::<EnvVarName>("\"DATABASE_URL\"").unwrap(),
            parsed
        );
        let error = serde_json::from_str::<EnvVarName>("\"PORT\"").unwrap_err();
        assert_eq!(
            error.to_string(),
            "env var name is reserved: rakitra sets PORT and every RAKITRA_* variable at line 1 column 6"
        );
        let error = serde_json::from_str::<EnvVarName>("null").unwrap_err();
        assert_eq!(
            error.to_string(),
            "invalid type: null, expected an env var name at line 1 column 4"
        );
    }

    proptest! {
        #[test]
        fn every_name_the_rules_allow_is_accepted(text in "[A-Za-z_][A-Za-z0-9_]{0,127}") {
            let reserved = text == "PORT" || text.starts_with("RAKITRA_");
            prop_assert_eq!(name(&text).is_ok(), !reserved);
        }

        #[test]
        fn accepted_text_follows_every_rule(text in "[A-Za-z0-9_ =.-]{0,20}|\\PC{0,20}") {
            if let Ok(parsed) = name(&text) {
                prop_assert_eq!(parsed.as_str(), text.as_str());
                prop_assert!(text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'));
                prop_assert!(!text.starts_with(|c: char| c.is_ascii_digit()));
                prop_assert!(text != "PORT" && !text.starts_with("RAKITRA_"));
            }
        }
    }

    #[test]
    fn a_container_app_may_not_steer_its_engine() {
        for name in [
            "PATH",
            "HOME",
            "TMPDIR",
            "NOTIFY_SOCKET",
            "REGISTRY_AUTH_FILE",
            "LD_PRELOAD",
            "XDG_RUNTIME_DIR",
            "CONTAINERS_CONF",
            "CONTAINER_HOST",
            "PODMAN_USERNS",
            "STORAGE_DRIVER",
            "DBUS_SESSION_BUS_ADDRESS",
        ] {
            let name: EnvVarName = name.parse().unwrap();
            assert!(name.steers_container_engine(), "{name}");
        }
        for name in [
            "DATABASE_URL",
            "PATHS",
            "MY_PATH",
            "LD",
            "HOMEPAGE",
            "CONTAINER",
        ] {
            let name: EnvVarName = name.parse().unwrap();
            assert!(!name.steers_container_engine(), "{name}");
        }
    }
}
