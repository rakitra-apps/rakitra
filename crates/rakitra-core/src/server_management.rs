//! What a server lets Rakitra manage beyond its own apps (ADR 0048).
//!
//! The level is kept in a file of root, [`LEVEL_FILE`], which the helper
//! reads on every request and `rakitrad` cannot write.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// Where the level of a server is kept, owned by root with mode `0644`.
pub const LEVEL_FILE: &str = "/etc/rakitra/server-management";

/// How long `full` lasts when no time is given, in seconds.
pub const DEFAULT_FULL_SECONDS: u64 = 60 * 60;

/// The longest `full` may last, in seconds.
pub const MAX_FULL_SECONDS: u64 = 24 * 60 * 60;

/// What may be managed on a server. A higher level allows everything the
/// lower ones do.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ManagementLevel {
    /// Nothing but Rakitra's own apps.
    #[default]
    Off,
    /// Lists and details, without any secret or environment value.
    View,
    /// Changes that do not reach the host.
    Manage,
    /// Everything, for a limited time.
    Full,
}

impl ManagementLevel {
    /// The word it is written as.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::View => "view",
            Self::Manage => "manage",
            Self::Full => "full",
        }
    }
}

impl fmt::Display for ManagementLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A word that names no level.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParseManagementLevelError;

impl fmt::Display for ParseManagementLevelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the level is off, view, manage or full")
    }
}

impl std::error::Error for ParseManagementLevelError {}

impl FromStr for ManagementLevel {
    type Err = ParseManagementLevelError;

    fn from_str(word: &str) -> Result<Self, Self::Err> {
        match word {
            "off" => Ok(Self::Off),
            "view" => Ok(Self::View),
            "manage" => Ok(Self::Manage),
            "full" => Ok(Self::Full),
            _ => Err(ParseManagementLevelError),
        }
    }
}

/// The level of a server as its file holds it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ManagementState {
    /// The level written.
    pub level: ManagementLevel,
    /// When `full` ends, in Unix seconds; nothing for every other level.
    pub full_until: Option<u64>,
}

impl ManagementState {
    /// A level without an end. `full` has one: use [`Self::full`].
    #[must_use]
    pub const fn of(level: ManagementLevel) -> Self {
        match level {
            ManagementLevel::Full => Self::full(0, DEFAULT_FULL_SECONDS),
            _ => Self {
                level,
                full_until: None,
            },
        }
    }

    /// `full` from `now` for `seconds`, at most [`MAX_FULL_SECONDS`].
    #[must_use]
    pub const fn full(now: u64, seconds: u64) -> Self {
        let seconds = if seconds > MAX_FULL_SECONDS {
            MAX_FULL_SECONDS
        } else {
            seconds
        };
        Self {
            level: ManagementLevel::Full,
            full_until: Some(now.saturating_add(seconds)),
        }
    }

    /// What holds at `now`. A `full` that has ended, that has no end, or
    /// that ends further ahead than it may, is `off`.
    #[must_use]
    pub const fn at(self, now: u64) -> Self {
        match (self.level, self.full_until) {
            (ManagementLevel::Full, Some(until))
                if until > now && until.saturating_sub(now) <= MAX_FULL_SECONDS =>
            {
                self
            }
            (ManagementLevel::Full, _) => Self {
                level: ManagementLevel::Off,
                full_until: None,
            },
            (level, _) => Self {
                level,
                full_until: None,
            },
        }
    }

    /// The line of the file.
    #[must_use]
    pub fn to_line(self) -> String {
        match self.full_until {
            Some(until) => format!("{} {until}\n", self.level),
            None => format!("{}\n", self.level),
        }
    }

    /// The state a file holds. Anything that is not exactly a line as
    /// [`Self::to_line`] writes it is `off`: a damaged file allows nothing.
    #[must_use]
    pub fn from_text(text: &str) -> Self {
        let line = text.strip_suffix('\n').unwrap_or(text);
        let (word, until) = match line.split_once(' ') {
            Some((word, until)) => (word, Some(until)),
            None => (line, None),
        };
        match (word.parse(), until.map(str::parse::<u64>)) {
            (Ok(ManagementLevel::Full), Some(Ok(until))) => Self {
                level: ManagementLevel::Full,
                full_until: Some(until),
            },
            (Ok(level), None) if level != ManagementLevel::Full => Self {
                level,
                full_until: None,
            },
            _ => Self::default(),
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    const ALL: [ManagementLevel; 4] = [
        ManagementLevel::Off,
        ManagementLevel::View,
        ManagementLevel::Manage,
        ManagementLevel::Full,
    ];

    #[test]
    fn levels_parse_and_print_the_same_word() {
        for level in ALL {
            assert_eq!(level.to_string().parse(), Ok(level));
        }
        for word in ["", "OFF", "root", "view ", "full\n"] {
            assert_eq!(
                word.parse::<ManagementLevel>(),
                Err(ParseManagementLevelError)
            );
        }
        assert!(ALL.is_sorted());
    }

    #[test]
    fn a_written_state_is_read_back() {
        for state in [
            ManagementState::of(ManagementLevel::Off),
            ManagementState::of(ManagementLevel::View),
            ManagementState::of(ManagementLevel::Manage),
            ManagementState::full(100, 50),
        ] {
            assert_eq!(ManagementState::from_text(&state.to_line()), state);
        }
    }

    #[test]
    fn a_damaged_file_allows_nothing() {
        for text in [
            "",
            "full",
            "full x",
            "full -1",
            "full 1 2",
            "view 100",
            "manage\nfull 100",
            "  manage",
        ] {
            assert_eq!(
                ManagementState::from_text(text),
                ManagementState::default(),
                "{text:?}"
            );
        }
    }

    #[test]
    fn full_ends_on_time_and_never_lasts_longer_than_a_day() {
        let state = ManagementState::full(1_000, u64::MAX);
        assert_eq!(state.full_until, Some(1_000 + MAX_FULL_SECONDS));
        assert_eq!(state.at(1_000), state);
        assert_eq!(
            state.at(1_000 + MAX_FULL_SECONDS),
            ManagementState::default()
        );
        // A file written by hand, or a clock set back, gives no more.
        assert_eq!(state.at(999), ManagementState::default());
    }
}
