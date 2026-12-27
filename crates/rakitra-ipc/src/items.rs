//! Rakitra's secrets and configs on their way into a container (ADR 0052).

use std::fmt;

use rakitra_core::{ServerItemKind, ServerItemName};
use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use zeroize::Zeroizing;

/// The most secrets and configs one container has.
pub const MAX_CONTAINER_ITEMS: usize = 16;

/// The most bytes of one value on the way: 32 KiB and what sealing adds.
const MAX_ITEM_BYTES: usize = 33 * 1024;

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// One secret or config of a container, without its value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContainerItem {
    /// Secret or config.
    pub kind: ServerItemKind,
    /// Its name, which is also the name of the file.
    pub name: ServerItemName,
}

/// The bytes of a value, base64 on the wire so that no byte makes it grow
/// past a frame. Never printed, and cleared when dropped.
#[derive(Clone, PartialEq, Eq)]
pub struct ItemBytes(Zeroizing<Vec<u8>>);

/// Why bytes are not an [`ItemBytes`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a value of a secret or config is at most {MAX_ITEM_BYTES} bytes")]
pub struct ItemTooLong;

impl ItemBytes {
    /// Takes `bytes`.
    ///
    /// # Errors
    ///
    /// [`ItemTooLong`].
    pub fn new(bytes: Vec<u8>) -> Result<Self, ItemTooLong> {
        let bytes = Zeroizing::new(bytes);
        if bytes.len() > MAX_ITEM_BYTES {
            return Err(ItemTooLong);
        }
        Ok(Self(bytes))
    }

    /// The bytes. Keep them out of logs, messages and command lines.
    #[must_use]
    pub fn expose(&self) -> &[u8] {
        &self.0
    }
}

impl fmt::Debug for ItemBytes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ItemBytes({} bytes)", self.0.len())
    }
}

/// A value as it travels.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemData {
    /// The value, on the socket of the helper of this server.
    Plain(ItemBytes),
    /// Sealed to a worker's key (ADR 0029). The worker opens it; its helper
    /// never takes it.
    Sealed(ItemBytes),
}

fn encode(bytes: &[u8]) -> Zeroizing<String> {
    let mut out = Zeroizing::new(String::with_capacity(
        bytes.len().div_ceil(3).saturating_mul(4),
    ));
    for chunk in bytes.chunks(3) {
        let mut group = 0_u32;
        for (index, byte) in (0_u32..).zip(chunk) {
            group |= u32::from(*byte) << (16_u32.saturating_sub(index.saturating_mul(8)));
        }
        for (index, shift) in (0_usize..).zip([18_u32, 12, 6, 0]) {
            let six = (group >> shift) & 63;
            let symbol = usize::try_from(six).ok().and_then(|six| ALPHABET.get(six));
            match symbol {
                Some(symbol) if index <= chunk.len() => out.push(char::from(*symbol)),
                _ => out.push('='),
            }
        }
    }
    out
}

/// Decodes what [`encode`] writes, and nothing else: padded, without spaces
/// and without left over bits.
fn decode(text: &str) -> Option<Zeroizing<Vec<u8>>> {
    let symbols = text.trim_end_matches('=');
    let padding = text.len().saturating_sub(symbols.len());
    if !text.len().is_multiple_of(4) || padding > 2 {
        return None;
    }
    let mut out = Zeroizing::new(Vec::with_capacity((text.len() / 4).saturating_mul(3)));
    let (mut held, mut bits) = (0_u32, 0_u32);
    for symbol in symbols.bytes() {
        let six = ALPHABET.iter().position(|known| *known == symbol)?;
        held = ((held << 6) | u32::try_from(six).ok()?) & 0x00ff_ffff;
        bits = bits.saturating_add(6);
        if bits >= 8 {
            bits = bits.saturating_sub(8);
            out.push(u8::try_from((held >> bits) & 0xff).ok()?);
        }
    }
    let left_over = held & (1_u32 << bits).saturating_sub(1);
    (left_over == 0).then_some(out)
}

impl Serialize for ItemBytes {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&encode(&self.0))
    }
}

impl<'de> Deserialize<'de> for ItemBytes {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = Zeroizing::new(String::deserialize(deserializer)?);
        let bad = || D::Error::custom("not a value in base64 within its limit");
        if text.len() > MAX_ITEM_BYTES.div_ceil(3).saturating_mul(4) {
            return Err(bad());
        }
        let mut bytes = decode(&text).ok_or_else(bad)?;
        Self::new(std::mem::take(&mut bytes)).map_err(|_| bad())
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn base64_follows_the_rfc_4648_vectors() {
        for (plain, coded) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(*encode(plain.as_bytes()), coded);
            assert_eq!(decode(coded).unwrap().as_slice(), plain.as_bytes());
        }
    }

    #[test]
    fn what_encode_does_not_write_is_refused() {
        for text in ["Zg", "Zg=", "Z===", "Zh==", "Zm9=", "Zm9v ", "Zm=v", "Zm9-"] {
            assert!(decode(text).is_none(), "{text:?}");
        }
    }

    #[test]
    fn every_byte_comes_back() {
        let all: Vec<u8> = (0..=255).collect();
        let text = serde_json::to_string(&ItemBytes::new(all.clone()).unwrap()).unwrap();
        let back: ItemBytes = serde_json::from_str(&text).unwrap();
        assert_eq!(back.expose(), all);
    }

    #[test]
    fn a_value_past_the_limit_is_refused() {
        assert!(ItemBytes::new(vec![0; MAX_ITEM_BYTES]).is_ok());
        assert_eq!(
            ItemBytes::new(vec![0; MAX_ITEM_BYTES + 1]),
            Err(ItemTooLong)
        );
        let long = format!("\"{}\"", "A".repeat(MAX_ITEM_BYTES * 2));
        assert!(serde_json::from_str::<ItemBytes>(&long).is_err());
    }

    #[test]
    fn a_value_is_not_printed() {
        let data = ItemData::Plain(ItemBytes::new(b"hunter2".to_vec()).unwrap());
        assert!(!format!("{data:?}").contains("hunter"));
    }
}
