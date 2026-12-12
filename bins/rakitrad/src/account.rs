//! A user's own credentials (step 2.5b, `docs/04-security.md`): the
//! password, TOTP and recovery codes. Each change needs sudo mode
//! ([`ops::ChangeOwnCredentials`]) and revokes every other session of the
//! user's, keeping the one that made it.
//!
//! Enrolling TOTP takes two requests. The first makes a secret here and
//! shows it once; it waits in memory, for that session only, until a code
//! from it confirms it or [`ENROLL_WINDOW_MS`] pass. The secret is never
//! taken from the client. A restart, or a re-authentication (which gives
//! the session a new id), forgets it, and the user starts again.

use std::collections::HashMap;
use std::sync::Mutex;

use rakitra_auth::{
    AuthError, NewPassword, RECOVERY_CODE_COUNT, RecoveryCode, RecoveryHash, TotpCode, TotpSecret,
    generate_recovery_codes,
};
use rakitra_core::SessionId;
use rakitra_crypto::Keyring;
use rakitra_db::{Database, DbError, Session};
use secrecy::SecretString;

use crate::access::{Authorized, ops};
use crate::login::{SignInError, hash_new};

/// How long a TOTP secret waits to be confirmed: 10 minutes.
pub const ENROLL_WINDOW_MS: i64 = 10 * 60 * 1000;

/// Secrets waiting at once, across all sessions. Past this the one that
/// ends first is forgotten.
const MAX_PENDING: usize = 64;

/// The issuer an authenticator app shows for the account.
const ISSUER: &str = "Rakitra";

/// Why a change to one's own credentials did not go through.
#[derive(Debug)]
#[non_exhaustive]
pub enum AccountError {
    /// The new password has too few characters.
    PasswordTooShort,
    /// The new password is too long.
    PasswordTooLong,
    /// The new password holds a character it may not.
    PasswordCharacter,
    /// Too many passwords are being hashed; try again shortly.
    Busy,
    /// No TOTP secret waits for this session: never started, expired, or
    /// forgotten.
    NothingStarted,
    /// The code does not match the secret.
    CodeRejected,
    /// The user has no TOTP to remove.
    NoTotp,
    /// Something broke on the way.
    Internal(anyhow::Error),
}

impl std::fmt::Display for AccountError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::PasswordTooShort => "the password is too short",
            Self::PasswordTooLong => "the password is too long",
            Self::PasswordCharacter => "the password holds a character it may not",
            Self::Busy => "too many passwords are being hashed",
            Self::NothingStarted => "no TOTP secret waits for this session",
            Self::CodeRejected => "the code is wrong",
            Self::NoTotp => "there is no TOTP to remove",
            Self::Internal(_) => "changing the credentials failed",
        })
    }
}

impl std::error::Error for AccountError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Internal(error) => Some(error.as_ref()),
            _ => None,
        }
    }
}

/// Something broke on the way.
fn internal(error: impl Into<anyhow::Error>) -> AccountError {
    AccountError::Internal(error.into())
}

/// TOTP secrets waiting to be confirmed, one per session.
#[derive(Debug, Default)]
pub struct Enrollments {
    pending: Mutex<HashMap<SessionId, Pending>>,
}

/// A secret waiting, and when it is forgotten.
#[derive(Debug)]
struct Pending {
    secret: TotpSecret,
    expires_at_unix_ms: i64,
}

impl Enrollments {
    /// Holds `secret` for `session` from `now_unix_ms`, replacing any it
    /// had, and returns when it is forgotten.
    pub(crate) fn hold(&self, session: SessionId, secret: TotpSecret, now_unix_ms: i64) -> i64 {
        let expires_at_unix_ms = now_unix_ms.saturating_add(ENROLL_WINDOW_MS);
        let mut pending = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        pending.retain(|_, waiting| waiting.expires_at_unix_ms > now_unix_ms);
        if pending.len() >= MAX_PENDING && !pending.contains_key(&session) {
            let first = pending
                .iter()
                .min_by_key(|(_, waiting)| waiting.expires_at_unix_ms)
                .map(|(id, _)| *id);
            if let Some(first) = first {
                pending.remove(&first);
            }
        }
        pending.insert(
            session,
            Pending {
                secret,
                expires_at_unix_ms,
            },
        );
        expires_at_unix_ms
    }

    /// The secret waiting for `session` and the step `code` shows for it,
    /// taken out of waiting, if `code` matches at `now_unix_ms`. A wrong
    /// code leaves the secret waiting, for a mistyped code to be tried
    /// again.
    fn confirm(
        &self,
        session: SessionId,
        code: &TotpCode,
        now_unix_ms: i64,
    ) -> Result<(TotpSecret, u64), AccountError> {
        let mut pending = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(waiting) = pending
            .get(&session)
            .filter(|waiting| waiting.expires_at_unix_ms > now_unix_ms)
        else {
            pending.remove(&session);
            return Err(AccountError::NothingStarted);
        };
        let now_unix_secs = u64::try_from(now_unix_ms.div_euclid(1000))
            .map_err(|_| internal(anyhow::anyhow!("the clock reads before 1970")))?;
        let step = waiting
            .secret
            .verify(code, now_unix_secs, None)
            .map_err(internal)?
            .ok_or(AccountError::CodeRejected)?;
        let taken = pending
            .remove(&session)
            .ok_or_else(|| internal(anyhow::anyhow!("a waiting secret went missing")))?;
        Ok((taken.secret, step))
    }
}

/// Sets `own`'s user's password to `password`, revoking every other
/// session of theirs (`user.password`).
///
/// # Errors
///
/// [`AccountError::PasswordTooShort`], [`AccountError::PasswordTooLong`]
/// or [`AccountError::PasswordCharacter`] for a password the rules refuse,
/// [`AccountError::Busy`] when Argon2id is busy, and
/// [`AccountError::Internal`].
pub async fn set_password(
    database: &Database,
    permit: Authorized<'_, ops::ChangeOwnCredentials>,
    own: &Session,
    password: &SecretString,
) -> Result<(), AccountError> {
    let password = NewPassword::new(password).map_err(|error| match error {
        AuthError::PasswordTooShort { .. } => AccountError::PasswordTooShort,
        AuthError::PasswordTooLong { .. } => AccountError::PasswordTooLong,
        AuthError::PasswordCharacter => AccountError::PasswordCharacter,
        other => internal(other),
    })?;
    let hash = hash_new(password).await.map_err(|error| match error {
        SignInError::Busy => AccountError::Busy,
        other => internal(other),
    })?;
    database
        .set_password(permit.actor(), own.user.id, &hash, Some(own.id))
        .await
        .map_err(internal)
}

/// Makes a new TOTP secret for `own`'s user, to confirm from `own` within
/// [`ENROLL_WINDOW_MS`] of `now_unix_ms`: its `otpauth://` URI, shown once,
/// and when it is forgotten.
///
/// # Errors
///
/// [`AccountError::Internal`] when the random source fails.
pub fn start_totp(
    enrollments: &Enrollments,
    _permit: Authorized<'_, ops::ChangeOwnCredentials>,
    own: &Session,
    now_unix_ms: i64,
) -> Result<(SecretString, i64), AccountError> {
    let secret = TotpSecret::generate().map_err(internal)?;
    let uri = secret
        .otpauth_uri(ISSUER, own.user.username.as_str())
        .map_err(internal)?;
    let expires = enrollments.hold(own.id, secret, now_unix_ms);
    Ok((uri, expires))
}

/// Confirms the secret waiting for `own` with `code` at `now_unix_ms`:
/// TOTP is on for its user (`user.totp.set`, the code's step counted as
/// taken), with new recovery codes (`user.recovery.set`), returned to show
/// once. Every other session of the user's is revoked.
///
/// The two are stored one after the other: if the second fails, TOTP is
/// on and the user makes new recovery codes with [`new_recovery_codes`].
///
/// # Errors
///
/// [`AccountError::NothingStarted`], [`AccountError::CodeRejected`] for a
/// wrong or malformed code, and [`AccountError::Internal`].
pub async fn confirm_totp(
    database: &Database,
    keyring: &Keyring,
    enrollments: &Enrollments,
    permit: Authorized<'_, ops::ChangeOwnCredentials>,
    own: &Session,
    code: &SecretString,
    now_unix_ms: i64,
) -> Result<Vec<RecoveryCode>, AccountError> {
    let code = TotpCode::new(code).map_err(|_| AccountError::CodeRejected)?;
    let (secret, step) = enrollments.confirm(own.id, &code, now_unix_ms)?;
    database
        .set_totp(
            permit.actor(),
            keyring,
            own.user.id,
            &secret,
            Some(step),
            Some(own.id),
        )
        .await
        .map_err(internal)?;
    new_recovery_codes(database, permit, own).await
}

/// Turns `own`'s user's TOTP off (`user.totp.remove`), revoking every
/// other session of theirs. Their recovery codes stay, unused until TOTP
/// is on again, which replaces them.
///
/// # Errors
///
/// [`AccountError::NoTotp`] when there is none, and
/// [`AccountError::Internal`].
pub async fn remove_totp(
    database: &Database,
    permit: Authorized<'_, ops::ChangeOwnCredentials>,
    own: &Session,
) -> Result<(), AccountError> {
    match database
        .remove_totp(permit.actor(), own.user.id, Some(own.id))
        .await
    {
        Ok(()) => Ok(()),
        Err(DbError::NotFound {
            what: "TOTP secret",
        }) => Err(AccountError::NoTotp),
        Err(error) => Err(internal(error)),
    }
}

/// Replaces `own`'s user's recovery codes (`user.recovery.set`), revoking
/// every other session of theirs, and returns the new ones to show once.
///
/// # Errors
///
/// [`AccountError::Internal`].
pub async fn new_recovery_codes(
    database: &Database,
    permit: Authorized<'_, ops::ChangeOwnCredentials>,
    own: &Session,
) -> Result<Vec<RecoveryCode>, AccountError> {
    let (codes, hashes): (Vec<RecoveryCode>, Vec<RecoveryHash>) = generate_recovery_codes()
        .map_err(internal)?
        .into_iter()
        .unzip();
    let hashes: [RecoveryHash; RECOVERY_CODE_COUNT] = hashes
        .try_into()
        .map_err(|_| internal(anyhow::anyhow!("the wrong number of recovery codes")))?;
    database
        .set_recovery_codes(permit.actor(), own.user.id, &hashes, Some(own.id))
        .await
        .map_err(internal)?;
    Ok(codes)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use axum::http::{HeaderMap, HeaderValue, Method};
    use rakitra_auth::SessionToken;
    use rakitra_crypto::{KeyId, MasterKey};
    use rakitra_db::{Actor, NewSession, Role, SignInProof};
    use secrecy::ExposeSecret;

    use super::*;
    use crate::access::{Caller, Peer};
    use crate::login::sign_in_places;
    use crate::login::tests::{PASSWORD, TURN, hash};
    use crate::session::{ABSOLUTE_TIMEOUT_MS, IDLE_TIMEOUT_MS, SUDO_WINDOW_MS};

    /// Second 59, when RFC 6238's secret shows 287082.
    const NOW: i64 = 59_000;

    fn rfc_secret() -> TotpSecret {
        TotpSecret::from_bytes(b"12345678901234567890").unwrap()
    }

    fn code(text: &str) -> TotpCode {
        TotpCode::new(&SecretString::from(text.to_owned())).unwrap()
    }

    fn id() -> SessionId {
        SessionId::generate()
    }

    #[test]
    fn a_held_secret_is_confirmed_once_by_its_code() {
        let held = Enrollments::default();
        let session = id();

        let expires = held.hold(session, rfc_secret(), NOW);
        let wrong = held.confirm(session, &code("000000"), NOW);
        let right = held.confirm(session, &code("287082"), NOW);
        let again = held.confirm(session, &code("287082"), NOW);

        assert_eq!(expires, NOW + ENROLL_WINDOW_MS);
        // A wrong code leaves the secret waiting.
        assert!(matches!(wrong, Err(AccountError::CodeRejected)));
        let (secret, step) = right.unwrap();
        assert_eq!(secret.expose_secret(), rfc_secret().expose_secret());
        assert_eq!(step, 1);
        assert!(matches!(again, Err(AccountError::NothingStarted)));
    }

    #[test]
    fn a_secret_waits_for_its_own_session_until_it_expires() {
        let held = Enrollments::default();
        let (session, other) = (id(), id());
        held.hold(session, rfc_secret(), NOW - ENROLL_WINDOW_MS);

        let elsewhere = held.confirm(other, &code("287082"), NOW - 1);
        let last = held.confirm(session, &code("287082"), NOW - 1);
        held.hold(session, rfc_secret(), NOW - ENROLL_WINDOW_MS);
        let late = held.confirm(session, &code("287082"), NOW);
        let gone = held.confirm(session, &code("287082"), NOW - 1);

        assert!(matches!(elsewhere, Err(AccountError::NothingStarted)));
        // The window ends at its last millisecond; past it the secret goes.
        assert!(last.is_ok());
        assert!(matches!(late, Err(AccountError::NothingStarted)));
        assert!(matches!(gone, Err(AccountError::NothingStarted)));
    }

    #[test]
    fn a_full_table_forgets_the_secret_that_ends_first() {
        let held = Enrollments::default();
        let sessions: Vec<SessionId> = (0..MAX_PENDING).map(|_| id()).collect();
        for (at, session) in (0_i64..).zip(&sessions) {
            held.hold(*session, rfc_secret(), NOW + at);
        }

        // Holding again for a session already waiting forgets nobody.
        held.hold(sessions[1], rfc_secret(), NOW + 1);
        let newcomer = id();
        held.hold(newcomer, rfc_secret(), NOW);

        let count = held.pending.lock().unwrap().len();
        assert_eq!(count, MAX_PENDING);
        let first = held.confirm(sessions[0], &code("287082"), NOW);
        assert!(matches!(first, Err(AccountError::NothingStarted)));
        assert!(held.confirm(sessions[1], &code("287082"), NOW).is_ok());
        assert!(held.confirm(newcomer, &code("287082"), NOW).is_ok());
    }

    #[test]
    fn expired_secrets_are_dropped_when_another_is_held() {
        let held = Enrollments::default();
        held.hold(id(), rfc_secret(), NOW);

        held.hold(id(), rfc_secret(), NOW + ENROLL_WINDOW_MS);

        assert_eq!(held.pending.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_clock_before_1970_cannot_confirm() {
        let held = Enrollments::default();
        let session = id();
        held.hold(session, rfc_secret(), -ENROLL_WINDOW_MS);

        let confirmed = held.confirm(session, &code("287082"), -1_000);

        assert!(matches!(confirmed, Err(AccountError::Internal(_))));
    }

    struct Fixture {
        _turn: tokio::sync::MutexGuard<'static, ()>,
        _dir: tempfile::TempDir,
        db: Database,
        keyring: Keyring,
        caller: Caller,
    }

    /// `ops`, signed in at `NOW` with a bearer token, as a caller.
    async fn fixture() -> Fixture {
        let turn = TURN.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("data")).unwrap();
        let actor = Actor::new("owner", "socket").unwrap();
        let user = db
            .create_user(&actor, &"ops".parse().unwrap(), Role::Owner, &hash())
            .await
            .unwrap();
        let token = SessionToken::generate().unwrap();
        let new = NewSession {
            token: token.hash(),
            at_unix_ms: NOW,
            expires_at_unix_ms: NOW + ABSOLUTE_TIMEOUT_MS,
            idle_timeout_ms: IDLE_TIMEOUT_MS,
            sudo_until_unix_ms: Some(NOW + SUDO_WINDOW_MS),
            user_agent: None,
        };
        db.sign_in_with(&actor, user.id, SignInProof::Password, new)
            .await
            .unwrap()
            .unwrap();
        let mut headers = HeaderMap::new();
        let value = format!("Bearer {}", token.to_text().expose_secret());
        headers.insert("authorization", HeaderValue::from_str(&value).unwrap());
        let caller = Caller::of(&db, Peer::new(1000), &Method::PUT, &headers, NOW)
            .await
            .unwrap();
        let key = MasterKey::from_bytes(KeyId::new(1).unwrap(), &[1; 32]).unwrap();
        Fixture {
            _turn: turn,
            _dir: dir,
            db,
            keyring: Keyring::new([key]).unwrap(),
            caller,
        }
    }

    impl Fixture {
        fn permit(&self) -> Authorized<'_, ops::ChangeOwnCredentials> {
            self.caller.authorize(NOW).unwrap()
        }

        fn own(&self) -> &Session {
            &self.caller.session().unwrap().0.session
        }
    }

    fn secret(text: &str) -> SecretString {
        SecretString::from(text.to_owned())
    }

    #[tokio::test]
    async fn a_password_the_rules_refuse_is_named_before_hashing() {
        let f = fixture().await;

        for (typed, expected) in [
            ("short", "too short"),
            (&"x".repeat(5_000), "too long"),
            ("a control \u{7}character", "character"),
        ] {
            let refused = set_password(&f.db, f.permit(), f.own(), &secret(typed)).await;
            let error = refused.unwrap_err();
            assert!(error.to_string().contains(expected), "{typed:.20}: {error}");
            assert!(std::error::Error::source(&error).is_none());
        }
        let short = set_password(&f.db, f.permit(), f.own(), &secret("short")).await;
        assert!(matches!(short, Err(AccountError::PasswordTooShort)));
        let long = set_password(&f.db, f.permit(), f.own(), &secret(&"x".repeat(5_000))).await;
        assert!(matches!(long, Err(AccountError::PasswordTooLong)));
        let odd = set_password(
            &f.db,
            f.permit(),
            f.own(),
            &secret("a control \u{7}character"),
        )
        .await;
        assert!(matches!(odd, Err(AccountError::PasswordCharacter)));
    }

    #[tokio::test]
    async fn a_new_password_is_stored_and_other_sessions_go() {
        let f = fixture().await;
        let user = f.own().user.id;

        set_password(&f.db, f.permit(), f.own(), &secret("a brand new password"))
            .await
            .unwrap();

        let stored = f.db.password_hash(user).await.unwrap();
        assert!(stored.verify(&secret("a brand new password")).unwrap());
        assert!(!stored.verify(&secret(PASSWORD)).unwrap());
        // The session that changed it stays.
        let left =
            f.db.sessions(user, crate::session::time(NOW))
                .await
                .unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].id, f.own().id);
    }

    #[tokio::test]
    async fn a_new_password_waits_for_no_full_queue() {
        let f = fixture().await;
        let places = sign_in_places();
        let taken = places.try_acquire_many(4).unwrap();

        let busy = set_password(&f.db, f.permit(), f.own(), &secret("a brand new password")).await;

        drop(taken);
        assert!(matches!(busy, Err(AccountError::Busy)));
    }

    #[tokio::test]
    async fn confirming_turns_totp_on_with_new_recovery_codes() {
        let f = fixture().await;
        let held = Enrollments::default();
        let (uri, expires) = start_totp(&held, f.permit(), f.own(), NOW).unwrap();
        assert!(
            uri.expose_secret()
                .starts_with("otpauth://totp/Rakitra:ops?secret="),
            "{}",
            uri.expose_secret()
        );
        assert_eq!(expires, NOW + ENROLL_WINDOW_MS);
        // The test swaps in RFC 6238's secret, whose code it knows.
        held.hold(f.own().id, rfc_secret(), NOW);

        let malformed = confirm_totp(
            &f.db,
            &f.keyring,
            &held,
            f.permit(),
            f.own(),
            &secret("12"),
            NOW,
        )
        .await;
        let codes = confirm_totp(
            &f.db,
            &f.keyring,
            &held,
            f.permit(),
            f.own(),
            &secret("287 082"),
            NOW,
        )
        .await
        .unwrap();

        assert!(matches!(malformed, Err(AccountError::CodeRejected)));
        assert_eq!(codes.len(), RECOVERY_CODE_COUNT);
        let user = f.own().user.id;
        let totp = f.db.totp(&f.keyring, user).await.unwrap().unwrap();
        assert_eq!(totp.secret.expose_secret(), rfc_secret().expose_secret());
        assert_eq!(totp.last_step, Some(1));
        let stored = f.db.recovery_codes(user).await.unwrap();
        assert_eq!(stored.len(), RECOVERY_CODE_COUNT);
        let typed = secret(codes[0].expose_secret());
        assert!(
            RecoveryHash::of(&typed)
                .unwrap()
                .find_in(
                    &stored
                        .iter()
                        .map(|code| code.hash.clone())
                        .collect::<Vec<_>>()
                )
                .is_some()
        );
    }

    #[tokio::test]
    async fn totp_is_removed_once() {
        let f = fixture().await;
        let held = Enrollments::default();
        held.hold(f.own().id, rfc_secret(), NOW);
        confirm_totp(
            &f.db,
            &f.keyring,
            &held,
            f.permit(),
            f.own(),
            &secret("287082"),
            NOW,
        )
        .await
        .unwrap();

        let removed = remove_totp(&f.db, f.permit(), f.own()).await;
        let again = remove_totp(&f.db, f.permit(), f.own()).await;

        assert!(removed.is_ok());
        assert!(matches!(again, Err(AccountError::NoTotp)));
        assert!(
            f.db.totp(&f.keyring, f.own().user.id)
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn new_recovery_codes_replace_the_old_ones() {
        let f = fixture().await;
        let user = f.own().user.id;

        let first = new_recovery_codes(&f.db, f.permit(), f.own())
            .await
            .unwrap();
        let second = new_recovery_codes(&f.db, f.permit(), f.own())
            .await
            .unwrap();

        let stored: Vec<RecoveryHash> =
            f.db.recovery_codes(user)
                .await
                .unwrap()
                .into_iter()
                .map(|code| code.hash)
                .collect();
        let found = |code: &RecoveryCode| {
            RecoveryHash::of(&secret(code.expose_secret()))
                .unwrap()
                .find_in(&stored)
                .is_some()
        };
        assert!(second.iter().all(found));
        assert!(!first.iter().any(found));
    }

    #[tokio::test]
    async fn a_database_that_fails_is_an_internal_error() {
        let f = fixture().await;
        f.db.clone().close().await.unwrap();

        let password =
            set_password(&f.db, f.permit(), f.own(), &secret("a brand new password")).await;
        let removed = remove_totp(&f.db, f.permit(), f.own()).await;
        let codes = new_recovery_codes(&f.db, f.permit(), f.own()).await;

        for error in [
            password.unwrap_err(),
            removed.unwrap_err(),
            codes.unwrap_err(),
        ] {
            assert!(matches!(error, AccountError::Internal(_)), "{error}");
            assert_eq!(error.to_string(), "changing the credentials failed");
            assert!(std::error::Error::source(&error).is_some());
        }
    }

    #[test]
    fn every_error_says_what_went_wrong() {
        let said: Vec<String> = [
            AccountError::PasswordTooShort,
            AccountError::PasswordTooLong,
            AccountError::PasswordCharacter,
            AccountError::Busy,
            AccountError::NothingStarted,
            AccountError::CodeRejected,
            AccountError::NoTotp,
        ]
        .iter()
        .map(ToString::to_string)
        .collect();

        assert_eq!(
            said,
            [
                "the password is too short",
                "the password is too long",
                "the password holds a character it may not",
                "too many passwords are being hashed",
                "no TOTP secret waits for this session",
                "the code is wrong",
                "there is no TOTP to remove",
            ]
        );
    }
}
