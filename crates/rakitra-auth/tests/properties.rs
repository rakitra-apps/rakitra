//! Property tests of every input rakitra-auth parses, against oracles
//! written apart from the code (the same ones the `auth_input` fuzz target
//! uses).

use proptest::prelude::*;
use rakitra_auth::{
    MAX_PASSWORD_LEN, MIN_PASSWORD_LEN, NewPassword, PASSWORD_HASH_LEN, PasswordHash, RecoveryHash,
    TOTP_SECRET_LEN, TotpCode, TotpSecret,
};
use secrecy::SecretString;
use unicode_normalization::UnicodeNormalization;

fn secret(text: &str) -> SecretString {
    SecretString::from(text.to_owned())
}

/// Crockford's alphabet, written out again.
const CROCKFORD: &[u8] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

fn is_recovery_code(text: &str) -> bool {
    let canonical: Option<Vec<u8>> = text
        .chars()
        .filter(|&c| c != '-' && !c.is_whitespace())
        .map(|c| match c.to_ascii_uppercase() {
            'O' => Some(b'0'),
            'I' | 'L' => Some(b'1'),
            other => u8::try_from(other)
                .ok()
                .filter(|byte| CROCKFORD.contains(byte)),
        })
        .collect();
    text.len() <= 64 && canonical.is_some_and(|chars| chars.len() == 16)
}

fn hash_bytes(text: &str) -> Option<[u8; 32]> {
    RecoveryHash::of(&secret(text)).map(|hash| *hash.as_bytes())
}

proptest! {
    #[test]
    fn a_totp_code_is_six_digits_with_any_whitespace(
        text in "[0-9 \\t\\na-z+\u{a0}-]{0,18}|\\PC{0,8}",
    ) {
        let kept: Vec<char> = text.chars().filter(|c| !c.is_whitespace()).collect();
        let shaped = text.len() <= 16 && kept.len() == 6 && kept.iter().all(char::is_ascii_digit);

        prop_assert_eq!(TotpCode::new(&secret(&text)).is_ok(), shaped);
    }

    #[test]
    fn a_recovery_code_is_read_by_its_shape(
        text in "[0-9A-Za-z \\t\\n\u{a0}-]{0,24}|\\PC{0,20}",
    ) {
        prop_assert_eq!(hash_bytes(&text).is_some(), is_recovery_code(&text));
    }

    #[test]
    fn a_recovery_code_reads_the_same_in_any_case_and_grouping(
        code in "[0-9A-HJKMNP-TV-Z]{16}",
        dash in 0_usize..16,
    ) {
        let plain = hash_bytes(&code);
        let (head, tail) = code.split_at(dash);

        prop_assert!(plain.is_some());
        prop_assert_eq!(hash_bytes(&code.to_ascii_lowercase()), plain);
        prop_assert_eq!(hash_bytes(&format!("{head}-{tail}")), plain);
        prop_assert_eq!(hash_bytes(&format!(" {head} {tail} ")), plain);
    }

    #[test]
    fn a_new_password_counts_nfkc_characters_and_bounds_bytes(
        text in "\\PC{0,40}|[a€]{330,345}",
    ) {
        let normalized = text.nfkc().count();
        let shaped = text.len() <= MAX_PASSWORD_LEN && normalized >= MIN_PASSWORD_LEN;

        prop_assert_eq!(NewPassword::new(&secret(&text)).is_ok(), shaped);
    }

    #[test]
    fn stored_bytes_are_read_by_their_shape(bytes in prop::collection::vec(any::<u8>(), 0..60)) {
        let hash = PasswordHash::from_bytes(&bytes);
        let totp = TotpSecret::from_bytes(&bytes);

        prop_assert_eq!(
            hash.is_ok(),
            bytes.len() == PASSWORD_HASH_LEN && bytes.first() == Some(&1)
        );
        prop_assert_eq!(totp.is_ok(), bytes.len() == TOTP_SECRET_LEN);
        if let Ok(hash) = hash {
            prop_assert_eq!(hash.as_bytes(), &bytes[..]);
        }
    }
}
