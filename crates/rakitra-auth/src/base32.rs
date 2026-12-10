//! Base32 without padding, for whole groups of 5 bytes only: TOTP secrets
//! (20 bytes, RFC 4648 alphabet, as authenticator apps read them) and
//! recovery codes (10 bytes, Crockford's alphabet, easy to read aloud).

use zeroize::Zeroizing;

/// RFC 4648's alphabet.
pub(crate) const RFC4648: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

/// Crockford's alphabet: no I, L, O or U.
pub(crate) const CROCKFORD: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// Encodes `bytes`, whose length is a multiple of 5, as 8 characters per
/// 5 bytes. A shorter tail is left out; no caller has one. The text is
/// sized up front and never grows, so no copy of a secret is left behind
/// in a freed buffer.
pub(crate) fn encode(bytes: &[u8], alphabet: &[u8; 32]) -> Zeroizing<String> {
    let groups = bytes.as_chunks::<5>().0;
    let mut text = Zeroizing::new(String::with_capacity(groups.len().saturating_mul(8)));
    for group in groups {
        // The five bytes, big-endian, in the low 40 bits.
        let mut word = [0_u8; 8];
        for (slot, byte) in word.iter_mut().skip(3).zip(group) {
            *slot = *byte;
        }
        let bits = u64::from_be_bytes(word);
        for shift in [35_u32, 30, 25, 20, 15, 10, 5, 0] {
            // Five bits, so always an index into the 32 characters.
            let index = usize::try_from(bits.wrapping_shr(shift) & 0x1f).unwrap_or_default();
            text.push(char::from(alphabet.get(index).copied().unwrap_or_default()));
        }
    }
    text
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    fn text(bytes: &[u8], alphabet: &[u8; 32]) -> String {
        encode(bytes, alphabet).to_string()
    }

    #[test]
    fn rfc_4648_vectors_encode_as_the_rfc_gives_them() {
        // RFC 4648 section 10, at the lengths without padding.
        assert_eq!(text(b"", RFC4648), "");
        assert_eq!(text(b"fooba", RFC4648), "MZXW6YTB");
        // Checked independently with Python's base64.b32encode.
        assert_eq!(text(b"foobarbazq", RFC4648), "MZXW6YTBOJRGC6TR");
        assert_eq!(
            text(b"12345678901234567890", RFC4648),
            "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ"
        );
    }

    #[test]
    fn crockford_uses_its_own_alphabet_for_the_same_bits() {
        assert_eq!(text(&[0; 5], CROCKFORD), "00000000");
        assert_eq!(text(&[0xff; 5], CROCKFORD), "ZZZZZZZZ");
        // 0x00443214C7 is 0 1 2 3 4 5 6 7 in groups of five bits.
        assert_eq!(text(&[0x00, 0x44, 0x32, 0x14, 0xc7], CROCKFORD), "01234567");
        assert_eq!(text(&[0x00, 0x44, 0x32, 0x14, 0xc7], RFC4648), "ABCDEFGH");
    }

    #[test]
    fn a_tail_short_of_five_bytes_is_left_out() {
        assert_eq!(text(b"foobar", RFC4648), "MZXW6YTB");
    }
}
