//! Standard base64 (RFC 4648 section 4), decoding only: the TSIG secrets
//! that BIND, Knot and `PowerDNS` print are written in it.

/// The decoded bytes, or `None` for text that is not canonical base64:
/// a character outside the alphabet, bad padding, or a length that is not
/// a multiple of four. Surrounding whitespace is ignored.
#[must_use]
pub(crate) fn decode(text: &str) -> Option<Vec<u8>> {
    let text = text.trim().as_bytes();
    if text.is_empty() || !text.len().is_multiple_of(4) {
        return None;
    }
    let mut out = Vec::with_capacity(text.len().saturating_div(4).saturating_mul(3));
    let (chunks, _) = text.as_chunks::<4>();
    let last = chunks.len().checked_sub(1)?;
    for (index, chunk) in chunks.iter().enumerate() {
        let mut bits = 0_u32;
        let mut pad = 0_usize;
        for &byte in chunk {
            bits <<= 6;
            if byte == b'=' {
                pad = pad.saturating_add(1);
            } else {
                // Data after padding is not canonical.
                if pad > 0 {
                    return None;
                }
                bits |= u32::from(value(byte)?);
            }
        }
        if pad > 2 || (pad > 0 && index != last) {
            return None;
        }
        let bytes = bits.to_be_bytes();
        out.extend_from_slice(bytes.get(1..4_usize.checked_sub(pad)?)?);
        // The unused bits of the last symbol, just above the padding's own
        // zero bits, must be zero: two bits for one `=`, four for two.
        let unused = match pad {
            1 => 0x0000_00C0,
            2 => 0x0000_F000,
            _ => 0,
        };
        if bits & unused != 0 {
            return None;
        }
    }
    Some(out)
}

const STANDARD_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn value(byte: u8) -> Option<u8> {
    let index = STANDARD_ALPHABET
        .iter()
        .position(|&symbol| symbol == byte)?;
    u8::try_from(index).ok()
}

const URL_ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// Base64url without padding (RFC 4648 section 5), as JWTs write it.
#[must_use]
pub(crate) fn encode_url(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3).saturating_mul(4));
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk.first().copied().unwrap_or(0));
        let b1 = u32::from(chunk.get(1).copied().unwrap_or(0));
        let b2 = u32::from(chunk.get(2).copied().unwrap_or(0));
        let bits = (b0 << 16) | (b1 << 8) | b2;
        let symbols = chunk.len().saturating_add(1);
        for index in 0..symbols {
            let shift = 18_u32.saturating_sub(u32::try_from(index).unwrap_or(0).saturating_mul(6));
            let six = usize::try_from((bits >> shift) & 0x3f).unwrap_or(0);
            out.push(char::from(URL_ALPHABET.get(six).copied().unwrap_or(b'A')));
        }
    }
    out
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn rfc_4648_vectors_decode() {
        for (text, bytes) in [
            ("Zg==", &b"f"[..]),
            ("Zm8=", b"fo"),
            ("Zm9v", b"foo"),
            ("Zm9vYg==", b"foob"),
            ("Zm9vYmE=", b"fooba"),
            ("Zm9vYmFy", b"foobar"),
        ] {
            assert_eq!(decode(text).as_deref(), Some(bytes), "{text}");
        }
    }

    #[test]
    fn all_sixty_four_symbols_decode() {
        assert_eq!(decode("+/+/").unwrap(), [0xfb, 0xff, 0xbf]);
        assert_eq!(decode("AAAA").unwrap(), [0, 0, 0]);
    }

    #[test]
    fn whitespace_around_the_text_is_ignored() {
        assert_eq!(decode(" Zm9v\n").unwrap(), b"foo");
    }

    #[test]
    fn text_that_is_not_canonical_is_refused() {
        for text in [
            "",
            "Zg",
            "Zg=",
            "Z===",
            "====",
            "Zg=a",
            "Zm9v=AAA",
            "Zh==",
            "Zm9=",
            "Zm 9v",
            "Zm9_",
            "Zm9\u{e9}",
        ] {
            assert_eq!(decode(text), None, "{text:?}");
        }
    }

    #[test]
    fn base64url_has_no_padding_and_its_own_alphabet() {
        assert_eq!(encode_url(b""), "");
        assert_eq!(encode_url(b"f"), "Zg");
        assert_eq!(encode_url(b"fo"), "Zm8");
        assert_eq!(encode_url(b"foo"), "Zm9v");
        assert_eq!(encode_url(b"foob"), "Zm9vYg");
        assert_eq!(encode_url(&[0xfb, 0xff, 0xfe]), "-__-");
    }
}
