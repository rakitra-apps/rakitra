//! Reads arbitrary bytes as every sign-in input rakitra-auth parses: a
//! stored password hash, a stored TOTP secret, a typed TOTP code, a typed
//! recovery code, a session token, and a new password. Nothing panics, and each is accepted
//! exactly when it has the documented shape. Argon2id is not run: it is
//! slow by design and its input is any byte string.

#![no_main]

use libfuzzer_sys::fuzz_target;
use rakitra_auth::{
    MAX_PASSWORD_LEN, MIN_PASSWORD_LEN, NewPassword, PASSWORD_HASH_LEN, PasswordHash,
    RecoveryHash, SESSION_TOKEN_LEN, SessionToken, TOTP_SECRET_LEN, TotpCode, TotpSecret,
};
use secrecy::{ExposeSecret, SecretString};
use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_public_assigned;

fuzz_target!(|data: &[u8]| {
    let hash = PasswordHash::from_bytes(data);
    assert_eq!(
        hash.is_ok(),
        data.len() == PASSWORD_HASH_LEN && data.first() == Some(&1)
    );
    if let Ok(hash) = hash {
        assert_eq!(hash.as_bytes(), data);
    }
    let secret = TotpSecret::from_bytes(data);
    assert_eq!(secret.is_ok(), data.len() == TOTP_SECRET_LEN);
    if let Ok(secret) = secret {
        assert_eq!(secret.expose_secret().as_slice(), data);
    }

    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    let secret = |text: &str| SecretString::from(text.to_owned());
    let kept: Vec<char> = text.chars().filter(|c| !c.is_whitespace()).collect();
    assert_eq!(
        TotpCode::new(&secret(text)).is_ok(),
        text.len() <= 16 && kept.len() == 6 && kept.iter().all(char::is_ascii_digit)
    );
    // A recovery code reads the same in any ASCII case, and with dashes
    // between its characters or not.
    let bytes = |hash: Option<RecoveryHash>| hash.map(|hash| *hash.as_bytes());
    let recovery = bytes(RecoveryHash::of(&secret(text)));
    // Exactly when, at most 64 bytes, it is 16 Crockford characters once
    // dashes and whitespace are gone and O, I and L are read as 0, 1 and 1.
    let canonical: Option<Vec<u8>> = text
        .chars()
        .filter(|&c| c != '-' && !c.is_whitespace())
        .map(|c| match c.to_ascii_uppercase() {
            'O' => Some(b'0'),
            'I' | 'L' => Some(b'1'),
            other => u8::try_from(other)
                .ok()
                .filter(|byte| b"0123456789ABCDEFGHJKMNPQRSTVWXYZ".contains(byte)),
        })
        .collect();
    let shaped = text.len() <= 64 && canonical.is_some_and(|chars| chars.len() == 16);
    assert_eq!(recovery.is_some(), shaped, "{text:?}");
    if text.len() <= 32 {
        assert_eq!(bytes(RecoveryHash::of(&secret(&text.to_ascii_lowercase()))), recovery);
        let undashed: String = text.chars().filter(|&c| c != '-').collect();
        assert_eq!(bytes(RecoveryHash::of(&secret(&undashed))), recovery);
    }
    // A session token: exactly `rks1_` and 64 lowercase hex digits, and
    // its text is what was read.
    let token = SessionToken::parse(text);
    assert_eq!(
        token.is_some(),
        text.len() == SESSION_TOKEN_LEN
            && text.starts_with("rks1_")
            && text[5..].bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    );
    if let Some(token) = token {
        assert_eq!(token.to_text().expose_secret(), text);
        assert!(token.csrf_matches(token.csrf().expose_secret()));
    }
    // A new password: the documented rules, written out again, and the
    // same answer however its accents are composed.
    let judged = |form: &str| NewPassword::new(&SecretString::from(form.to_owned())).is_ok();
    let accepted = judged(text);
    if text.is_ascii() {
        // ASCII is its own NFKC form.
        let printable = !text.bytes().any(|byte| byte.is_ascii_control());
        assert_eq!(
            accepted,
            printable && (MIN_PASSWORD_LEN..=MAX_PASSWORD_LEN).contains(&text.len())
        );
    }
    if accepted {
        let normal: String = text.nfkc().collect();
        assert!(text.len() <= 4096 && normal.len() <= MAX_PASSWORD_LEN);
        assert!(text.nfc().count() >= MIN_PASSWORD_LEN);
        assert!(normal.chars().count() >= MIN_PASSWORD_LEN);
        assert!(text.chars().all(|c| is_public_assigned(c) && !c.is_control()));
    }
    if text.len() <= 4096 {
        for form in [text.nfd().collect::<String>(), text.nfc().collect()] {
            if form.len() <= 4096 {
                assert_eq!(judged(&form), accepted, "{form:?}");
            }
        }
    }
});
