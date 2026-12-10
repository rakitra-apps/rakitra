//! Paths inside a release, such as the folder a static site is built into.
//!
//! A [`ReleasePath`] is relative and made only of ordinary names, so joining
//! it onto a release directory can never point outside that directory by
//! its text alone. Symlinks inside the release are a property of the files,
//! not of the text, and are refused where the files are opened.
//!
//! The text is taken literally: `%2e%2e` is a file named `%2e%2e`, because
//! nothing decodes it.

use std::fmt;
use std::path::Path;
use std::str::FromStr;

/// The most bytes a path may have.
const MAX_LEN: usize = 1024;

/// The most bytes one component may have, as most Linux filesystems allow.
const MAX_COMPONENT_LEN: usize = 255;

/// Why a string is not a valid path inside a release.
///
/// The messages never repeat the rejected input: it comes from outside and
/// may end up in a log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ParseReleasePathError {
    /// The path is empty.
    #[error("path is empty")]
    Empty,
    /// The path starts with `/`.
    #[error("path must be relative to the release, not start with /")]
    Absolute,
    /// The path has a control character, such as NUL or a newline.
    #[error("path must not contain control characters")]
    ControlCharacter,
    /// The path is longer than 1024 bytes.
    #[error("path is longer than 1024 bytes")]
    TooLong,
    /// Two slashes in a row, or one at the end.
    #[error("path has an empty component (// or a trailing /)")]
    EmptyComponent,
    /// A component is `.` or `..`.
    #[error("path must not contain . or .. components")]
    DotComponent,
    /// A component is longer than 255 bytes.
    #[error("path has a component longer than 255 bytes")]
    ComponentTooLong,
}

/// A relative path of ordinary names, such as `dist` or `public/assets`.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ReleasePath(Box<str>);

impl ReleasePath {
    /// The path as text, components separated by `/`.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The path, to join onto a release directory.
    #[must_use]
    pub fn as_path(&self) -> &Path {
        Path::new(&*self.0)
    }
}

impl AsRef<Path> for ReleasePath {
    fn as_ref(&self) -> &Path {
        self.as_path()
    }
}

impl fmt::Display for ReleasePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for ReleasePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ReleasePath({:?})", self.0)
    }
}

impl FromStr for ReleasePath {
    type Err = ParseReleasePathError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        if text.is_empty() {
            return Err(ParseReleasePathError::Empty);
        }
        if text.starts_with('/') {
            return Err(ParseReleasePathError::Absolute);
        }
        if text.chars().any(char::is_control) {
            return Err(ParseReleasePathError::ControlCharacter);
        }
        if text.len() > MAX_LEN {
            return Err(ParseReleasePathError::TooLong);
        }
        for component in text.split('/') {
            match component {
                "" => return Err(ParseReleasePathError::EmptyComponent),
                "." | ".." => return Err(ParseReleasePathError::DotComponent),
                _ if component.len() > MAX_COMPONENT_LEN => {
                    return Err(ParseReleasePathError::ComponentTooLong);
                }
                _ => {}
            }
        }
        Ok(Self(text.into()))
    }
}

impl serde::Serialize for ReleasePath {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> serde::Deserialize<'de> for ReleasePath {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        crate::text::deserialize(deserializer, "a relative path inside the release")
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::path::Component;

    use proptest::prelude::*;

    use super::*;

    fn path(text: &str) -> Result<ReleasePath, ParseReleasePathError> {
        text.parse()
    }

    #[test]
    fn accepts_relative_paths_of_ordinary_names() {
        for text in [
            "dist",
            "public/assets",
            "build/client/static",
            ".output/public",
            "..hidden",
            "a..b",
            "...",
            "with space",
            "ünïcödé/文件",
            "back\\slash",
            "%2e%2e",
            "-dash",
        ] {
            let parsed = path(text).unwrap();
            assert_eq!(parsed.as_str(), text);
            assert_eq!(parsed.to_string(), text);
            assert_eq!(parsed.as_path(), Path::new(text));
            assert_eq!(AsRef::<Path>::as_ref(&parsed), Path::new(text));
        }
    }

    #[test]
    fn rejects_each_broken_rule_with_its_own_error() {
        let cases = [
            ("", ParseReleasePathError::Empty),
            ("/", ParseReleasePathError::Absolute),
            ("/etc/passwd", ParseReleasePathError::Absolute),
            ("//dist", ParseReleasePathError::Absolute),
            ("dist\0", ParseReleasePathError::ControlCharacter),
            ("dist\n", ParseReleasePathError::ControlCharacter),
            ("di\rst", ParseReleasePathError::ControlCharacter),
            ("dist\t", ParseReleasePathError::ControlCharacter),
            ("dist\u{7f}", ParseReleasePathError::ControlCharacter),
            ("dist\u{85}", ParseReleasePathError::ControlCharacter),
            ("dist/", ParseReleasePathError::EmptyComponent),
            ("public//assets", ParseReleasePathError::EmptyComponent),
            (".", ParseReleasePathError::DotComponent),
            ("..", ParseReleasePathError::DotComponent),
            ("./dist", ParseReleasePathError::DotComponent),
            ("dist/.", ParseReleasePathError::DotComponent),
            ("../etc", ParseReleasePathError::DotComponent),
            ("dist/../../etc", ParseReleasePathError::DotComponent),
            ("dist/..", ParseReleasePathError::DotComponent),
        ];
        for (text, error) in cases {
            assert_eq!(path(text), Err(error), "{text:?}");
        }
    }

    #[test]
    fn lengths_are_counted_in_bytes_at_the_limits() {
        let component = |n| "a".repeat(n);
        assert!(path(&component(255)).is_ok());
        assert_eq!(
            path(&component(256)),
            Err(ParseReleasePathError::ComponentTooLong)
        );
        // 85 two-byte characters plus 85 bytes: 255 bytes, 170 characters.
        assert!(path(&format!("{}{}", "é".repeat(85), "a".repeat(85))).is_ok());
        assert_eq!(
            path(&"é".repeat(128)),
            Err(ParseReleasePathError::ComponentTooLong)
        );

        // Components of 255, 255, 255 and 254 bytes and three slashes: 1022.
        let long = [
            component(255),
            component(255),
            component(255),
            component(254),
        ]
        .join("/");
        assert_eq!(format!("{long}/a").len(), 1024);
        assert!(path(&format!("{long}/a")).is_ok());
        assert_eq!(
            path(&format!("{long}/ab")),
            Err(ParseReleasePathError::TooLong)
        );
        assert_eq!(
            path(&"a/".repeat(5_000_000)),
            Err(ParseReleasePathError::TooLong)
        );
    }

    #[test]
    fn error_messages_are_lowercase_and_never_echo_input() {
        let messages = [
            ParseReleasePathError::Empty,
            ParseReleasePathError::Absolute,
            ParseReleasePathError::ControlCharacter,
            ParseReleasePathError::TooLong,
            ParseReleasePathError::EmptyComponent,
            ParseReleasePathError::DotComponent,
            ParseReleasePathError::ComponentTooLong,
        ]
        .map(|error| error.to_string());
        assert_eq!(
            messages,
            [
                "path is empty",
                "path must be relative to the release, not start with /",
                "path must not contain control characters",
                "path is longer than 1024 bytes",
                "path has an empty component (// or a trailing /)",
                "path must not contain . or .. components",
                "path has a component longer than 255 bytes",
            ]
        );
    }

    #[test]
    fn debug_shows_the_kind_and_the_path() {
        assert_eq!(
            format!("{:?}", path("public/assets").unwrap()),
            "ReleasePath(\"public/assets\")"
        );
    }

    #[test]
    fn serde_uses_the_text() {
        let parsed = path("public/assets").unwrap();
        assert_eq!(serde_json::to_string(&parsed).unwrap(), "\"public/assets\"");
        assert_eq!(
            serde_json::from_str::<ReleasePath>("\"public/assets\"").unwrap(),
            parsed
        );
        let error = serde_json::from_str::<ReleasePath>("\"../etc\"").unwrap_err();
        assert_eq!(
            error.to_string(),
            "path must not contain . or .. components at line 1 column 8"
        );
        let error = serde_json::from_str::<ReleasePath>("1").unwrap_err();
        assert_eq!(
            error.to_string(),
            "invalid type: integer `1`, expected a relative path inside the release at line 1 column 1"
        );
    }

    proptest! {
        #[test]
        fn accepted_paths_stay_inside_the_directory_they_are_joined_to(
            text in "[a-z./]{0,12}|\\PC{0,12}",
        ) {
            if let Ok(parsed) = path(&text) {
                prop_assert_eq!(parsed.as_str(), text.as_str());
                prop_assert!(parsed.as_path().components().all(|c| matches!(c, Component::Normal(_))));
                let joined = Path::new("/var/lib/rakitra/apps/web/releases/1").join(parsed.as_path());
                prop_assert!(joined.starts_with("/var/lib/rakitra/apps/web/releases/1"));
                prop_assert_eq!(Some(joined.components().count()), parsed.as_str().split('/').count().checked_add(8));
            }
        }

        #[test]
        fn weird_text_is_refused_or_kept_as_is(text in rakitra_testkit::strategy::weird_text()) {
            if let Ok(parsed) = path(&text) {
                prop_assert_eq!(parsed.as_str(), text.as_str());
                prop_assert!(!parsed.as_str().chars().any(char::is_control));
            }
        }
    }
}
