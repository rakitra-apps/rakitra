//! Standard base64 (RFC 4648 section 4), decoding only: the TSIG secrets
//! that BIND, Knot and PowerDNS print are written in it.

/// The decoded bytes, or `None` for text that is not canonical base64:
/// a character outside the alphabet, bad padding, or a length that is not
/// a multiple of four. Surrounding whitespace is ignored.
#[must_use]
pub(crate) fn decode(text: &str) -> Option<Vec<u8>> {
    let text = text.trim().as_bytes();
    if text.is_empty() || !text.len().is_multiple_of(4) {
        return None;
    }
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let chunks = text.chunks_exact(4);
    let last = chunks.len().checked_sub(1)?;
    for (index, chunk) in chunks.enumerate() {
        let mut bits = 0_u32;
        let mut pad = 0_usize;
        for &byte in chunk {
            bits <<= 6;
            if byte == b'=' {
                pad += 1;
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
        // The unused bits of the last symbol must be zero.
        if pad > 0 && bits & ((1 << (pad * 2)) - 1) != 0 {
            return None;
        }
    }
    Some(out)
}

fn value(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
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
}
