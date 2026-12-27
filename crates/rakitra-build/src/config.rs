//! `rakitra.toml`, the optional file at the top of a source that says what
//! kind of project it is and how to start it (ADR 0013).
//!
//! The file is untrusted. Unknown keys are refused, not ignored, so that a
//! typo or a key whose feature has not come yet never looks as if it took
//! effect. Errors name the line and column, never the rejected value.

use serde::Deserialize;

/// The file's name at the top of the source.
pub(crate) const CONFIG_FILE: &str = "rakitra.toml";

/// The largest `rakitra.toml` read.
pub(crate) const MAX_CONFIG: u64 = 64 * 1024;

/// The most words a start command has: the program and 64 arguments, the
/// most the `releases` table keeps.
pub(crate) const MAX_START_WORDS: usize = 65;

/// The most bytes in all the words of a start command. Escaped as JSON it
/// stays well inside one 64 KiB helper frame.
pub(crate) const MAX_START_BYTES: usize = 8 * 1024;

/// The whole file. Every table is optional: an empty file is the same as
/// none.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Config {
    /// `[app]`.
    #[serde(default)]
    pub(crate) app: AppTable,
    /// `[node]`, only for a Node project.
    pub(crate) node: Option<NodeTable>,
    /// `[go]`, only for a Go project.
    pub(crate) go: Option<GoTable>,
    /// `[static]`, only for a static site.
    #[serde(rename = "static")]
    pub(crate) static_site: Option<StaticTable>,
    /// `[healthcheck]`, only for a project that runs a process.
    pub(crate) healthcheck: Option<HealthTable>,
    /// `[container]`, only for a container app built from its source (ADR
    /// 0045, amendment 1.4). Such an app takes no other table.
    pub(crate) container: Option<ContainerTable>,
}

/// `[container]`.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ContainerTable {
    /// The Dockerfile, a path inside the source; `Dockerfile` by default.
    pub(crate) dockerfile: Option<String>,
}

/// `[app]`.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AppTable {
    /// The kind of project, or `auto` to detect it.
    #[serde(default)]
    pub(crate) build: BuildKind,
    /// The start command, replacing the detected one.
    pub(crate) start: Option<StartValue>,
}

/// `[app] build`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum BuildKind {
    /// Detected from the source's files (ADR 0012).
    #[default]
    Auto,
    /// Node, built with npm.
    Node,
    /// Go.
    Go,
    /// A finished program, copied as it is.
    Binary,
    /// Files served as they are.
    Static,
}

/// `[app] start`: a line split at spaces, or the words themselves.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub(crate) enum StartValue {
    /// `start = "node dist/server.js"`.
    Line(String),
    /// `start = ["bin/server", "--mode", "prod"]`.
    Words(Vec<String>),
}

/// `[node]`.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NodeTable {
    /// The Node version, a range as in `engines.node`.
    pub(crate) version: Option<String>,
    /// Whether `npm run build` runs; by default when there is a `build`
    /// script.
    pub(crate) run_build: Option<bool>,
}

/// `[go]`.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct GoTable {
    /// The main package, such as `cmd/api`.
    pub(crate) package: Option<String>,
}

/// `[static]`.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StaticTable {
    /// The folder served, a path inside the source; the source itself by
    /// default.
    pub(crate) dir: Option<String>,
}

/// `[healthcheck]` (ADR 0021).
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct HealthTable {
    /// The path asked for over HTTP; without one, a connection is enough.
    pub(crate) path: Option<String>,
}

/// Why `rakitra.toml` was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConfigError {
    /// Not TOML, or not this schema: where, counted from 1, or 0 when not
    /// known.
    Invalid {
        /// The line.
        line: usize,
        /// The column, in characters.
        column: usize,
    },
    /// A start line with a quote or a backslash, which would be read
    /// differently than a shell reads it.
    StartQuoted,
    /// A start command with no word, or more than [`MAX_START_WORDS`].
    StartLength,
    /// A start command of more than [`MAX_START_BYTES`].
    StartTooLong,
}

/// Parses `rakitra.toml`.
pub(crate) fn parse(bytes: &[u8]) -> Result<Config, ConfigError> {
    let text = std::str::from_utf8(bytes).map_err(|error| {
        let (line, column) = position(bytes, error.valid_up_to());
        ConfigError::Invalid { line, column }
    })?;
    toml::from_str(text).map_err(|error| {
        let (line, column) = error
            .span()
            .map_or((0, 0), |span| position(text.as_bytes(), span.start));
        ConfigError::Invalid { line, column }
    })
}

/// The line and column, both from 1, of byte `at` in `bytes`; columns count
/// characters.
fn position(bytes: &[u8], at: usize) -> (usize, usize) {
    let before = bytes.get(..at).unwrap_or(bytes);
    let line_start = before
        .iter()
        .rposition(|&b| b == b'\n')
        .map_or(0, |newline| newline.saturating_add(1));
    // One more piece than there are newlines: the line, counted from 1.
    let line = before.split(|&b| b == b'\n').count();
    let column = String::from_utf8_lossy(before.get(line_start..).unwrap_or_default())
        .chars()
        .count()
        .saturating_add(1);
    (line, column)
}

impl StartValue {
    /// The words: a line split at ASCII whitespace, or the array as it is.
    pub(crate) fn words(&self) -> Result<Vec<&str>, ConfigError> {
        let words: Vec<&str> = match self {
            Self::Line(line) => {
                if line.contains(['"', '\'', '\\']) {
                    return Err(ConfigError::StartQuoted);
                }
                line.split_ascii_whitespace().collect()
            }
            Self::Words(words) => words.iter().map(String::as_str).collect(),
        };
        if words.is_empty() || words.len() > MAX_START_WORDS {
            return Err(ConfigError::StartLength);
        }
        if words.iter().map(|word| word.len()).sum::<usize>() > MAX_START_BYTES {
            return Err(ConfigError::StartTooLong);
        }
        Ok(words)
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    fn parsed(text: &str) -> Config {
        parse(text.as_bytes()).unwrap()
    }

    fn refused(text: &str) -> ConfigError {
        parse(text.as_bytes()).unwrap_err()
    }

    #[test]
    fn the_whole_schema_is_read() {
        let config = parsed(
            r#"
[app]
build = "node"
start = "node dist/server.js"

[node]
version = "22"
run_build = false

[go]
package = "cmd/api"

[healthcheck]
path = "/health"

[container]
dockerfile = "docker/Dockerfile"
"#,
        );
        assert_eq!(config.app.build, BuildKind::Node);
        assert_eq!(
            config.app.start.unwrap().words().unwrap(),
            ["node", "dist/server.js"]
        );
        let node = config.node.unwrap();
        assert_eq!(node.version.as_deref(), Some("22"));
        assert_eq!(node.run_build, Some(false));
        assert_eq!(config.go.unwrap().package.as_deref(), Some("cmd/api"));
        assert_eq!(config.healthcheck.unwrap().path.as_deref(), Some("/health"));
    }

    #[test]
    fn an_empty_file_is_the_same_as_none() {
        for text in ["", "\n# only a comment\n", "[app]\n"] {
            let config = parsed(text);
            assert_eq!(config.app.build, BuildKind::Auto);
            assert!(config.app.start.is_none());
            assert!(config.node.is_none() && config.go.is_none());
        }
    }

    #[test]
    fn every_kind_is_read() {
        for (word, kind) in [
            ("auto", BuildKind::Auto),
            ("node", BuildKind::Node),
            ("go", BuildKind::Go),
            ("binary", BuildKind::Binary),
            ("static", BuildKind::Static),
        ] {
            assert_eq!(parsed(&format!("app.build = \"{word}\"")).app.build, kind);
        }
    }

    #[test]
    fn unknown_keys_and_kinds_are_refused_with_their_place() {
        // Keys from the 06-interfaces sketch whose features have not come.
        assert_eq!(
            refused("[app]\nbuild = \"go\"\nport = 3000\n"),
            ConfigError::Invalid { line: 3, column: 1 }
        );
        assert_eq!(
            refused("[resources]\nmemory = \"256M\"\n"),
            ConfigError::Invalid { line: 1, column: 2 }
        );
        assert!(matches!(
            refused("[app]\nbuild = \"rust\"\n"),
            ConfigError::Invalid { line: 2, .. }
        ));
        assert!(matches!(
            refused("[node]\nversion = \"22\"\nrun_buld = true\n"),
            ConfigError::Invalid { line: 3, .. }
        ));
        assert!(matches!(
            refused("[go]\npkg = \"x\"\n"),
            ConfigError::Invalid { line: 2, .. }
        ));
        assert!(matches!(
            refused("[healthcheck]\ninterval = 5\n"),
            ConfigError::Invalid { line: 2, .. }
        ));
    }

    #[test]
    fn wrong_types_and_broken_toml_are_refused() {
        for text in [
            "app = 1",
            "[app]\nbuild = 1",
            "[app]\nstart = 7",
            "[app]\nstart = [1, 2]",
            "[node]\nrun_build = \"yes\"",
            "[app\n",
            "[app]\n[app]\n",
            "a = \"unterminated",
        ] {
            assert!(
                matches!(refused(text), ConfigError::Invalid { line: 1.., .. }),
                "{text:?}"
            );
        }
    }

    #[test]
    fn invalid_utf8_names_its_place() {
        assert_eq!(
            parse(b"[app]\nbuild = \"\xff\"").unwrap_err(),
            ConfigError::Invalid {
                line: 2,
                column: 10
            }
        );
    }

    #[test]
    fn columns_count_characters_not_bytes() {
        assert_eq!(position("é = 1\nab".as_bytes(), 8), (2, 2));
        assert_eq!(position(b"abc", 0), (1, 1));
        // Past the end: the end.
        assert_eq!(position(b"ab", 9), (1, 3));
    }

    #[test]
    fn deep_nesting_is_refused_not_a_stack_overflow() {
        let text = format!("x = {}{}", "[".repeat(100_000), "]".repeat(100_000));
        assert!(matches!(refused(&text), ConfigError::Invalid { .. }));
    }

    #[test]
    fn a_start_line_is_split_at_spaces_and_an_array_kept() {
        let words = |value: StartValue| value.words().map(|w| w.join("|"));
        assert_eq!(
            words(StartValue::Line("  bin/server\t--mode  prod ".into())),
            Ok("bin/server|--mode|prod".into())
        );
        assert_eq!(
            words(StartValue::Words(vec![
                "bin/my server".into(),
                "a b".into()
            ])),
            Ok("bin/my server|a b".into())
        );
        // $VAR, ~ and globs are kept as typed: there is no shell.
        assert_eq!(
            words(StartValue::Line("app $HOME ~ *".into())),
            Ok("app|$HOME|~|*".into())
        );
    }

    #[test]
    fn a_start_line_with_quotes_or_a_backslash_is_refused() {
        for line in ["app \"a b\"", "app 'a b'", "app a\\ b"] {
            assert_eq!(
                StartValue::Line(line.into()).words(),
                Err(ConfigError::StartQuoted)
            );
        }
        // In an array they are plain characters.
        assert!(
            StartValue::Words(vec!["app".into(), "it's".into()])
                .words()
                .is_ok()
        );
    }

    #[test]
    fn a_start_command_has_one_to_65_words() {
        let line = |n: usize| StartValue::Line(vec!["w"; n].join(" "));
        assert_eq!(line(0).words(), Err(ConfigError::StartLength));
        assert_eq!(
            StartValue::Line(" \t ".into()).words(),
            Err(ConfigError::StartLength)
        );
        assert_eq!(
            StartValue::Words(Vec::new()).words(),
            Err(ConfigError::StartLength)
        );
        assert_eq!(line(1).words().unwrap().len(), 1);
        assert_eq!(line(65).words().unwrap().len(), 65);
        assert_eq!(line(66).words(), Err(ConfigError::StartLength));
        assert_eq!(
            StartValue::Words(vec!["w".into(); 66]).words(),
            Err(ConfigError::StartLength)
        );
    }

    #[test]
    fn a_start_command_has_at_most_8_kib() {
        let words = |sizes: &[usize]| {
            StartValue::Words(sizes.iter().map(|&size| "w".repeat(size)).collect())
        };
        assert!(words(&[MAX_START_BYTES]).words().is_ok());
        assert!(words(&[4096, 4096]).words().is_ok());
        assert_eq!(words(&[4096, 4097]).words(), Err(ConfigError::StartTooLong));
        assert_eq!(
            StartValue::Line("w".repeat(MAX_START_BYTES + 1)).words(),
            Err(ConfigError::StartTooLong)
        );
        // Whitespace between the words of a line does not count.
        let spaced = format!("{} {}", "w".repeat(4096), "w".repeat(4096));
        assert!(StartValue::Line(spaced).words().is_ok());
    }
}
