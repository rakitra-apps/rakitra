//! The error paths no real failure can be provoked for, reached through the
//! failpoints (docs/dev/testing.md#fault-injection). Failpoints are global
//! to the process, so these tests have this binary to themselves and each
//! holds `failpoint::serial()`.

#![cfg(feature = "failpoints")]

use rakitra_auth::{
    AuthError, NewPassword, PasswordHash, SessionToken, TotpCode, TotpSecret,
    generate_recovery_codes,
};
use rakitra_core::failpoint;
use secrecy::SecretString;
use support::{password, secret};

#[cfg(test)]
mod support {
    use rakitra_auth::NewPassword;
    use secrecy::SecretString;

    pub(crate) fn secret() -> SecretString {
        SecretString::from("a long enough password".to_owned())
    }

    pub(crate) fn password() -> NewPassword {
        NewPassword::new(&secret()).unwrap()
    }
}

#[test]
fn a_failing_random_source_makes_no_hash_secret_codes_or_session() {
    let _serial = failpoint::serial();
    let new = password();
    let _armed = failpoint::arm("auth.random");

    let hashed = PasswordHash::new(&new).unwrap_err();
    let generated = TotpSecret::generate().unwrap_err();
    let codes = generate_recovery_codes().unwrap_err();
    let session = SessionToken::generate().unwrap_err();

    for error in [hashed, generated, codes, session] {
        assert!(matches!(error, AuthError::Random(_)), "{error:?}");
    }
}

#[test]
fn a_failing_argon2id_neither_hashes_nor_verifies() {
    let _serial = failpoint::serial();
    let new: NewPassword = password();
    let hash = PasswordHash::new(&new).unwrap();
    let _armed = failpoint::arm("auth.hash");

    let hashed = PasswordHash::new(&new).unwrap_err();
    let verified = hash.verify(&secret()).unwrap_err();
    // An overlong or unusable guess is refused before Argon2id runs.
    let overlong = hash.verify(&SecretString::from("x".repeat(1025)));
    let control = hash.verify(&SecretString::from("a long enough password\n".to_owned()));

    for error in [hashed, verified] {
        assert!(matches!(error, AuthError::Hash(_)), "{error:?}");
    }
    assert!(!overlong.unwrap());
    assert!(!control.unwrap());
}

#[test]
fn a_full_queue_for_argon2id_is_reported_as_busy() {
    let _serial = failpoint::serial();
    let new = password();
    let hash = PasswordHash::new(&new).unwrap();
    let _armed = failpoint::arm("auth.busy");

    let hashed = PasswordHash::new(&new).unwrap_err();
    let verified = hash.verify(&secret()).unwrap_err();

    for error in [hashed, verified] {
        assert!(matches!(error, AuthError::Busy), "{error:?}");
    }
}

#[test]
fn a_failing_hmac_checks_no_code() {
    let _serial = failpoint::serial();
    let totp = TotpSecret::from_bytes(b"12345678901234567890").unwrap();
    let code = TotpCode::new(&SecretString::from("287082".to_owned())).unwrap();
    let _armed = failpoint::arm("auth.hmac");

    let error = totp.verify(&code, 59, None).unwrap_err();

    assert!(matches!(error, AuthError::Hmac), "{error:?}");
}
