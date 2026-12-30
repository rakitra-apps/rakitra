//! Validated values that go into the database.

use std::fmt;
use std::str::FromStr;

use rakitra_core::AuditEventId;

use crate::DbError;
use crate::grants::Need;
use crate::sessions::Keep;

/// The longest setting key, in bytes.
pub const MAX_SETTING_KEY_LEN: usize = 128;

/// The longest setting value, in bytes.
pub const MAX_SETTING_VALUE_LEN: usize = 64 * 1024;

/// The longest text field of an audit event, in bytes.
pub const MAX_AUDIT_TEXT_LEN: usize = 256;

/// A setting's name: lowercase ASCII letters, digits, `.`, `_` and `-`,
/// starting with a letter, at most [`MAX_SETTING_KEY_LEN`] bytes.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SettingKey(String);

impl SettingKey {
    /// The key as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for SettingKey {
    type Err = DbError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let invalid = |rule| DbError::Invalid {
            what: "setting key",
            rule,
        };
        if text.is_empty() || text.len() > MAX_SETTING_KEY_LEN {
            return Err(invalid("must be 1 to 128 bytes long"));
        }
        if !text.starts_with(|c: char| c.is_ascii_lowercase()) {
            return Err(invalid("must start with a lowercase letter"));
        }
        if !text
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
        {
            return Err(invalid("may only hold a-z, 0-9, '.', '_' and '-'"));
        }
        Ok(Self(text.to_owned()))
    }
}

impl fmt::Display for SettingKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// An audit event to record. Every text field is 1 to
/// [`MAX_AUDIT_TEXT_LEN`] bytes without control, formatting or
/// line-separating characters, so an entry cannot fake extra lines,
/// reorder its text or hide characters when it is shown or exported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewAuditEvent {
    pub(crate) actor: String,
    pub(crate) action: String,
    pub(crate) target: Option<String>,
    pub(crate) source: String,
}

impl NewAuditEvent {
    /// Who did `action` to `target`, and through which `source` (for
    /// example `socket`, `ssh` or an IP address).
    ///
    /// # Errors
    ///
    /// [`DbError::Invalid`] naming the field that breaks the rules above.
    pub fn new(
        actor: &str,
        action: &str,
        target: Option<&str>,
        source: &str,
    ) -> Result<Self, DbError> {
        Ok(Self {
            actor: audit_text("audit actor", actor)?,
            action: audit_text("audit action", action)?,
            target: target.map(|t| audit_text("audit target", t)).transpose()?,
            source: audit_text("audit source", source)?,
        })
    }
}

/// Who changes something, and through which source: the actor and source
/// of the audit event every change records. Both follow the rules of
/// [`NewAuditEvent`].
///
/// An actor may also act on a member's grants ([`Actor::requiring`]): then
/// each change is written only if the grants still give those roles inside
/// its transaction, or it is refused as [`DbError::NotFound`].
///
/// An actor may act through a session in sudo mode ([`Actor::in_sudo`]):
/// then each change it makes is written only if, inside its transaction,
/// that session is still good and in sudo mode, or it is refused with
/// [`DbError::SudoEnded`]. A sensitive change that waited past sudo mode,
/// or whose session was revoked meanwhile, does not go through.
#[derive(Debug, Clone)]
pub struct Actor {
    pub(crate) name: String,
    pub(crate) source: String,
    pub(crate) sudo: Option<Keep>,
    pub(crate) needs: Vec<Need>,
}

/// Actors are the same when they audit the same and act through the same
/// session, whatever clock it is read by.
impl PartialEq for Actor {
    fn eq(&self, other: &Self) -> bool {
        let session = |actor: &Self| actor.sudo.as_ref().map(|keep| keep.session);
        self.name == other.name
            && self.source == other.source
            && session(self) == session(other)
            && self.needs == other.needs
    }
}

impl Eq for Actor {}

impl Actor {
    /// This actor, acting through `session`, which must be in sudo mode
    /// when each of its changes is written.
    #[must_use]
    pub fn in_sudo(self, session: Keep) -> Self {
        Self {
            sudo: Some(session),
            ..self
        }
    }

    /// This actor, acting on a member's grant: `need` must still hold when
    /// each of its changes is written. Every need given must hold.
    #[must_use]
    pub fn requiring(mut self, need: Need) -> Self {
        self.needs.push(need);
        self
    }

    /// The needs given with [`Actor::requiring`].
    #[must_use]
    pub fn needs(&self) -> &[Need] {
        &self.needs
    }

    /// `name` acting through `source` (for example `socket`, `ssh` or an IP
    /// address).
    ///
    /// # Errors
    ///
    /// [`DbError::Invalid`] naming the field that breaks the rules.
    pub fn new(name: &str, source: &str) -> Result<Self, DbError> {
        Ok(Self {
            name: audit_text("audit actor", name)?,
            source: audit_text("audit source", source)?,
            sudo: None,
            needs: Vec::new(),
        })
    }
}

fn audit_text(what: &'static str, text: &str) -> Result<String, DbError> {
    if text.is_empty() || text.len() > MAX_AUDIT_TEXT_LEN {
        return Err(DbError::Invalid {
            what,
            rule: "must be 1 to 256 bytes long",
        });
    }
    if text.chars().any(forbidden) {
        return Err(DbError::Invalid {
            what,
            rule: "must not contain control, formatting or line-separating characters",
        });
    }
    Ok(text.to_owned())
}

/// Characters that would let stored text break lines, reorder what a
/// reader sees (Trojan Source) or hide inside a name: controls (Cc), the
/// line and paragraph separators (Zl, Zp), and the format characters (Cf,
/// Unicode 16) except the zero-width joiner and non-joiner that emoji and
/// several scripts need.
fn forbidden(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{00ad}'
                | '\u{0600}'..='\u{0605}'
                | '\u{061c}'
                | '\u{06dd}'
                | '\u{070f}'
                | '\u{0890}'..='\u{0891}'
                | '\u{08e2}'
                | '\u{180e}'
                | '\u{200b}'
                | '\u{200e}'..='\u{200f}'
                | '\u{2028}'..='\u{202e}'
                | '\u{2060}'..='\u{2064}'
                | '\u{2066}'..='\u{206f}'
                | '\u{feff}'
                | '\u{fff9}'..='\u{fffb}'
                | '\u{110bd}'
                | '\u{110cd}'
                | '\u{13430}'..='\u{1343f}'
                | '\u{1bca0}'..='\u{1bca3}'
                | '\u{1d173}'..='\u{1d17a}'
                | '\u{e0001}'
                | '\u{e0020}'..='\u{e007f}'
        )
}

/// An audit event as stored.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct AuditEvent {
    /// Its position in the log: later events have larger numbers.
    pub seq: i64,
    /// Its id.
    pub id: AuditEventId,
    /// When it was recorded, in Unix milliseconds.
    pub at_unix_ms: i64,
    /// Who acted.
    pub actor: String,
    /// What was done.
    pub action: String,
    /// What it was done to, if anything.
    pub target: Option<String>,
    /// Where the request came from.
    pub source: String,
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    fn rule(error: DbError) -> (&'static str, &'static str) {
        match error {
            DbError::Invalid { what, rule } => (what, rule),
            other => panic!("not invalid: {other:?}"),
        }
    }

    #[test]
    fn setting_keys_in_the_allowed_alphabet_parse() {
        for key in [
            "a",
            "panel.mode",
            "acme_email",
            "backup-retention-days",
            "x9",
        ] {
            let parsed: SettingKey = key.parse().unwrap();
            assert_eq!(parsed.as_str(), key);
            assert_eq!(parsed.to_string(), key);
        }
        let longest = "a".repeat(MAX_SETTING_KEY_LEN);
        assert_eq!(longest.parse::<SettingKey>().unwrap().as_str(), longest);
    }

    #[test]
    fn setting_keys_outside_the_rules_are_refused() {
        let length = ("setting key", "must be 1 to 128 bytes long");
        let start = ("setting key", "must start with a lowercase letter");
        let alphabet = ("setting key", "may only hold a-z, 0-9, '.', '_' and '-'");
        for (key, expected) in [
            (String::new(), length),
            ("a".repeat(MAX_SETTING_KEY_LEN + 1), length),
            ("Panel".to_owned(), start),
            ("9lives".to_owned(), start),
            (".hidden".to_owned(), start),
            ("é".to_owned(), start),
            ("panel mode".to_owned(), alphabet),
            ("panel/mode".to_owned(), alphabet),
            ("aB".to_owned(), alphabet),
            ("a\0".to_owned(), alphabet),
            ("aé".to_owned(), alphabet),
        ] {
            assert_eq!(
                rule(key.parse::<SettingKey>().unwrap_err()),
                expected,
                "{key:?}"
            );
        }
    }

    #[test]
    fn audit_events_with_valid_text_are_built() {
        let event =
            NewAuditEvent::new("owner", "settings.update", Some("panel.mode"), "socket").unwrap();
        let longest = "é".repeat(MAX_AUDIT_TEXT_LEN / 2);

        assert_eq!(event.actor, "owner");
        assert_eq!(event.action, "settings.update");
        assert_eq!(event.target.as_deref(), Some("panel.mode"));
        assert_eq!(event.source, "socket");
        assert_eq!(
            NewAuditEvent::new(&longest, "a", None, "b").unwrap().target,
            None
        );
        // Neighbours of the refused ranges, and text that needs them nearby.
        for text in [
            "\u{2027}",
            "\u{2010}",
            "\u{202f}",
            "\u{2065}",
            "\u{2070}",
            "\u{200c}",
            "\u{200a}",
            "\u{fffc}",
            "\u{e0080}",
            "\u{200d}",
            "\u{200d}x",
            "\u{061b}",
            "\u{061d}",
            "\u{2030}",
            "سلام",
            "👩\u{200d}💻",
            "Ünïcødé",
        ] {
            assert!(NewAuditEvent::new(text, "a", None, "b").is_ok(), "{text:?}");
        }
    }

    #[test]
    fn audit_text_outside_the_rules_is_refused_by_field() {
        let long = "x".repeat(MAX_AUDIT_TEXT_LEN + 1);
        let length = "must be 1 to 256 bytes long";
        let control = "must not contain control, formatting or line-separating characters";
        for (args, expected) in [
            (["", "a", "t", "s"], ("audit actor", length)),
            (["a", &long, "t", "s"], ("audit action", length)),
            (["a", "a", "", "s"], ("audit target", length)),
            (["a", "a", "t", ""], ("audit source", length)),
            (["a\nforged line", "a", "t", "s"], ("audit actor", control)),
            (["a", "a\r", "t", "s"], ("audit action", control)),
            (["a", "a", "t\u{1b}[31m", "s"], ("audit target", control)),
            (["a", "a", "t", "s\u{85}"], ("audit source", control)),
            (["a", "a", "t", "s\u{7f}"], ("audit source", control)),
            (["a\u{2028}b", "a", "t", "s"], ("audit actor", control)),
            (["a", "a\u{2029}", "t", "s"], ("audit action", control)),
            (
                ["a", "a", "\u{202e}gpj.exe", "s"],
                ("audit target", control),
            ),
            (["a", "a", "t\u{2066}", "s"], ("audit target", control)),
            (["a", "a", "t\u{2069}", "s"], ("audit target", control)),
            (["a", "a", "t\u{202a}", "s"], ("audit target", control)),
            (["a\u{200e}", "a", "t", "s"], ("audit actor", control)),
            (["a\u{200f}", "a", "t", "s"], ("audit actor", control)),
            (["a\u{061c}", "a", "t", "s"], ("audit actor", control)),
            (["own\u{200b}er", "a", "t", "s"], ("audit actor", control)),
            (["a\u{00ad}", "a", "t", "s"], ("audit actor", control)),
            (["a\u{2060}", "a", "t", "s"], ("audit actor", control)),
            (["a\u{2064}", "a", "t", "s"], ("audit actor", control)),
            (["a\u{206f}", "a", "t", "s"], ("audit actor", control)),
            (["a\u{feff}", "a", "t", "s"], ("audit actor", control)),
            (["a\u{fffb}", "a", "t", "s"], ("audit actor", control)),
            (["a\u{0605}", "a", "t", "s"], ("audit actor", control)),
            (["a\u{180e}", "a", "t", "s"], ("audit actor", control)),
            (["a\u{e0001}", "a", "t", "s"], ("audit actor", control)),
            (["a\u{e007f}", "a", "t", "s"], ("audit actor", control)),
            (["a\u{1d173}", "a", "t", "s"], ("audit actor", control)),
        ] {
            let [actor, action, target, source] = args;
            let error = NewAuditEvent::new(actor, action, Some(target), source).unwrap_err();
            assert_eq!(rule(error), expected, "{args:?}");
        }
    }

    /// The catalogue samples audit text must refuse: empty text, controls,
    /// line breaks, and invisible or reordering format characters. Written
    /// out here rather than derived from `forbidden`.
    const REFUSED_AUDIT_SAMPLES: &[&str] = &[
        "",
        "\n",
        "\r\n",
        "\r",
        "\t",
        "\0",
        "\u{1}",
        "\u{1b}[31m",
        "\u{7f}",
        "\u{85}",
        "\u{2028}",
        "\u{2029}",
        "\u{feff}",
        "\u{200b}",
        "\u{2060}",
        "\u{202e}",
        "\u{2066}",
    ];

    #[test]
    fn audit_text_refuses_exactly_the_hidden_and_breaking_samples() {
        for sample in rakitra_testkit::strategy::WEIRD {
            let accepted = NewAuditEvent::new(sample, "a", None, "s").is_ok();
            assert_eq!(
                accepted,
                !REFUSED_AUDIT_SAMPLES.contains(sample),
                "{sample:?}"
            );
        }
    }

    #[test]
    fn no_weird_sample_is_a_setting_key() {
        for sample in rakitra_testkit::strategy::WEIRD {
            assert!(sample.parse::<SettingKey>().is_err(), "{sample:?}");
        }
    }

    proptest::proptest! {
        #[test]
        fn audit_text_length_is_counted_in_bytes(text in rakitra_testkit::strategy::around(MAX_AUDIT_TEXT_LEN)) {
            let accepted = NewAuditEvent::new(&text, "a", None, "s").is_ok();
            proptest::prop_assert_eq!(accepted, text.len() <= MAX_AUDIT_TEXT_LEN);
        }

        #[test]
        fn setting_key_length_is_counted_in_bytes(text in rakitra_testkit::strategy::around(MAX_SETTING_KEY_LEN)) {
            let accepted = text.parse::<SettingKey>().is_ok();
            proptest::prop_assert_eq!(
                accepted,
                text.len() <= MAX_SETTING_KEY_LEN && text.bytes().all(|b| b == b'a')
            );
        }

        #[test]
        fn accepted_audit_text_has_nothing_hidden_or_breaking(text in rakitra_testkit::strategy::weird_text()) {
            if NewAuditEvent::new(&text, "a", None, "s").is_ok() {
                proptest::prop_assert!(!text.is_empty() && text.len() <= MAX_AUDIT_TEXT_LEN);
                proptest::prop_assert!(!text.chars().any(char::is_control));
                for sample in REFUSED_AUDIT_SAMPLES.iter().filter(|s| !s.is_empty()) {
                    proptest::prop_assert!(!text.contains(sample), "{sample:?}");
                }
            }
        }

        #[test]
        fn accepted_setting_keys_stay_in_the_alphabet(text in rakitra_testkit::strategy::weird_text()) {
            if let Ok(key) = text.parse::<SettingKey>() {
                proptest::prop_assert_eq!(key.as_str(), text.as_str());
                proptest::prop_assert!(text.starts_with(|c: char| c.is_ascii_lowercase()));
                proptest::prop_assert!(text.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b)));
            }
        }
    }
}
