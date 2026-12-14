//! Opens arbitrary bytes as a sealed env var value, as rakitrad does with
//! what it reads back from the database (ADR 0008). Nothing panics, forged
//! bytes never open, and the error agrees with the header and the size:
//! malformed, a key the keyring does not hold, or tampered. As text, the
//! bytes seal and open back to themselves when they are a valid value.
//!
//! The same bytes are also read as a sealed TOTP secret (ADR 0008,
//! amendment 2.1b), with the same rules, and their first 20 bytes seal and
//! open back as a secret.
//!
//! And as a sealed Git token (amendment 3.5d), with the same rules, while
//! the bytes as text seal and open back when they are a valid token.

#![no_main]

use std::sync::LazyLock;

use libfuzzer_sys::fuzz_target;
use rakitra_core::{AppId, EnvVarName, GitToken, UserId};
use rakitra_crypto::{
    CryptoError, KeyId, Keyring, MAX_ENV_VALUE_LEN, MAX_SEALED_GIT_TOKEN_LEN, MAX_SEALED_LEN,
    MIN_SEALED_GIT_TOKEN_LEN, MIN_SEALED_LEN, MasterKey, SEALED_TOTP_LEN, TOTP_SECRET_LEN,
    sealed_key_id,
};
use secrecy::{ExposeSecret, SecretString};

struct Fixture {
    ring: Keyring,
    app: AppId,
    name: EnvVarName,
    user: UserId,
}

static FIXTURE: LazyLock<Fixture> = LazyLock::new(|| {
    let key = |n: u32, byte: u8| {
        let id = KeyId::new(n).expect("a non-zero key id");
        MasterKey::from_bytes(id, &[byte; 32]).expect("a 32-byte key")
    };
    Fixture {
        ring: Keyring::new([key(1, 1), key(2, 2)]).expect("two distinct keys"),
        app: "0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e04"
            .parse()
            .expect("an app id"),
        name: "DATABASE_URL".parse().expect("an env var name"),
        user: "0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e06"
            .parse()
            .expect("a user id"),
    }
});

fuzz_target!(|data: &[u8]| {
    let Fixture {
        ring,
        app,
        name,
        user,
    } = &*FIXTURE;

    // Opening: forged bytes are an error, never a panic, and never a value.
    // A size no sealed value has is malformed before any key is looked up.
    let opened = ring.open_env(*app, name, data);
    let sized = (MIN_SEALED_LEN..=MAX_SEALED_LEN).contains(&data.len());
    match (sealed_key_id(data), &opened) {
        (Err(_), Err(CryptoError::Malformed)) => {}
        (Ok(_), Err(CryptoError::Malformed)) => assert!(!sized, "{} bytes", data.len()),
        (Ok(id), Err(CryptoError::UnknownKey { id: missing })) => {
            assert!(sized, "{} bytes", data.len());
            assert_eq!(id, *missing);
            assert!(ring.ids().all(|held| held != id), "{id} is held");
        }
        (Ok(id), Err(CryptoError::Tampered)) => {
            assert!(sized, "{} bytes", data.len());
            assert!(ring.ids().any(|held| held == id), "{id} is not held");
        }
        (key, opened) => panic!("{key:?} opened as {opened:?}"),
    }

    // The same bytes as a sealed TOTP secret: never opened, and the error
    // agrees with the size and the header.
    let totp = ring.open_totp(*user, data);
    match (sealed_key_id(data), &totp) {
        (_, Ok(_)) => panic!("forged bytes opened as a TOTP secret"),
        (Err(_), Err(CryptoError::Malformed)) => {}
        (Ok(_), Err(CryptoError::Malformed)) => assert_ne!(data.len(), SEALED_TOTP_LEN),
        (Ok(id), Err(CryptoError::UnknownKey { id: missing })) => {
            assert_eq!(data.len(), SEALED_TOTP_LEN);
            assert_eq!(id, *missing);
        }
        (Ok(id), Err(CryptoError::Tampered)) => {
            assert_eq!(data.len(), SEALED_TOTP_LEN);
            assert!(ring.ids().any(|held| held == id), "{id} is not held");
        }
        (key, opened) => panic!("{key:?} opened as a TOTP secret: {opened:?}"),
    }
    // A secret made of the first 20 bytes seals and opens back.
    if let Some(first) = data.first_chunk::<TOTP_SECRET_LEN>() {
        let sealed = ring.seal_totp(*user, first).expect("a secret seals");
        let again = ring
            .open_totp(*user, &sealed)
            .expect("a sealed secret opens");
        assert_eq!(again.expose_secret(), first);
    }

    // The same bytes as a sealed Git token: never opened, and the error
    // agrees with the size and the header.
    let token_sized = (MIN_SEALED_GIT_TOKEN_LEN..=MAX_SEALED_GIT_TOKEN_LEN).contains(&data.len());
    match (sealed_key_id(data), ring.open_git_token(*app, data)) {
        (_, Ok(_)) => panic!("forged bytes opened as a Git token"),
        (Err(_), Err(CryptoError::Malformed)) => {}
        (Ok(_), Err(CryptoError::Malformed)) => assert!(!token_sized, "{} bytes", data.len()),
        (Ok(id), Err(CryptoError::UnknownKey { id: missing })) => {
            assert!(token_sized, "{} bytes", data.len());
            assert_eq!(id, missing);
        }
        (Ok(id), Err(CryptoError::Tampered)) => {
            assert!(token_sized, "{} bytes", data.len());
            assert!(ring.ids().any(|held| held == id), "{id} is not held");
        }
        (key, opened) => panic!("{key:?} opened as a Git token: {opened:?}"),
    }

    // Sealing: valid text round-trips, anything else is refused.
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    if let Ok(token) = text.parse::<GitToken>() {
        let sealed = ring.seal_git_token(*app, &token).expect("a token seals");
        assert_eq!(sealed.len(), MIN_SEALED_LEN + text.len());
        let again = ring
            .open_git_token(*app, &sealed)
            .expect("a sealed token opens");
        assert_eq!(again.expose_secret(), text);
    }
    let value = SecretString::from(text.to_owned());
    match ring.seal_env(*app, name, &value) {
        Ok(sealed) => {
            assert_eq!(sealed_key_id(&sealed).ok(), Some(ring.active()));
            let again = ring
                .open_env(*app, name, &sealed)
                .expect("a sealed value opens");
            assert_eq!(again.expose_secret(), text);
        }
        Err(error) => {
            assert!(matches!(error, CryptoError::InvalidValue), "{error:?}");
            assert!(text.len() > MAX_ENV_VALUE_LEN || text.contains('\0'));
        }
    }
});
