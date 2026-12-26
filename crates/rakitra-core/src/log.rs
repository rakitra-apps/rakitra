//! What a request for an app's logs names (ADR 0015): where to go on from
//! in the journal, and how many entries to read.

use std::fmt;
use std::str::FromStr;

use crate::text::{DecimalError, decimal};

/// The most characters a journal cursor may have.
pub const MAX_LOG_CURSOR_LEN: usize = 256;

/// Why a string is not a valid journal cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ParseLogCursorError {
    /// The cursor is empty.
    #[error("log cursor is empty")]
    Empty,
    /// The cursor is longer than [`MAX_LOG_CURSOR_LEN`] characters.
    #[error("log cursor is longer than 256 characters")]
    TooLong,
    /// The cursor has a character other than ASCII letters, digits, `;`
    /// and `=`.
    #[error("log cursor may only contain letters, digits, ; and =")]
    InvalidCharacter,
}

/// A place in the journal, as `journalctl` writes it in `__CURSOR`, such as
/// `s=6b1f…;i=1a2;b=…;m=…;t=…;x=…`: 1 to 256 ASCII letters, digits, `;` and
/// `=`. It is passed to `journalctl --after-cursor=`, so it never holds a
/// space, a quote or anything else a program could read as more than one
/// value.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LogCursor(Box<str>);

impl LogCursor {
    /// The cursor as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for LogCursor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for LogCursor {
    type Err = ParseLogCursorError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        if text.is_empty() {
            return Err(ParseLogCursorError::Empty);
        }
        if text.len() > MAX_LOG_CURSOR_LEN {
            return Err(ParseLogCursorError::TooLong);
        }
        if !text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b';' || byte == b'=')
        {
            return Err(ParseLogCursorError::InvalidCharacter);
        }
        Ok(Self(text.into()))
    }
}

impl serde::Serialize for LogCursor {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> serde::Deserialize<'de> for LogCursor {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        crate::text::deserialize(deserializer, "a journal cursor")
    }
}

/// Why a value is not a valid number of log entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ParseLogLinesError {
    /// Not a whole number written in plain digits.
    #[error("log lines is not a whole number")]
    NotANumber,
    /// A number outside 1 to 200.
    #[error("log lines must be between 1 and 200")]
    OutOfRange,
}

/// How many log entries to read at once: 1 to 200.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LogLines(u8);

impl LogLines {
    /// The fewest entries to ask for.
    pub const MIN: Self = Self(1);
    /// The most entries to ask for.
    pub const MAX: Self = Self(200);
    /// What the API reads when no number is given.
    pub const DEFAULT: Self = Self(100);

    /// The number of entries.
    #[must_use]
    pub const fn get(self) -> u8 {
        self.0
    }
}

impl TryFrom<u8> for LogLines {
    type Error = ParseLogLinesError;

    fn try_from(lines: u8) -> Result<Self, Self::Error> {
        if (Self::MIN.0..=Self::MAX.0).contains(&lines) {
            Ok(Self(lines))
        } else {
            Err(ParseLogLinesError::OutOfRange)
        }
    }
}

impl FromStr for LogLines {
    type Err = ParseLogLinesError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let number = decimal(text).map_err(|error| match error {
            DecimalError::Malformed => ParseLogLinesError::NotANumber,
            DecimalError::TooLarge => ParseLogLinesError::OutOfRange,
        })?;
        let lines = u8::try_from(number).map_err(|_| ParseLogLinesError::OutOfRange)?;
        Self::try_from(lines)
    }
}

impl fmt::Display for LogLines {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

impl serde::Serialize for LogLines {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_u8(self.0)
    }
}

impl<'de> serde::Deserialize<'de> for LogLines {
    /// Reads a number; a string is refused.
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let lines = u8::deserialize(deserializer)?;
        Self::try_from(lines).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    const REAL: &str = "s=6b1f5c3e2d4a4b8c9d0e1f2a3b4c5d6e;i=1a2b;b=0f1e2d3c4b5a69788796a5b4c3d2e1f0;m=3c8e1a;t=62a1b2c3d4e5f;x=9f8e7d6c5b4a3921";

    #[test]
    fn cursors_take_what_journalctl_writes() {
        for good in [REAL, "a", "=", ";", "Z9", &"a".repeat(256)] {
            let cursor: LogCursor = good.parse().unwrap();
            assert_eq!(cursor.as_str(), good);
            assert_eq!(cursor.to_string(), good);
            let json = serde_json::to_string(&cursor).unwrap();
            assert_eq!(json, format!("\"{good}\""));
            assert_eq!(serde_json::from_str::<LogCursor>(&json).unwrap(), cursor);
        }
    }

    #[test]
    fn cursors_refuse_empty_long_and_odd_text() {
        assert_eq!("".parse::<LogCursor>(), Err(ParseLogCursorError::Empty));
        assert_eq!(
            "a".repeat(257).parse::<LogCursor>(),
            Err(ParseLogCursorError::TooLong)
        );
        for odd in [
            "a b", "a\0b", "a\nb", "-a", "a,b", "a'b", "a\"b", "a$b", "a%b", "é", "ａ", "a/b",
            "a\\b", "a_b", "a.b", "a+b",
        ] {
            assert_eq!(
                odd.parse::<LogCursor>(),
                Err(ParseLogCursorError::InvalidCharacter),
                "{odd:?}"
            );
        }
        // 256 bytes but fewer characters: counted in bytes, refused anyway.
        assert!("é".repeat(128).parse::<LogCursor>().is_err());
        for json in ["1", "null", "\"\"", "\"a b\"", "[\"a\"]"] {
            assert!(serde_json::from_str::<LogCursor>(json).is_err(), "{json}");
        }
    }

    #[test]
    fn lines_run_from_1_to_200() {
        assert_eq!(LogLines::MIN.get(), 1);
        assert_eq!(LogLines::MAX.get(), 200);
        assert_eq!(LogLines::DEFAULT.get(), 100);
        for good in [1_u8, 2, 100, 199, 200] {
            let lines = LogLines::try_from(good).unwrap();
            assert_eq!(lines.get(), good);
            assert_eq!(lines.to_string().parse::<LogLines>(), Ok(lines));
            assert_eq!(serde_json::to_string(&lines).unwrap(), good.to_string());
            assert_eq!(
                serde_json::from_str::<LogLines>(&good.to_string()).unwrap(),
                lines
            );
        }
        for bad in [0_u8, 201, 255] {
            assert_eq!(LogLines::try_from(bad), Err(ParseLogLinesError::OutOfRange));
        }
    }

    #[test]
    fn lines_refuse_odd_text() {
        for (text, error) in [
            ("0", ParseLogLinesError::OutOfRange),
            ("201", ParseLogLinesError::OutOfRange),
            ("256", ParseLogLinesError::OutOfRange),
            ("99999999999999999999999", ParseLogLinesError::OutOfRange),
            ("", ParseLogLinesError::NotANumber),
            ("+5", ParseLogLinesError::NotANumber),
            ("05", ParseLogLinesError::NotANumber),
            ("-1", ParseLogLinesError::NotANumber),
            ("1.0", ParseLogLinesError::NotANumber),
            (" 5", ParseLogLinesError::NotANumber),
            ("５", ParseLogLinesError::NotANumber),
        ] {
            assert_eq!(text.parse::<LogLines>(), Err(error), "{text:?}");
        }
        for json in ["\"5\"", "0", "201", "-1", "1.5", "null"] {
            assert!(serde_json::from_str::<LogLines>(json).is_err(), "{json}");
        }
    }
}
