//! The error paths no real failure can be provoked for, reached through the
//! failpoints (docs/dev/testing.md#fault-injection). Failpoints are global
//! to the process, so these tests have this binary to themselves and each
//! holds `failpoint::serial()`.

#![cfg(feature = "failpoints")]

use rakitra_core::failpoint;
use rakitra_crypto::{CryptoError, KeyId, Keyring, MasterKey, WorkerSecretKey};
use secrecy::SecretString;
use support::{app, domain, git_token, key, name, totp_secret, user};
use zeroize::Zeroizing;

#[cfg(test)]
mod support {
    use rakitra_core::{AppId, DomainId, EnvVarName, GitToken, UserId};
    use rakitra_crypto::{KeyId, MasterKey};

    pub(crate) fn key() -> MasterKey {
        MasterKey::from_bytes(KeyId::new(1).unwrap(), &[7; 32]).unwrap()
    }

    pub(crate) fn app() -> AppId {
        "0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e04".parse().unwrap()
    }

    pub(crate) fn domain() -> DomainId {
        "0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e07".parse().unwrap()
    }

    pub(crate) fn name() -> EnvVarName {
        "DATABASE_URL".parse().unwrap()
    }

    pub(crate) fn user() -> UserId {
        "0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e06".parse().unwrap()
    }

    pub(crate) fn totp_secret() -> [u8; 20] {
        [7; 20]
    }

    pub(crate) fn git_token() -> GitToken {
        "ghp_token".parse().unwrap()
    }
}

#[test]
fn a_failing_random_source_makes_no_key_and_seals_nothing() {
    let _serial = failpoint::serial();
    let ring = Keyring::new([key()]).unwrap();
    let _armed = failpoint::arm("crypto.random");

    let generated = MasterKey::generate(KeyId::new(2).unwrap()).unwrap_err();
    let sealed = ring
        .seal_env(app(), &name(), &SecretString::from("v".to_owned()))
        .unwrap_err();
    let totp = ring.seal_totp(user(), &totp_secret()).unwrap_err();
    let git = ring.seal_git_token(app(), &git_token()).unwrap_err();
    let certificate = ring
        .seal_certificate_key(domain(), &Zeroizing::new("k".to_owned()))
        .unwrap_err();

    for error in [generated, sealed, totp, git, certificate] {
        assert!(matches!(error, CryptoError::Random(_)), "{error:?}");
    }
}

#[test]
fn a_failing_derivation_makes_no_keyring() {
    let _serial = failpoint::serial();
    let _armed = failpoint::arm("crypto.derive");

    let error = Keyring::new([key()]).unwrap_err();

    assert!(matches!(error, CryptoError::Derive), "{error:?}");
}

#[test]
fn a_failing_encryption_returns_no_bytes() {
    let _serial = failpoint::serial();
    let ring = Keyring::new([key()]).unwrap();
    let _armed = failpoint::arm("crypto.encrypt");

    let env = ring
        .seal_env(app(), &name(), &SecretString::from("v".to_owned()))
        .unwrap_err();
    let totp = ring.seal_totp(user(), &totp_secret()).unwrap_err();
    let git = ring.seal_git_token(app(), &git_token()).unwrap_err();
    let certificate = ring
        .seal_certificate_key(domain(), &Zeroizing::new("k".to_owned()))
        .unwrap_err();

    for error in [env, totp, git, certificate] {
        assert!(matches!(error, CryptoError::Encrypt), "{error:?}");
    }
}

fn text() -> Zeroizing<String> {
    Zeroizing::new("{}".to_owned())
}

#[cfg(test)]
fn provider() -> rakitra_core::DnsProviderId {
    "0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e09".parse().unwrap()
}

#[test]
fn a_failing_random_source_seals_no_ca_key_account_provider_or_box() {
    let _serial = failpoint::serial();
    let ring = Keyring::new([key()]).unwrap();
    let public = WorkerSecretKey::generate().unwrap().public().unwrap();
    let _armed = failpoint::arm("crypto.random");

    let errors = [
        ring.seal_ca_key("ca", &text()).unwrap_err(),
        ring.seal_acme_account("dir", &text()).unwrap_err(),
        ring.seal_dns_provider(provider(), &text()).unwrap_err(),
        public
            .seal(&SecretString::from("v".to_owned()), b"ctx")
            .unwrap_err(),
    ];

    for error in errors {
        assert!(matches!(error, CryptoError::Random(_)), "{error:?}");
    }
}

#[test]
fn a_failing_encryption_seals_no_ca_key_account_provider_or_box() {
    let _serial = failpoint::serial();
    let ring = Keyring::new([key()]).unwrap();
    let public = WorkerSecretKey::generate().unwrap().public().unwrap();
    let _armed = failpoint::arm("crypto.encrypt");

    let errors = [
        ring.seal_ca_key("ca", &text()).unwrap_err(),
        ring.seal_acme_account("dir", &text()).unwrap_err(),
        ring.seal_dns_provider(provider(), &text()).unwrap_err(),
        public
            .seal(&SecretString::from("v".to_owned()), b"ctx")
            .unwrap_err(),
    ];

    for error in errors {
        assert!(matches!(error, CryptoError::Encrypt), "{error:?}");
    }
}

#[cfg(test)]
fn database_id() -> rakitra_core::DatabaseId {
    "0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e0a".parse().unwrap()
}

#[cfg(test)]
fn item() -> rakitra_core::ServerItem {
    rakitra_core::ServerItem {
        server: "0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e0b".parse().unwrap(),
        kind: rakitra_core::ServerItemKind::Config,
        name: "nightly".parse().unwrap(),
    }
}

#[test]
fn a_failing_random_source_makes_no_password_item_or_backup() {
    let _serial = failpoint::serial();
    let ring = Keyring::new([key()]).unwrap();
    let password = rakitra_crypto::generate_database_password().unwrap();
    let _armed = failpoint::arm("crypto.random");

    let errors = [
        rakitra_crypto::generate_database_password().unwrap_err(),
        ring.seal_database_password(database_id(), &password)
            .unwrap_err(),
        ring.seal_server_item(&item(), &password).unwrap_err(),
        ring.seal_backup_secret(&password).unwrap_err(),
        ring.backup_encryptor().map(drop).unwrap_err(),
    ];

    for error in errors {
        assert!(matches!(error, CryptoError::Random(_)), "{error:?}");
    }
}

#[test]
fn a_failing_encryption_seals_no_password_item_or_backup() {
    let _serial = failpoint::serial();
    let ring = Keyring::new([key()]).unwrap();
    let password = rakitra_crypto::generate_database_password().unwrap();
    let mut backup = ring.backup_encryptor().unwrap();
    let _armed = failpoint::arm("crypto.encrypt");

    let errors = [
        ring.seal_database_password(database_id(), &password)
            .unwrap_err(),
        ring.seal_server_item(&item(), &password).unwrap_err(),
        ring.seal_backup_secret(&password).unwrap_err(),
        backup.seal(&mut Vec::new(), true).unwrap_err(),
    ];

    for error in errors {
        assert!(matches!(error, CryptoError::Encrypt), "{error:?}");
    }
}

#[test]
fn a_sealed_value_of_another_version_or_an_unheld_key_does_not_open() {
    let _serial = failpoint::serial();
    let ring = Keyring::new([key()]).unwrap();
    let other =
        Keyring::new([MasterKey::from_bytes(KeyId::new(9).unwrap(), &[9; 32]).unwrap()]).unwrap();
    let password = rakitra_crypto::generate_database_password().unwrap();
    let database = ring
        .seal_database_password(database_id(), &password)
        .unwrap();
    let server = ring.seal_server_item(&item(), &password).unwrap();
    let ca = ring.seal_ca_key("ca", &text()).unwrap();
    let backup = ring.seal_backup_secret(&password).unwrap();
    let versioned = |sealed: &[u8]| {
        let mut sealed = sealed.to_vec();
        sealed[0] = 0;
        sealed
    };

    for error in [
        ring.open_database_password(database_id(), &versioned(&database))
            .unwrap_err(),
        ring.open_server_item(&item(), &versioned(&server))
            .unwrap_err(),
        ring.open_ca_key("ca", &versioned(&ca)).unwrap_err(),
        ring.open_backup_secret(&versioned(&backup)).unwrap_err(),
        ring.open_backup_secret(&[]).unwrap_err(),
    ] {
        assert!(matches!(error, CryptoError::Malformed), "{error:?}");
    }
    for error in [
        other
            .open_database_password(database_id(), &database)
            .unwrap_err(),
        other.open_server_item(&item(), &server).unwrap_err(),
        other.open_ca_key("ca", &ca).unwrap_err(),
        other.open_backup_secret(&backup).unwrap_err(),
    ] {
        assert!(matches!(error, CryptoError::UnknownKey { .. }), "{error:?}");
    }
}

#[test]
fn a_backup_header_of_no_version_or_key_and_a_failing_derivation_open_nothing() {
    let _serial = failpoint::serial();
    let ring = Keyring::new([key()]).unwrap();
    let other =
        Keyring::new([MasterKey::from_bytes(KeyId::new(9).unwrap(), &[9; 32]).unwrap()]).unwrap();
    let header = *ring.backup_encryptor().unwrap().header();
    let mut wrong = header;
    wrong[0] ^= 1;

    let malformed = ring.backup_decryptor(&wrong).map(drop).unwrap_err();
    let unknown = other.backup_decryptor(&header).map(drop).unwrap_err();
    let _armed = failpoint::arm("crypto.derive");
    let derived = ring.backup_decryptor(&header).map(drop).unwrap_err();

    assert!(matches!(malformed, CryptoError::Malformed), "{malformed:?}");
    assert!(
        matches!(unknown, CryptoError::UnknownKey { .. }),
        "{unknown:?}"
    );
    assert!(matches!(derived, CryptoError::Derive), "{derived:?}");
}
