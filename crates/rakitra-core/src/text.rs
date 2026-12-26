//! Serde support shared by the types that are parsed from text.

use std::fmt;
use std::marker::PhantomData;
use std::str::FromStr;

/// Deserializes a `T` from a string through its [`FromStr`], so serde
/// accepts exactly what parsing accepts and reports why it refused.
pub(crate) fn deserialize<'de, D, T>(
    deserializer: D,
    expecting: &'static str,
) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: FromStr,
    T::Err: fmt::Display,
{
    deserializer.deserialize_str(ParseVisitor {
        expecting,
        parsed: PhantomData,
    })
}

/// Parses borrowed and owned strings alike, without copying them first.
struct ParseVisitor<T> {
    expecting: &'static str,
    parsed: PhantomData<fn() -> T>,
}

impl<T> serde::de::Visitor<'_> for ParseVisitor<T>
where
    T: FromStr,
    T::Err: fmt::Display,
{
    type Value = T;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.expecting)
    }

    fn visit_str<E: serde::de::Error>(self, text: &str) -> Result<T, E> {
        text.parse().map_err(E::custom)
    }
}

/// Why text is not a whole number in [`decimal`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DecimalError {
    /// Not plain digits: empty, a sign, a space, a leading zero, a point.
    Malformed,
    /// Plain digits, but more than a `u64` holds.
    TooLarge,
}

/// Parses `text` as a whole number written the one way it is written:
/// digits only, without a sign, spaces or a leading zero (`0` itself is
/// fine). `u64::from_str` alone would also take `+5` and `007`.
pub(crate) fn decimal(text: &str) -> Result<u64, DecimalError> {
    let bytes = text.as_bytes();
    let leading_zero = bytes.len() > 1 && bytes.first() == Some(&b'0');
    if bytes.is_empty() || leading_zero || !bytes.iter().all(u8::is_ascii_digit) {
        return Err(DecimalError::Malformed);
    }
    // Only digits are left, so overflow is the one way this can fail.
    text.parse().map_err(|_| DecimalError::TooLarge)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn decimal_reads_plain_digits() {
        let cases = [
            ("0", 0),
            ("7", 7),
            ("10", 10),
            ("20000", 20_000),
            ("18446744073709551615", u64::MAX),
        ];
        for (text, value) in cases {
            assert_eq!(decimal(text), Ok(value), "{text:?}");
        }
    }

    #[test]
    fn decimal_refuses_every_other_spelling() {
        let cases = [
            "", "00", "007", "+5", "-5", " 5", "5 ", "5\n", "1e3", "0x10", "1_000", "1,000", "1.0",
            "٣", "５",
        ];
        for text in cases {
            assert_eq!(decimal(text), Err(DecimalError::Malformed), "{text:?}");
        }
    }

    #[test]
    fn decimal_reports_overflow_apart_from_bad_text() {
        assert_eq!(decimal("18446744073709551616"), Err(DecimalError::TooLarge));
        assert_eq!(decimal(&"9".repeat(1000)), Err(DecimalError::TooLarge));
    }

    proptest! {
        #[test]
        fn decimal_reads_back_what_u64_writes(value in any::<u64>()) {
            prop_assert_eq!(decimal(&value.to_string()), Ok(value));
        }

        #[test]
        fn decimal_accepts_only_canonical_text(text in "[0-9+ -]{0,22}|\\PC{0,10}") {
            if let Ok(value) = decimal(&text) {
                prop_assert_eq!(value.to_string(), text);
            }
        }
    }
}
