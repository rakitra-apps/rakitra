//! What a terminal inside a container carries (ADR 0050). The bytes may hold
//! a password someone typed, so they are wiped when dropped and `Debug`
//! shows only how many there are.

use std::fmt;
use std::fmt::Write as _;
use std::num::NonZeroU16;

use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use zeroize::Zeroizing;

/// The most bytes of one chunk: as text they are twice as long, which fits
/// one frame.
pub const MAX_TERMINAL_CHUNK: usize = 8 * 1024;

/// The most rows or columns of a window.
pub const MAX_TERMINAL_SIDE: u16 = 1000;

/// Bytes going to or coming from a terminal, sent as hexadecimal text.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct TerminalData(Zeroizing<Vec<u8>>);

/// Why bytes are not a [`TerminalData`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a chunk of a terminal is at most {MAX_TERMINAL_CHUNK} bytes")]
pub struct ChunkTooLong;

impl TerminalData {
    /// Takes `bytes`, at most [`MAX_TERMINAL_CHUNK`].
    ///
    /// # Errors
    ///
    /// [`ChunkTooLong`].
    pub fn new(bytes: Vec<u8>) -> Result<Self, ChunkTooLong> {
        let bytes = Zeroizing::new(bytes);
        if bytes.len() > MAX_TERMINAL_CHUNK {
            return Err(ChunkTooLong);
        }
        Ok(Self(bytes))
    }

    /// The bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

impl fmt::Debug for TerminalData {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "TerminalData({} bytes)", self.0.len())
    }
}

impl Serialize for TerminalData {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut text = Zeroizing::new(String::with_capacity(self.0.len().saturating_mul(2)));
        for byte in self.0.iter() {
            // Writing to a `String` does not fail.
            let _ = write!(*text, "{byte:02x}");
        }
        serializer.serialize_str(&text)
    }
}

impl<'de> Deserialize<'de> for TerminalData {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = Zeroizing::new(String::deserialize(deserializer)?);
        let bad = || D::Error::custom("not a chunk of a terminal");
        if text.len() % 2 != 0 || text.len() > MAX_TERMINAL_CHUNK.saturating_mul(2) {
            return Err(bad());
        }
        let mut bytes = Zeroizing::new(Vec::with_capacity(text.len() / 2));
        let digit = |byte: u8| char::from(byte).to_digit(16);
        for pair in text.as_bytes().chunks_exact(2) {
            let &[high, low] = pair else {
                return Err(bad());
            };
            let value = digit(high)
                .zip(digit(low))
                .and_then(|(high, low)| u8::try_from((high << 4) | low).ok())
                .ok_or_else(bad)?;
            bytes.push(value);
        }
        Ok(Self(bytes))
    }
}

/// The size of a terminal's window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, try_from = "RawSize")]
pub struct TerminalSize {
    rows: NonZeroU16,
    cols: NonZeroU16,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSize {
    rows: u16,
    cols: u16,
}

/// Why two numbers are not a window size.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a window has 1 to {MAX_TERMINAL_SIDE} rows and columns")]
pub struct BadSize;

impl TerminalSize {
    /// A window of `rows` by `cols`.
    ///
    /// # Errors
    ///
    /// [`BadSize`] for 0 or more than [`MAX_TERMINAL_SIDE`].
    pub fn new(rows: u16, cols: u16) -> Result<Self, BadSize> {
        let side = |value: u16| {
            NonZeroU16::new(value)
                .filter(|value| value.get() <= MAX_TERMINAL_SIDE)
                .ok_or(BadSize)
        };
        Ok(Self {
            rows: side(rows)?,
            cols: side(cols)?,
        })
    }

    /// The rows.
    #[must_use]
    pub const fn rows(self) -> u16 {
        self.rows.get()
    }

    /// The columns.
    #[must_use]
    pub const fn cols(self) -> u16 {
        self.cols.get()
    }
}

impl TryFrom<RawSize> for TerminalSize {
    type Error = BadSize;

    fn try_from(raw: RawSize) -> Result<Self, BadSize> {
        Self::new(raw.rows, raw.cols)
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn a_chunk_is_hexadecimal_text_and_never_shown() {
        let data = TerminalData::new(vec![0, 27, 255]).unwrap();
        let text = serde_json::to_string(&data).unwrap();
        assert_eq!(text, "\"001bff\"");
        assert_eq!(serde_json::from_str::<TerminalData>(&text).unwrap(), data);
        assert_eq!(format!("{data:?}"), "TerminalData(3 bytes)");
    }

    #[test]
    fn a_chunk_has_a_limit_and_refuses_other_text() {
        assert!(TerminalData::new(vec![0; MAX_TERMINAL_CHUNK]).is_ok());
        assert_eq!(
            TerminalData::new(vec![0; MAX_TERMINAL_CHUNK + 1]),
            Err(ChunkTooLong)
        );
        for text in ["\"0\"", "\"zz\"", "\"+1\"", "\"é\"", "5"] {
            assert!(
                serde_json::from_str::<TerminalData>(text).is_err(),
                "{text}"
            );
        }
        let long = format!("\"{}\"", "00".repeat(MAX_TERMINAL_CHUNK + 1));
        assert!(serde_json::from_str::<TerminalData>(&long).is_err());
    }

    #[test]
    fn a_window_has_a_bounded_size() {
        assert!(TerminalSize::new(1, MAX_TERMINAL_SIDE).is_ok());
        for (rows, cols) in [(0, 80), (24, 0), (MAX_TERMINAL_SIDE + 1, 80)] {
            assert_eq!(TerminalSize::new(rows, cols), Err(BadSize));
        }
        let refused = serde_json::from_str::<TerminalSize>(r#"{"rows":0,"cols":80}"#);
        assert!(refused.is_err());
    }
}
