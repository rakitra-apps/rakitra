//! What an app's env file holds (ADR 0015).
//!
//! systemd reads `EnvironmentFile=` with its own parser. Inside double
//! quotes a backslash before `\`, `"`, `` ` `` or `$` gives that
//! character, and every other character, a newline included, stands for
//! itself (systemd 238 and later). Each value is written that way, so it
//! reaches the app exactly as it was stored.

use anyhow::{Result, bail};
use secrecy::zeroize::Zeroizing;
use secrecy::{ExposeSecret as _, SecretString};

/// The bytes systemd reads a backslash before, inside double quotes.
const ESCAPED: &[u8] = b"\\\"`$";

/// The env file of `vars`: one `NAME="value"` line each, sorted by name.
///
/// The text is built in one buffer of exactly its size, never grown, so
/// no copy of the values is left behind in memory freed on the way; the
/// buffer is wiped when dropped. A value with a NUL is refused: systemd
/// would cut it short, and the API never stores one.
///
/// The names are [`rakitra_core::EnvVarName`]s for what an app was given,
/// or Rakitra's own constants, which that type refuses to the owner.
pub(crate) fn render<N: AsRef<str>>(vars: &[(N, SecretString)]) -> Result<Zeroizing<Vec<u8>>> {
    let mut sorted: Vec<_> = vars
        .iter()
        .map(|(name, value)| (name.as_ref(), value))
        .collect();
    sorted.sort_by_key(|(name, _)| *name);
    let mut size: usize = 0;
    for (name, value) in &sorted {
        let value = value.expose_secret().as_bytes();
        if value.contains(&0) {
            bail!("the value of {name} holds a NUL");
        }
        let escapes = value.iter().filter(|byte| ESCAPED.contains(byte)).count();
        // `NAME="` and `"\n` around the value. The database hands out at
        // most 1 MiB of env vars, so the sums stay far from overflowing.
        size = size
            .saturating_add(name.len())
            .saturating_add(value.len())
            .saturating_add(escapes)
            .saturating_add(4);
    }
    let mut text = Zeroizing::new(Vec::with_capacity(size));
    for (name, value) in sorted {
        text.extend_from_slice(name.as_bytes());
        text.extend_from_slice(b"=\"");
        for &byte in value.expose_secret().as_bytes() {
            if ESCAPED.contains(&byte) {
                text.push(b'\\');
            }
            text.push(byte);
        }
        text.extend_from_slice(b"\"\n");
    }
    Ok(text)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use rakitra_core::EnvVarName;

    use super::*;

    fn var(name: &str, value: &str) -> (EnvVarName, SecretString) {
        (name.parse().unwrap(), SecretString::from(value))
    }

    fn text(vars: &[(EnvVarName, SecretString)]) -> String {
        let rendered = render(vars).unwrap();
        // Exactly the size reserved: the buffer never grew.
        assert_eq!(rendered.len(), rendered.capacity());
        String::from_utf8(rendered.to_vec()).unwrap()
    }

    #[test]
    fn an_app_without_env_vars_gets_an_empty_file() {
        rakitra_testkit::log::init();
        assert_eq!(text(&[]), "");
    }

    #[test]
    fn each_var_is_one_quoted_line_sorted_by_name() {
        rakitra_testkit::log::init();
        let vars = [var("PORT_B", "2"), var("A", "1"), var("Z_", "")];

        assert_eq!(text(&vars), "A=\"1\"\nPORT_B=\"2\"\nZ_=\"\"\n");
    }

    #[test]
    fn what_systemd_reads_specially_is_escaped() {
        rakitra_testkit::log::init();
        let vars = [var("A", r#"\ " ` $HOME ${X}"#)];

        assert_eq!(text(&vars), "A=\"\\\\ \\\" \\` \\$HOME \\${X}\"\n");
    }

    #[test]
    fn other_characters_stand_for_themselves() {
        rakitra_testkit::log::init();
        let vars = [var(
            "A",
            "line one\nline two\r\t'single' #hash ;semi é 🦀 \\n",
        )];

        assert_eq!(
            text(&vars),
            "A=\"line one\nline two\r\t'single' #hash ;semi é 🦀 \\\\n\"\n"
        );
    }

    #[test]
    fn a_value_of_only_escapes_doubles_in_size() {
        rakitra_testkit::log::init();
        let value = "$".repeat(1000);
        let rendered = text(&[var("A", &value)]);

        assert_eq!(rendered.len(), "A=\"\"\n".len() + 2000);
    }

    #[test]
    fn a_value_with_a_nul_is_refused_without_showing_it() {
        rakitra_testkit::log::init();
        let error = render(&[var("A", "1"), var("TOKEN", "se\0cret")]).unwrap_err();

        let message = format!("{error:#}");
        assert_eq!(message, "the value of TOKEN holds a NUL");
    }
}
