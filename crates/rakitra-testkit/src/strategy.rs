//! Proptest strategies for the weird-input catalogue in
//! docs/dev/testing.md (`Teks & string`).

use proptest::prelude::*;

/// Text from the catalogue that breaks naive parsers and displays: empty
/// and blank text, line breaks, control and invisible characters, text
/// direction overrides, combining marks, homoglyphs, shell and template
/// syntax, and encoded traversal.
pub const WEIRD: &[&str] = &[
    "",
    " ",
    "   ",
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
    "\u{200c}",
    "\u{200d}",
    "\u{2060}",
    "\u{202e}",
    "\u{2066}",
    "\u{fffd}",
    "\u{10ffff}",
    "👨\u{200d}👩\u{200d}👧",
    "e\u{301}",
    "\u{e9}",
    "\u{430}",
    "\u{456}",
    "`id`",
    "$(id)",
    "; rm -rf /",
    "| cat",
    "&& true",
    "'",
    "\"",
    "{}",
    "%s",
    "${HOME}",
    "%2e%2e%2f",
    "%252e%252e",
    "../",
    "\\",
];

/// Text that is now plain, now taken from [`WEIRD`], now plain text with a
/// [`WEIRD`] piece put in front, inside or behind it.
pub fn weird_text() -> impl Strategy<Value = String> {
    let piece = proptest::sample::select(WEIRD).prop_map(str::to_owned);
    prop_oneof![
        any::<String>(),
        piece.clone(),
        (any::<String>(), piece, any::<String>(), 0..3_u8).prop_map(
            |(head, piece, tail, place)| match place {
                0 => format!("{piece}{head}"),
                1 => format!("{head}{piece}{tail}"),
                _ => format!("{head}{piece}"),
            }
        ),
    ]
}

/// Text whose length in bytes is `limit - 1`, `limit` or `limit + 1`,
/// written with one- to four-byte characters, so a check that counts
/// characters instead of bytes, or splits a character, is caught.
pub fn around(limit: usize) -> impl Strategy<Value = String> {
    let lengths = [limit.saturating_sub(1), limit, limit.saturating_add(1)];
    (
        proptest::sample::select(lengths.to_vec()),
        proptest::sample::select(vec!['a', 'é', '€', '😀']),
    )
        .prop_map(|(length, wide)| of_length(length, wide))
}

/// `length` bytes: as many `wide` characters as fit, then ASCII.
fn of_length(length: usize, wide: char) -> String {
    let count = length.checked_div(wide.len_utf8()).unwrap_or(0);
    let mut text: String = std::iter::repeat_n(wide, count).collect();
    let rest = length.saturating_sub(text.len());
    text.extend(std::iter::repeat_n('a', rest));
    text
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::collections::HashSet;

    use proptest::strategy::ValueTree;
    use proptest::test_runner::TestRunner;

    use super::*;

    #[test]
    fn weird_covers_the_catalogue() {
        let all = WEIRD.concat();
        for (what, c) in [
            ("a null byte", '\0'),
            ("a carriage return", '\r'),
            ("a right-to-left override", '\u{202e}'),
            ("a zero-width space", '\u{200b}'),
            ("a zero-width joiner", '\u{200d}'),
            ("a byte order mark", '\u{feff}'),
            ("a combining acute accent", '\u{301}'),
            ("a Cyrillic homoglyph of a", '\u{430}'),
            ("a line separator", '\u{2028}'),
            ("the last code point", '\u{10ffff}'),
        ] {
            assert!(all.contains(c), "{what}");
        }
        assert!(WEIRD.contains(&""));
        assert!(WEIRD.contains(&"$(id)"));
        assert!(WEIRD.contains(&"%252e%252e"));
    }

    #[test]
    fn weird_text_draws_every_sample_plain_and_mixed() {
        let mut runner = TestRunner::deterministic();
        let strategy = weird_text();
        let mut drawn = HashSet::new();
        let mut mixed = 0_u32;
        for _ in 0..4000 {
            let text = strategy.new_tree(&mut runner).unwrap().current();
            if !WEIRD.contains(&text.as_str())
                && WEIRD
                    .iter()
                    .any(|piece| !piece.is_empty() && text.contains(piece))
            {
                mixed = mixed.saturating_add(1);
            }
            drawn.insert(text);
        }

        let missing: Vec<_> = WEIRD.iter().filter(|w| !drawn.contains(**w)).collect();
        assert!(missing.is_empty(), "never drawn: {missing:?}");
        assert!(mixed > 100, "only {mixed} mixed texts");
    }

    #[test]
    fn around_writes_every_length_and_width_at_the_limit() {
        let mut runner = TestRunner::deterministic();
        let strategy = around(256);
        let mut seen = HashSet::new();
        for _ in 0..2000 {
            let text = strategy.new_tree(&mut runner).unwrap().current();
            let widest = text.chars().map(char::len_utf8).max().unwrap_or(1);
            seen.insert((text.len(), widest));
        }

        for length in [255, 256, 257] {
            for width in 1..=4 {
                assert!(
                    seen.contains(&(length, width)),
                    "{length} bytes, {width}-byte characters"
                );
            }
        }
        assert_eq!(seen.len(), 12);
    }

    #[test]
    fn around_zero_never_goes_below_zero() {
        let mut runner = TestRunner::deterministic();
        let strategy = around(0);
        let mut lengths = HashSet::new();
        for _ in 0..200 {
            lengths.insert(strategy.new_tree(&mut runner).unwrap().current().len());
        }

        assert_eq!(lengths, HashSet::from([0, 1]));
    }

    #[test]
    fn of_length_fills_with_ascii_after_the_wide_characters() {
        assert_eq!(of_length(0, '😀'), "");
        assert_eq!(of_length(3, '😀'), "aaa");
        assert_eq!(of_length(5, '😀'), "😀a");
        assert_eq!(of_length(7, '€'), "€€a");
        assert_eq!(of_length(4, 'é'), "éé");
        assert_eq!(of_length(2, 'a'), "aa");
    }
}
