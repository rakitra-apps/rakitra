//! Reads arbitrary bytes as every sign-in input rakitra-auth parses: a
//! stored password hash, a stored TOTP secret, a typed TOTP code, a typed
//! recovery code, and a new password. Nothing panics, and each is accepted
//! exactly when it has the documented shape. Argon2id is not run: it is
//! slow by design and its input is any byte string.

#![no_main]

use libfuzzer_sys::fuzz_target;
use rakitra_auth::{
    MAX_PASSWORD_LEN, MIN_PASSWORD_LEN, NewPassword, PASSWORD_HASH_LEN, PasswordHash,
    RecoveryHash, TOTP_SECRET_LEN, TotpCode, TotpSecret,
};
use secrecy::SecretString;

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
    assert_eq!(
        text.parse::<TotpCode>().is_ok(),
        text.len() == 6 && text.bytes().all(|byte| byte.is_ascii_digit())
    );
    // A recovery code reads the same in any ASCII case, and with dashes
    // between its characters or not.
    let bytes = |hash: Option<RecoveryHash>| hash.map(|hash| *hash.as_bytes());
    let recovery = bytes(RecoveryHash::of(text));
    if text.len() <= 32 {
        assert_eq!(bytes(RecoveryHash::of(&text.to_ascii_lowercase())), recovery);
        let undashed: String = text.chars().filter(|&c| c != '-').collect();
        assert_eq!(bytes(RecoveryHash::of(&undashed)), recovery);
    }
    // At least 12 characters, at most 1024 bytes.
    assert_eq!(
        NewPassword::new(SecretString::from(text.to_owned())).is_ok(),
        text.chars().count() >= MIN_PASSWORD_LEN && text.len() <= MAX_PASSWORD_LEN
    );
});
