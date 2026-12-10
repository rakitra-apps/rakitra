//! Builds an audit event from arbitrary text in every field. Text that is
//! accepted is 1 to 256 bytes and holds nothing that breaks lines, hides
//! itself or reorders what a reader sees.

#![no_main]

use libfuzzer_sys::fuzz_target;
use rakitra_db::{MAX_AUDIT_TEXT_LEN, NewAuditEvent};

/// Characters no accepted text may hold, written out independently of the
/// check under test: line and paragraph separators, direction overrides
/// and isolates, and invisible marks.
const NEVER: &[char] = &[
    '\u{2028}', '\u{2029}', '\u{202a}', '\u{202b}', '\u{202c}', '\u{202d}', '\u{202e}',
    '\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}', '\u{200b}', '\u{200e}', '\u{200f}',
    '\u{2060}', '\u{feff}', '\u{00ad}',
];

fn acceptable(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= MAX_AUDIT_TEXT_LEN
        && !text.chars().any(|c| c.is_control() || NEVER.contains(&c))
}

fuzz_target!(|text: &str| {
    for built in [
        NewAuditEvent::new(text, "action", Some("target"), "source"),
        NewAuditEvent::new("actor", text, None, "source"),
        NewAuditEvent::new("actor", "action", Some(text), "source"),
        NewAuditEvent::new("actor", "action", None, text),
    ] {
        if built.is_ok() {
            assert!(acceptable(text), "{text:?}");
        }
    }
});
