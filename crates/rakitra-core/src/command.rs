//! Arguments of the command that starts an app.
//!
//! An app's start command, such as `server.js --port 3000`, is passed to
//! its program as separate arguments, never through a shell. Each argument
//! is kept as typed: nothing expands `$VAR`, `~` or globs. Whoever writes
//! the argument somewhere with its own syntax, such as a systemd unit,
//! escapes it there.

use std::fmt;
use std::str::FromStr;

/// The most bytes one argument may have.
pub const MAX_COMMAND_ARG_LEN: usize = 4096;

/// Why a string is not a valid command argument.
///
/// The messages never repeat the rejected input: it comes from outside and
/// may end up in a log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ParseCommandArgError {
    /// The argument is empty.
    #[error("argument is empty")]
    Empty,
    /// The argument has a control character, such as NUL or a newline.
    #[error("argument must not contain control characters")]
    ControlCharacter,
    /// The argument is longer than [`MAX_COMMAND_ARG_LEN`] bytes.
    #[error("argument is longer than 4096 bytes")]
    TooLong,
}

/// One argument of an app's start command: 1 to 4096 bytes of text without
/// control characters.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CommandArg(Box<str>);

impl CommandArg {
    /// The argument as typed.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for CommandArg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for CommandArg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "CommandArg({:?})", self.0)
    }
}

impl FromStr for CommandArg {
    type Err = ParseCommandArgError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        if text.is_empty() {
            return Err(ParseCommandArgError::Empty);
        }
        if text.chars().any(char::is_control) {
            return Err(ParseCommandArgError::ControlCharacter);
        }
        if text.len() > MAX_COMMAND_ARG_LEN {
            return Err(ParseCommandArgError::TooLong);
        }
        Ok(Self(text.into()))
    }
}

impl serde::Serialize for CommandArg {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> serde::Deserialize<'de> for CommandArg {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        crate::text::deserialize(deserializer, "a command argument")
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn ordinary_arguments_are_kept_as_typed() {
        for text in [
            "server.js",
            "--port=3000",
            "-",
            "a b",
            "$HOME",
            "%h",
            "\"quoted\"",
            "back\\slash",
            "~/*.js",
            "ünïcödé",
        ] {
            let arg: CommandArg = text.parse().unwrap();
            assert_eq!(arg.as_str(), text);
            assert_eq!(arg.to_string(), text);
        }
    }

    #[test]
    fn empty_is_refused() {
        assert_eq!("".parse::<CommandArg>(), Err(ParseCommandArgError::Empty));
    }

    #[test]
    fn control_characters_are_refused() {
        for text in [
            "a\0b",
            "a\nb",
            "\r",
            "\t",
            "a\u{7f}",
            "a\u{85}b",
            "\u{1b}[31m",
        ] {
            assert_eq!(
                text.parse::<CommandArg>(),
                Err(ParseCommandArgError::ControlCharacter),
                "{text:?}"
            );
        }
    }

    #[test]
    fn length_is_counted_in_bytes_up_to_4096() {
        let longest = "a".repeat(MAX_COMMAND_ARG_LEN);
        assert!(longest.parse::<CommandArg>().is_ok());
        let over = "a".repeat(MAX_COMMAND_ARG_LEN + 1);
        assert_eq!(
            over.parse::<CommandArg>(),
            Err(ParseCommandArgError::TooLong)
        );
        // 2048 two-byte characters fit, one more does not.
        let wide = "é".repeat(MAX_COMMAND_ARG_LEN / 2);
        assert!(wide.parse::<CommandArg>().is_ok());
        let wider = format!("{wide}é");
        assert_eq!(
            wider.parse::<CommandArg>(),
            Err(ParseCommandArgError::TooLong)
        );
    }

    #[test]
    fn errors_do_not_repeat_the_input() {
        let secret = format!("hunter2\n{}", "x".repeat(10));
        let error = secret.parse::<CommandArg>().unwrap_err();
        assert!(!error.to_string().contains("hunter2"));
    }

    #[test]
    fn debug_and_serde_use_the_text() {
        let arg: CommandArg = "a b".parse().unwrap();
        assert_eq!(format!("{arg:?}"), r#"CommandArg("a b")"#);
        assert_eq!(serde_json::to_string(&arg).unwrap(), r#""a b""#);
        assert_eq!(serde_json::from_str::<CommandArg>(r#""a b""#).unwrap(), arg);
        let error = serde_json::from_str::<CommandArg>(r#""a\u0000""#).unwrap_err();
        assert!(error.to_string().contains("control characters"), "{error}");
        assert!(serde_json::from_str::<CommandArg>("7").is_err());
    }

    proptest! {
        #[test]
        fn whatever_parses_has_no_control_characters(text in "\\PC{0,64}|.{0,8}") {
            if let Ok(arg) = text.parse::<CommandArg>() {
                prop_assert!(!arg.as_str().is_empty());
                prop_assert!(!arg.as_str().chars().any(char::is_control));
                prop_assert_eq!(arg.as_str(), text.as_str());
            }
        }
    }
}
