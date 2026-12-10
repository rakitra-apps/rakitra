//! Opens arbitrary bytes as a sealed env var value, as rakitrad does with
//! what it reads back from the database (ADR 0008). Nothing panics; a value
//! that is not sealed by a loaded key for this app and name never opens,
//! and the key id read from the header agrees with the keyring. The same
//! bytes, as text, seal and open back to themselves when they are a valid
//! value.

#![no_main]

use std::sync::LazyLock;

use libfuzzer_sys::fuzz_target;
use rakitra_core::{AppId, EnvVarName};
use rakitra_crypto::{CryptoError, KeyId, Keyring, MAX_ENV_VALUE_LEN, MasterKey, sealed_key_id};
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
    let opened = ring.open_env(*app, name, data);
    match sealed_key_id(data) {
        Ok(id) if ring.ids().any(|known| known == id) => {}
        Ok(_) => assert!(matches!(opened, Err(CryptoError::UnknownKey { .. })), "{opened:?}"),
        Err(_) => assert!(matches!(opened, Err(CryptoError::Malformed)), "{opened:?}"),
    }
    assert!(opened.is_err(), "forged bytes opened");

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
