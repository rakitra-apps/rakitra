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
