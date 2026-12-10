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
