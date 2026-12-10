//! Opens arbitrary bytes as a sealed env var value, as rakitrad does with
//! what it reads back from the database (ADR 0008). Nothing panics, forged
//! bytes never open, and the error agrees with the header and the size:
//! malformed, a key the keyring does not hold, or tampered. The same
//! bytes, as text, seal and open back to themselves when they are a valid
//! value.

#![no_main]

use std::sync::LazyLock;

use libfuzzer_sys::fuzz_target;
use rakitra_core::{AppId, EnvVarName};
use rakitra_crypto::{
    CryptoError, KeyId, Keyring, MAX_ENV_VALUE_LEN, MAX_SEALED_LEN, MIN_SEALED_LEN, MasterKey,
    sealed_key_id,
};
use secrecy::{ExposeSecret, SecretString};

struct Fixture {
    ring: Keyring,
    app: AppId,
    name: EnvVarName,
}

static FIXTURE: LazyLock<Fixture> = LazyLock::new(|| {
    let key = |n: u32, byte: u8| {
        let id = KeyId::new(n).expect("a non-zero key id");
        MasterKey::from_bytes(id, &[byte; 32]).expect("a 32-byte key")
    };
    Fixture {
        ring: Keyring::new([key(1, 1), key(2, 2)]).expect("two distinct keys"),
        app: "0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e04".parse().expect("an app id"),
        name: "DATABASE_URL".parse().expect("an env var name"),
    }
});

fuzz_target!(|data: &[u8]| {
    let Fixture { ring, app, name } = &*FIXTURE;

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

    // Sealing: valid text round-trips, anything else is refused.
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    let value = SecretString::from(text.to_owned());
    match ring.seal_env(*app, name, &value) {
        Ok(sealed) => {
            assert_eq!(sealed_key_id(&sealed).ok(), Some(ring.active()));
            let again = ring.open_env(*app, name, &sealed).expect("a sealed value opens");
            assert_eq!(again.expose_secret(), text);
        }
        Err(error) => {
            assert!(matches!(error, CryptoError::InvalidValue), "{error:?}");
            assert!(text.len() > MAX_ENV_VALUE_LEN || text.contains('\0'));
        }
    }
});
