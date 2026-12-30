//! Names of projects, environments, apps, servers and users.
//!
//! A name is what a person types to refer to something. An app's name also
//! becomes the Linux user `rk-<app>`, its service unit and its directory
//! under `/srv/rakitra/apps/`, so every name follows the strictest of
//! those uses: lowercase ASCII letters, digits and single hyphens, starting
//! with a letter and not ending with a hyphen.
//!
//! Uppercase is refused, not folded: `Web` is an error rather than another
//! spelling of `web`, so a name has exactly one spelling everywhere it is
//! stored, shown or compared.

use std::fmt;
use std::str::FromStr;

/// Why a string is not a valid name.
///
/// The messages never repeat the rejected input: it comes from outside and
/// may end up in a log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ParseNameError {
    /// The name is empty.
    #[error("name is empty")]
    Empty,
    /// The name has an uppercase ASCII letter.
    #[error("name has uppercase letters; names are lowercase")]
    Uppercase,
    /// The name has a character other than `a-z`, `0-9` and `-`.
    #[error("name may only contain a-z, 0-9 and -")]
    InvalidCharacter,
    /// The name starts with a digit or a hyphen.
    #[error("name must start with a letter a-z")]
    StartsWithNonLetter,
    /// The name ends with a hyphen.
    #[error("name must not end with -")]
    EndsWithHyphen,
    /// The name has two hyphens in a row.
    #[error("name must not contain --")]
    DoubleHyphen,
    /// The name is kept for Rakitra itself.
    #[error("name is reserved")]
    Reserved,
    /// The name is longer than its kind allows.
    #[error("name is longer than {max} characters")]
    TooLong {
        /// The most characters this kind of name may have.
        max: usize,
    },
}

/// Checks `text` against the name rules, with at most `max` characters.
fn check(text: &str, max: usize) -> Result<(), ParseNameError> {
    let bytes = text.as_bytes();
    let (Some(first), Some(last)) = (bytes.first(), bytes.last()) else {
        return Err(ParseNameError::Empty);
    };
    for byte in bytes {
        match byte {
            b'a'..=b'z' | b'0'..=b'9' | b'-' => {}
            b'A'..=b'Z' => return Err(ParseNameError::Uppercase),
            _ => return Err(ParseNameError::InvalidCharacter),
        }
    }
    if !first.is_ascii_lowercase() {
        return Err(ParseNameError::StartsWithNonLetter);
    }
    if *last == b'-' {
        return Err(ParseNameError::EndsWithHyphen);
    }
    if text.contains("--") {
        return Err(ParseNameError::DoubleHyphen);
    }
    // Every byte is ASCII by now, so bytes and characters agree.
    if bytes.len() > max {
        return Err(ParseNameError::TooLong { max });
    }
    Ok(())
}

/// Declares one name type. Every type follows the same rules; only the
/// longest name allowed and the documentation differ.
macro_rules! define_name {
    (
        $(#[$doc:meta])* $name:ident,
        max = $max:expr,
        reserved = [$($reserved:literal),*],
        expecting = $expecting:literal
    ) => {
        $(#[$doc])*
        #[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(Box<str>);

        impl $name {
            /// The most characters this name may have.
            pub const MAX_LEN: usize = $max;

            /// Names this kind may not take.
            pub const RESERVED: &'static [&'static str] = &[$($reserved),*];

            /// The name as text.
            #[must_use]
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, concat!(stringify!($name), "({:?})"), self.0)
            }
        }

        impl FromStr for $name {
            type Err = ParseNameError;

            fn from_str(text: &str) -> Result<Self, Self::Err> {
                check(text, Self::MAX_LEN)?;
                if Self::RESERVED.contains(&text) {
                    return Err(ParseNameError::Reserved);
                }
                Ok(Self(text.into()))
            }
        }

        impl serde::Serialize for $name {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str(&self.0)
            }
        }

        impl<'de> serde::Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                crate::text::deserialize(deserializer, $expecting)
            }
        }
    };
}

define_name! {
    /// The name a user gives an API token, to tell their tokens apart.
    TokenName,
    max = 63,
    reserved = [],
    expecting = "a token name"
}

define_name! {
    /// The name a user gives a passkey, to tell their passkeys apart.
    PasskeyName,
    max = 63,
    reserved = [],
    expecting = "a passkey name"
}

define_name! {
    /// The name of a project, which groups environments and apps.
    ProjectName,
    max = 63,
    reserved = [],
    expecting = "a project name"
}

define_name! {
    /// The name of an environment within a project, such as `production`.
    EnvironmentName,
    max = 63,
    reserved = [],
    expecting = "an environment name"
}

define_name! {
    /// The name of a server: the main server or a worker.
    ServerName,
    max = 63,
    reserved = [],
    expecting = "a server name"
}

define_name! {
    /// The name of an app.
    ///
    /// At most 29 characters, because the app runs as the Linux user
    /// `rk-<app>` and Linux user names have at most 32.
    AppName,
    max = 29,
    reserved = [],
    expecting = "an app name"
}

define_name! {
    /// The name of a managed database (ADR 0062).
    ///
    /// At most 26 characters, because its identity on the server is
    /// `db-<name>`, which is at most as long as an app name.
    DatabaseName,
    max = 26,
    reserved = [],
    expecting = "a database name"
}

impl DatabaseName {
    /// What the database is called on its server: the helper builds its
    /// Linux user and unit from this, as it does for an app.
    ///
    /// # Errors
    ///
    /// None for a name that parsed; the error is that of [`AppName`].
    pub fn identity(&self) -> Result<AppName, ParseNameError> {
        format!("db-{}", self.as_str()).parse()
    }
}

define_name! {
    /// The name a user signs in with.
    ///
    /// The same rules as every other name, and at most 32 characters, like
    /// a Linux user name. It has no `:`, so it is safe as a TOTP account
    /// label. `rakitrad` and `root` are reserved: Rakitra writes them as
    /// audit actors, so no user may pass for it there.
    Username,
    max = 32,
    reserved = ["rakitrad", "root"],
    expecting = "a username"
}

define_name! {
    /// The name of a connection from an app, unique in that app (ADR 0049).
    ///
    /// It becomes the env var `RAKITRA_CONNECT_<NAME>`, so it is short.
    ConnectionName,
    max = 32,
    reserved = [],
    expecting = "a connection name"
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn app(text: &str) -> Result<AppName, ParseNameError> {
        text.parse()
    }

    #[test]
    fn accepts_lowercase_letters_digits_and_single_hyphens() {
        for text in ["a", "web", "api-v2", "a1", "my-app-2", "z9-z9"] {
            let name = app(text).unwrap();
            assert_eq!(name.as_str(), text);
            assert_eq!(name.to_string(), text);
            assert_eq!(AsRef::<str>::as_ref(&name), text);
        }
    }

    #[test]
    fn every_kind_reads_back_as_the_text_it_was_parsed_from() {
        let project: ProjectName = "shop".parse().unwrap();
        let environment: EnvironmentName = "production".parse().unwrap();

        assert_eq!(
            [project.as_str(), environment.as_str()],
            ["shop", "production"]
        );
        assert_eq!(
            [AsRef::<str>::as_ref(&project), environment.as_ref()],
            ["shop", "production"]
        );
        assert_eq!(
            [project.to_string(), environment.to_string()],
            ["shop", "production"]
        );
        assert_eq!(
            [
                serde_json::to_string(&project).unwrap(),
                serde_json::to_string(&environment).unwrap()
            ],
            ["\"shop\"", "\"production\""]
        );
        let environment_back: EnvironmentName = serde_json::from_str("\"production\"").unwrap();
        assert_eq!(environment_back, environment);

        let server: ServerName = "worker-a".parse().unwrap();
        assert_eq!(server.as_str(), "worker-a");
        assert_eq!(AsRef::<str>::as_ref(&server), "worker-a");
        assert_eq!(server.to_string(), "worker-a");
        assert_eq!(format!("{server:?}"), "ServerName(\"worker-a\")");
        assert_eq!(serde_json::to_string(&server).unwrap(), "\"worker-a\"");
        assert_eq!(
            serde_json::from_str::<ServerName>("\"worker-a\"").unwrap(),
            server
        );
        assert_eq!(
            serde_json::from_str::<ServerName>("1")
                .unwrap_err()
                .to_string(),
            "invalid type: integer `1`, expected a server name at line 1 column 1"
        );
        assert_eq!(
            "a".repeat(64).parse::<ServerName>(),
            Err(ParseNameError::TooLong { max: 63 })
        );
    }

    #[test]
    fn each_kind_has_its_own_limit() {
        assert_eq!(AppName::MAX_LEN, 29);
        assert_eq!(ProjectName::MAX_LEN, 63);
        assert_eq!(EnvironmentName::MAX_LEN, 63);
        assert_eq!(ServerName::MAX_LEN, 63);
        assert_eq!(Username::MAX_LEN, 32);
        assert!("a".repeat(32).parse::<Username>().is_ok());
        assert_eq!(
            "a".repeat(33).parse::<Username>(),
            Err(ParseNameError::TooLong { max: 32 })
        );
        assert_eq!(
            "ops:admin".parse::<Username>(),
            Err(ParseNameError::InvalidCharacter)
        );
        for reserved in ["rakitrad", "root"] {
            assert_eq!(reserved.parse::<Username>(), Err(ParseNameError::Reserved));
            assert!(reserved.parse::<AppName>().is_ok(), "{reserved}");
        }
        assert!("rakitrad-ops".parse::<Username>().is_ok());
        assert_eq!(ParseNameError::Reserved.to_string(), "name is reserved");
        // `rk-` and the app name fit a Linux user name.
        assert!("rk-".len().checked_add(AppName::MAX_LEN) <= Some(32));
    }

    #[test]
    fn length_is_checked_at_the_limit_and_one_past_it() {
        let at = |n| "a".repeat(n);
        assert!(app(&at(29)).is_ok());
        assert_eq!(app(&at(30)), Err(ParseNameError::TooLong { max: 29 }));
        assert!(at(63).parse::<ProjectName>().is_ok());
        assert_eq!(
            at(64).parse::<ProjectName>(),
            Err(ParseNameError::TooLong { max: 63 })
        );
        assert!(at(63).parse::<EnvironmentName>().is_ok());
        assert_eq!(
            at(64).parse::<EnvironmentName>(),
            Err(ParseNameError::TooLong { max: 63 })
        );
    }

    #[test]
    fn rejects_each_broken_rule_with_its_own_error() {
        let cases = [
            ("", ParseNameError::Empty),
            ("Web", ParseNameError::Uppercase),
            ("weB", ParseNameError::Uppercase),
            ("web_app", ParseNameError::InvalidCharacter),
            ("web.app", ParseNameError::InvalidCharacter),
            ("web app", ParseNameError::InvalidCharacter),
            ("1web", ParseNameError::StartsWithNonLetter),
            ("-web", ParseNameError::StartsWithNonLetter),
            ("-", ParseNameError::StartsWithNonLetter),
            ("web-", ParseNameError::EndsWithHyphen),
            ("web--app", ParseNameError::DoubleHyphen),
            ("xn--web", ParseNameError::DoubleHyphen),
        ];
        for (text, error) in cases {
            assert_eq!(app(text), Err(error), "{text:?}");
        }
    }

    #[test]
    fn rejects_weird_text() {
        let cases = [
            " web",
            "web ",
            "web\n",
            "web\r\nx",
            "web\0",
            "web\t",
            // Cyrillic а, a homoglyph of a.
            "wеb",
            "wéb",
            "web\u{200b}",
            "web\u{202e}",
            "\u{feff}web",
            "we\u{301}b",
            "web😀",
            "$(id)",
            "web;ls",
            "../web",
            "web/..",
            "%2e%2e",
        ];
        for text in cases {
            assert_eq!(app(text), Err(ParseNameError::InvalidCharacter), "{text:?}");
        }
        for sample in rakitra_testkit::strategy::WEIRD {
            assert!(app(sample).is_err(), "{sample:?}");
        }
    }

    #[test]
    fn rejects_huge_input_without_trouble() {
        let huge = "a".repeat(10_000_000);
        assert_eq!(app(&huge), Err(ParseNameError::TooLong { max: 29 }));
    }

    #[test]
    fn character_errors_win_over_length() {
        // A long name with a bad character is about the character: fixing
        // the length alone would not make it valid.
        let text = format!("{}_", "a".repeat(40));
        assert_eq!(app(&text), Err(ParseNameError::InvalidCharacter));
    }

    #[test]
    fn debug_shows_the_kind_and_the_name() {
        assert_eq!(format!("{:?}", app("web").unwrap()), "AppName(\"web\")");
        assert_eq!(
            format!("{:?}", "shop".parse::<ProjectName>().unwrap()),
            "ProjectName(\"shop\")"
        );
        assert_eq!(
            format!("{:?}", "production".parse::<EnvironmentName>().unwrap()),
            "EnvironmentName(\"production\")"
        );
    }

    #[test]
    fn names_order_like_their_text() {
        let mut names = ["b", "a-b", "a", "a1"].map(|text| app(text).unwrap());
        names.sort();
        assert_eq!(names.map(|name| name.to_string()), ["a", "a-b", "a1", "b"]);
    }

    #[test]
    fn error_messages_are_lowercase_and_never_echo_input() {
        let messages = [
            ParseNameError::Empty,
            ParseNameError::Uppercase,
            ParseNameError::InvalidCharacter,
            ParseNameError::StartsWithNonLetter,
            ParseNameError::EndsWithHyphen,
            ParseNameError::DoubleHyphen,
            ParseNameError::TooLong { max: 29 },
        ]
        .map(|error| error.to_string());

        assert_eq!(
            messages,
            [
                "name is empty",
                "name has uppercase letters; names are lowercase",
                "name may only contain a-z, 0-9 and -",
                "name must start with a letter a-z",
                "name must not end with -",
                "name must not contain --",
                "name is longer than 29 characters",
            ]
        );
    }

    #[test]
    fn serializes_as_a_json_string() {
        assert_eq!(
            serde_json::to_string(&app("web").unwrap()).unwrap(),
            "\"web\""
        );
    }

    #[test]
    fn deserializes_from_borrowed_and_owned_strings() {
        let expected = app("web").unwrap();

        let borrowed: AppName = serde_json::from_str("\"web\"").unwrap();
        let owned: AppName =
            serde_json::from_value(serde_json::Value::String("web".to_owned())).unwrap();
        let streamed: AppName = serde_json::from_reader(&b"\"web\""[..]).unwrap();

        assert_eq!(
            [borrowed, owned, streamed],
            [expected.clone(), expected.clone(), expected]
        );
    }

    #[test]
    fn deserialize_reports_why_a_name_is_invalid() {
        let error = serde_json::from_str::<AppName>("\"Web\"").unwrap_err();
        assert_eq!(
            error.to_string(),
            "name has uppercase letters; names are lowercase at line 1 column 5"
        );
        let error = serde_json::from_str::<ProjectName>("\"\"").unwrap_err();
        assert_eq!(error.to_string(), "name is empty at line 1 column 2");
    }

    #[test]
    fn deserialize_rejects_non_strings_naming_the_kind() {
        let cases = [
            (
                serde_json::from_str::<AppName>("1").unwrap_err(),
                "an app name",
            ),
            (
                serde_json::from_str::<ProjectName>("1").unwrap_err(),
                "a project name",
            ),
            (
                serde_json::from_str::<EnvironmentName>("1").unwrap_err(),
                "an environment name",
            ),
        ];
        for (error, expecting) in cases {
            assert_eq!(
                error.to_string(),
                format!("invalid type: integer `1`, expected {expecting} at line 1 column 1")
            );
        }
    }

    proptest! {
        #[test]
        fn every_name_the_rules_allow_is_accepted(text in "[a-z]([a-z0-9]|-[a-z0-9]){0,14}") {
            let name = app(&text).unwrap();
            prop_assert_eq!(name.as_str(), text.as_str());
            let json = serde_json::to_string(&name).unwrap();
            prop_assert_eq!(serde_json::from_str::<AppName>(&json).unwrap(), name);
        }

        #[test]
        fn accepted_text_follows_every_rule(text in "[a-zA-Z0-9_. -]{0,40}|\\PC{0,40}") {
            if let Ok(name) = app(&text) {
                prop_assert_eq!(name.as_str(), text.as_str());
                prop_assert!(text.len() <= AppName::MAX_LEN);
                prop_assert!(text.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'));
                prop_assert!(text.starts_with(|c: char| c.is_ascii_lowercase()));
                prop_assert!(!text.ends_with('-'));
                prop_assert!(!text.contains("--"));
            }
        }

        #[test]
        fn length_is_counted_in_characters_of_valid_names(text in rakitra_testkit::strategy::around(AppName::MAX_LEN)) {
            if let Ok(name) = app(&text) {
                prop_assert!(name.as_str().len() <= AppName::MAX_LEN);
            }
        }

        #[test]
        fn weird_text_is_refused_or_kept_as_is(text in rakitra_testkit::strategy::weird_text()) {
            if let Ok(name) = text.parse::<ProjectName>() {
                prop_assert_eq!(name.as_str(), text.as_str());
            }
        }
    }
}
