//! A user's own credentials (step 2.5b, `docs/04-security.md`): the
//! password, TOTP and recovery codes. Each change needs sudo mode
//! ([`ops::ChangeOwnCredentials`]) and revokes every other session of the
//! user's, keeping the one that made it.
//!
//! Each change is written only if, by then, the session is still in sudo
//! mode, checked inside its transaction ([`Keep`]): a request that waited
//! for its body, Argon2id or the writer past sudo mode, or whose session
//! another change revoked meanwhile, is refused with
//! [`AccountError::SudoEnded`].
//!
//! Enrolling TOTP takes two requests. The first makes a secret here and
//! shows it once; it waits in memory, for that session only, until a code
//! from it confirms it, [`ENROLL_WINDOW_MS`] pass, or the session's sudo
//! mode ends, whichever is first: confirming needs sudo mode too, and a
//! re-authentication gives the session a new id. The secret is never taken
//! from the client. A restart forgets it, and the user starts again.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use rakitra_auth::{
    AuthError, NewPassword, PasswordHash, RECOVERY_CODE_COUNT, RecoveryCode, RecoveryHash,
    TotpCode, TotpSecret, generate_recovery_codes,
};
use rakitra_core::{PasskeyId, PasskeyName, SessionId, UserId};
use rakitra_crypto::Keyring;
use rakitra_db::{Clock, Database, DbError, Keep, NewPasskey, PasskeyRecord, Session};
use secrecy::SecretString;

use crate::access::{Authorized, ops};
use crate::login::{SignInError, hash_new};
use crate::passkey::{Ceremonies, Party, PasskeyError};

/// How long a TOTP secret waits to be confirmed: 10 minutes.
pub const ENROLL_WINDOW_MS: i64 = 10 * 60 * 1000;

/// Secrets waiting at once, across all users (one each). Past this a new
/// enrollment is refused until one ends, rather than forgetting another
/// user's.
pub(crate) const MAX_PENDING: usize = 64;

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
    /// Too many passwords are being hashed, or TOTP enrollments wait; try
    /// again shortly.
    Busy,
    /// No TOTP secret waits for this session: never started, expired, or
    /// forgotten.
    NothingStarted,
    /// The code does not match the secret, or a passkey's answer does not
    /// verify.
    CodeRejected,
    /// No TOTP to remove, or no second factor for recovery codes to stand
    /// in for.
    NoTotp,
    /// The public path has no panel domain to bind a passkey to.
    NoRelyingParty,
    /// The passkey or its name is taken, or the user has too many.
    PasskeyTaken,
    /// The user has no such passkey.
    NoPasskey,
    /// An owner or admin's last second factor stays while the panel is
    /// public.
    SecondFactorKept,
    /// By the time the change was written, the session making it was gone
    /// or no longer in sudo mode.
    SudoEnded,
    /// Something broke on the way.
    Internal(anyhow::Error),
}

impl std::fmt::Display for AccountError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::PasswordTooShort => "the password is too short",
            Self::PasswordTooLong => "the password is too long",
            Self::PasswordCharacter => "the password holds a character it may not",
            Self::Busy => "busy; try again shortly",
            Self::NothingStarted => "no TOTP secret waits for this session",
            Self::CodeRejected => "the code is wrong",
            Self::NoTotp => "the user has no such second factor",
            Self::NoRelyingParty => "the panel has no domain for a passkey",
            Self::PasskeyTaken => "the passkey is taken, or there are too many",
            Self::NoPasskey => "no such passkey",
            Self::SecondFactorKept => "the last second factor stays while the panel is public",
            Self::SudoEnded => "sudo mode ended before the change was written",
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

/// The error of writing a change kept by a session in sudo mode.
pub(crate) fn written(error: DbError) -> AccountError {
    match error {
        DbError::SudoEnded => AccountError::SudoEnded,
        other => internal(other),
    }
}

/// `own`, kept by a change written when `clock` says, read as it is.
fn keep(own: &Session, clock: &Clock) -> Keep {
    Keep {
        session: own.id,
        clock: Arc::clone(clock),
    }
}

/// TOTP secrets waiting to be confirmed, one per user.
#[derive(Debug, Default)]
pub struct Enrollments {
    pending: Mutex<HashMap<SessionId, Pending>>,
}

/// A secret waiting, whose it is, and when it is forgotten.
#[derive(Debug)]
struct Pending {
    user: UserId,
    secret: TotpSecret,
    expires_at_unix_ms: i64,
}

impl Enrollments {
    /// Holds `secret` for `own` from `now_unix_ms`, replacing any its user
    /// had waiting from any session, and returns when it is forgotten:
    /// after [`ENROLL_WINDOW_MS`], or when `own`'s sudo mode ends if that
    /// is sooner.
    ///
    /// # Errors
    ///
    /// [`AccountError::Busy`] when [`MAX_PENDING`] other users' secrets
    /// still wait.
    pub(crate) fn hold(
        &self,
        own: &Session,
        secret: TotpSecret,
        now_unix_ms: i64,
    ) -> Result<i64, AccountError> {
        let sudo_until = own.sudo_until_unix_ms.unwrap_or(now_unix_ms);
        let expires_at_unix_ms = now_unix_ms.saturating_add(ENROLL_WINDOW_MS).min(sudo_until);
        let mut pending = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let user = own.user.id;
        pending
            .retain(|_, waiting| waiting.expires_at_unix_ms > now_unix_ms && waiting.user != user);
        if pending.len() >= MAX_PENDING {
            return Err(AccountError::Busy);
        }
        pending.insert(
            own.id,
            Pending {
                user,
                secret,
                expires_at_unix_ms,
            },
        );
        Ok(expires_at_unix_ms)
    }

    /// Forgets any secret `user` has waiting: their sessions are gone, so
    /// nobody could confirm it.
    pub(crate) fn forget(&self, user: UserId) {
        self.pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|_, waiting| waiting.user != user);
    }

    /// The secret waiting for `session` and the step `code` shows for it,
    /// taken out of waiting, if `code` matches at `now_unix_ms`. A wrong
    /// code leaves the secret waiting, for a mistyped code to be tried
    /// again.
    pub(crate) fn confirm(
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
            .remove(&session)
            .filter(|waiting| waiting.expires_at_unix_ms > now_unix_ms)
        else {
            return Err(AccountError::NothingStarted);
        };
        let checked = u64::try_from(now_unix_ms.div_euclid(1000))
            .map_err(|_| internal(anyhow::anyhow!("the clock reads before 1970")))
            .and_then(|now_unix_secs| {
                waiting
                    .secret
                    .verify(code, now_unix_secs, None)
                    .map_err(internal)
            });
        match checked {
            Ok(Some(step)) => Ok((waiting.secret, step)),
            Ok(None) => {
                pending.insert(session, waiting);
                Err(AccountError::CodeRejected)
            }
            Err(error) => {
                pending.insert(session, waiting);
                Err(error)
            }
        }
    }
}

/// Sets `own`'s user's password to `password`, revoking every other
/// session of theirs (`user.password`).
///
/// # Errors
///
/// [`AccountError::PasswordTooShort`], [`AccountError::PasswordTooLong`]
/// or [`AccountError::PasswordCharacter`] for a password the rules refuse,
/// [`AccountError::Busy`] when Argon2id is busy,
/// [`AccountError::SudoEnded`], and [`AccountError::Internal`].
pub async fn set_password(
    database: &Database,
    clock: &Clock,
    permit: Authorized<'_, ops::ChangeOwnCredentials>,
    own: &Session,
    password: &SecretString,
) -> Result<(), AccountError> {
    let hash = hash_password(password).await?;
    database
        .set_password(permit.actor(), own.user.id, &hash, Some(keep(own, clock)))
        .await
        .map_err(written)
}

/// The hash of a new `password`, by the password rules.
///
/// # Errors
///
/// [`AccountError::PasswordTooShort`], [`AccountError::PasswordTooLong`]
/// or [`AccountError::PasswordCharacter`] for a password the rules refuse,
/// [`AccountError::Busy`] when Argon2id is busy, and
/// [`AccountError::Internal`].
pub async fn hash_password(password: &SecretString) -> Result<PasswordHash, AccountError> {
    let password = NewPassword::new(password).map_err(|error| match error {
        AuthError::PasswordTooShort { .. } => AccountError::PasswordTooShort,
        AuthError::PasswordTooLong { .. } => AccountError::PasswordTooLong,
        AuthError::PasswordCharacter => AccountError::PasswordCharacter,
        other => internal(other),
    })?;
    hash_new(password).await.map_err(|error| match error {
        SignInError::Busy => AccountError::Busy,
        other => internal(other),
    })
}

/// Makes a new TOTP secret for `own`'s user, to confirm from `own` before
/// it is forgotten (see [`Enrollments`]): its `otpauth://` URI, shown
/// once, and when it is forgotten.
///
/// # Errors
///
/// [`AccountError::Busy`] when too many enrollments wait, and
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
    let expires = enrollments.hold(own, secret, now_unix_ms)?;
    Ok((uri, expires))
}

/// Confirms the secret waiting for `own` with `code`: TOTP is on for its
/// user, the code's step counted as taken, with new recovery codes
/// returned to show once, all in one transaction that revokes every other
/// session of theirs (`user.totp.set`, `user.recovery.set`).
///
/// # Errors
///
/// [`AccountError::NothingStarted`], [`AccountError::CodeRejected`] for a
/// wrong or malformed code, [`AccountError::SudoEnded`], and
/// [`AccountError::Internal`].
pub async fn confirm_totp(
    database: &Database,
    keyring: &Keyring,
    enrollments: &Enrollments,
    clock: &Clock,
    permit: Authorized<'_, ops::ChangeOwnCredentials>,
    own: &Session,
    code: &SecretString,
) -> Result<Vec<RecoveryCode>, AccountError> {
    let code = TotpCode::new(code).map_err(|_| AccountError::CodeRejected)?;
    let (secret, step) = enrollments.confirm(own.id, &code, clock())?;
    let (codes, hashes) = recovery_codes()?;
    database
        .enroll_totp(
            permit.actor(),
            keyring,
            own.user.id,
            (&secret, step),
            &hashes,
            keep(own, clock),
        )
        .await
        .map_err(written)?;
    Ok(codes)
}

/// Turns `own`'s user's TOTP off (`user.totp.remove`), revoking every
/// other session of theirs. Their recovery codes stay, unused until TOTP
/// is on again, which replaces them.
///
/// # Errors
///
/// [`AccountError::NoTotp`] when there is none,
/// [`AccountError::SecondFactorKept`], [`AccountError::SudoEnded`], and
/// [`AccountError::Internal`].
pub async fn remove_totp(
    database: &Database,
    clock: &Clock,
    permit: Authorized<'_, ops::ChangeOwnCredentials>,
    own: &Session,
) -> Result<(), AccountError> {
    database
        .remove_totp(permit.actor(), own.user.id, Some(keep(own, clock)))
        .await
        .map_err(without_totp)
}

/// Registers the passkey that answers `ceremony`, started by `own`
/// (`user.passkey.add`). As the user's first second factor it comes with new
/// recovery codes, returned to show once, and revokes every other session and
/// API token of theirs.
///
/// # Errors
///
/// [`AccountError::CodeRejected`], [`AccountError::NoRelyingParty`],
/// [`AccountError::PasskeyTaken`], [`AccountError::SudoEnded`], and
/// [`AccountError::Internal`].
pub(crate) async fn add_passkey(
    database: &Database,
    clock: &Clock,
    ceremonies: &Ceremonies,
    permit: Authorized<'_, ops::ChangeOwnCredentials>,
    own: &Session,
    asked: PasskeyAnswered<'_>,
) -> Result<(PasskeyRecord, Vec<RecoveryCode>), AccountError> {
    let party = Party::of(database, asked.on_panel)
        .await
        .map_err(passkey_refused)?;
    let (credential_id, data) = ceremonies
        .finish_registration(&party, own.id, asked.ceremony, asked.credential, clock())
        .map_err(passkey_refused)?;
    let (codes, hashes) = recovery_codes()?;
    let new = NewPasskey {
        user: own.user.id,
        name: asked.name,
        relying_party: party.id,
        credential_id,
        data,
    };
    let (record, first) = database
        .add_passkey(permit.actor(), new, &hashes, keep(own, clock))
        .await
        .map_err(|error| match error {
            DbError::Duplicate { .. } | DbError::Full { .. } => AccountError::PasskeyTaken,
            other => written(other),
        })?;
    Ok((record, if first { codes } else { Vec::new() }))
}

/// Removes passkey `id` of `own`'s user (`user.passkey.remove`), revoking
/// every other session and API token of theirs.
///
/// # Errors
///
/// [`AccountError::NoPasskey`], [`AccountError::SecondFactorKept`],
/// [`AccountError::SudoEnded`], and [`AccountError::Internal`].
pub async fn remove_passkey(
    database: &Database,
    clock: &Clock,
    permit: Authorized<'_, ops::ChangeOwnCredentials>,
    own: &Session,
    id: PasskeyId,
) -> Result<(), AccountError> {
    database
        .remove_passkey(permit.actor(), own.user.id, id, Some(keep(own, clock)))
        .await
        .map_err(|error| match error {
            DbError::NotFound { .. } => AccountError::NoPasskey,
            DbError::SecondFactorKept => AccountError::SecondFactorKept,
            other => written(other),
        })
}

/// An answer to a registration challenge, and what to call the passkey.
pub(crate) struct PasskeyAnswered<'a> {
    pub on_panel: bool,
    pub name: PasskeyName,
    pub ceremony: &'a str,
    pub credential: serde_json::Value,
}

/// A passkey operation that did not go through, as a change that did not.
pub(crate) fn passkey_refused(error: PasskeyError) -> AccountError {
    match error {
        PasskeyError::NoRelyingParty => AccountError::NoRelyingParty,
        PasskeyError::Rejected => AccountError::CodeRejected,
        PasskeyError::Internal(error) => AccountError::Internal(error),
    }
}

/// Replaces `own`'s user's recovery codes (`user.recovery.set`), revoking
/// every other session of theirs, and returns the new ones to show once.
/// They stand in for a second factor, so only a user with one gets them.
///
/// # Errors
///
/// [`AccountError::NoTotp`] for a user without a second factor,
/// [`AccountError::SudoEnded`], and [`AccountError::Internal`].
pub async fn new_recovery_codes(
    database: &Database,
    clock: &Clock,
    permit: Authorized<'_, ops::ChangeOwnCredentials>,
    own: &Session,
) -> Result<Vec<RecoveryCode>, AccountError> {
    let (codes, hashes) = recovery_codes()?;
    database
        .renew_recovery_codes(permit.actor(), own.user.id, &hashes, keep(own, clock))
        .await
        .map_err(without_totp)?;
    Ok(codes)
}

/// New recovery codes, and their hashes to store.
fn recovery_codes() -> Result<(Vec<RecoveryCode>, [RecoveryHash; RECOVERY_CODE_COUNT]), AccountError>
{
    let (codes, hashes): (Vec<RecoveryCode>, Vec<RecoveryHash>) = generate_recovery_codes()
        .map_err(internal)?
        .into_iter()
        .unzip();
    let hashes = hashes
        .try_into()
        .map_err(|_| internal(anyhow::anyhow!("the wrong number of recovery codes")))?;
    Ok((codes, hashes))
}

/// The error of a change that needs TOTP.
fn without_totp(error: DbError) -> AccountError {
    match error {
        DbError::NotFound {
            what: "TOTP secret" | "second factor",
        } => AccountError::NoTotp,
        DbError::SecondFactorKept => AccountError::SecondFactorKept,
        other => written(other),
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
pub(crate) mod tests {
    use axum::http::{HeaderMap, HeaderValue, Method};
    use rakitra_auth::SessionToken;
    use rakitra_crypto::{KeyId, MasterKey};
    use rakitra_db::{Actor, NewSession, Role, SignInProof, User};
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

    /// A session of `user`, in sudo mode until `sudo_until`.
    pub(crate) fn session_of(user: UserId, sudo_until: Option<i64>) -> Session {
        Session {
            id: SessionId::generate(),
            user: User {
                id: user,
                username: "ops".parse().unwrap(),
                role: Role::Owner,
                created_at_unix_ms: 0,
            },
            created_at_unix_ms: 0,
            last_seen_at_unix_ms: 0,
            expires_at_unix_ms: i64::MAX,
            sudo_until_unix_ms: sudo_until,
            source: "test".to_owned(),
            user_agent: None,
        }
    }

    /// A session of a user of its own, in sudo mode for good.
    fn session() -> Session {
        session_of(UserId::generate(), Some(i64::MAX))
    }

    #[test]
    fn a_held_secret_is_confirmed_once_by_its_code() {
        let held = Enrollments::default();
        let own = session();

        let expires = held.hold(&own, rfc_secret(), NOW).unwrap();
        let wrong = held.confirm(own.id, &code("000000"), NOW);
        let right = held.confirm(own.id, &code("287082"), NOW);
        let again = held.confirm(own.id, &code("287082"), NOW);

        assert_eq!(expires, NOW + ENROLL_WINDOW_MS);
        // A wrong code leaves the secret waiting.
        assert!(matches!(wrong, Err(AccountError::CodeRejected)));
        let (secret, step) = right.unwrap();
        assert_eq!(secret.expose_secret(), rfc_secret().expose_secret());
        assert_eq!(step, 1);
        assert!(matches!(again, Err(AccountError::NothingStarted)));
    }

    #[test]
    fn forgetting_a_user_drops_only_their_waiting_secrets() {
        let held = Enrollments::default();
        let (theirs, other) = (session(), session());
        held.hold(&theirs, rfc_secret(), NOW).unwrap();
        held.hold(&other, rfc_secret(), NOW).unwrap();

        held.forget(theirs.user.id);

        let gone = held.confirm(theirs.id, &code("287082"), NOW);
        assert!(matches!(gone, Err(AccountError::NothingStarted)));
        assert!(held.confirm(other.id, &code("287082"), NOW).is_ok());
    }

    #[test]
    fn a_secret_waits_for_its_own_session_until_it_expires() {
        let held = Enrollments::default();
        let (own, other) = (session(), session());
        held.hold(&own, rfc_secret(), NOW - ENROLL_WINDOW_MS)
            .unwrap();

        let elsewhere = held.confirm(other.id, &code("287082"), NOW - 1);
        let last = held.confirm(own.id, &code("287082"), NOW - 1);
        held.hold(&own, rfc_secret(), NOW - ENROLL_WINDOW_MS)
            .unwrap();
        let late = held.confirm(own.id, &code("287082"), NOW);
        let gone = held.confirm(own.id, &code("287082"), NOW - 1);

        assert!(matches!(elsewhere, Err(AccountError::NothingStarted)));
        // The window ends at its last millisecond; past it the secret goes.
        assert!(last.is_ok());
        assert!(matches!(late, Err(AccountError::NothingStarted)));
        assert!(matches!(gone, Err(AccountError::NothingStarted)));
    }

    #[test]
    fn a_secret_waits_no_longer_than_sudo_mode() {
        let held = Enrollments::default();
        let user = UserId::generate();
        let ending = session_of(user, Some(NOW + 1_000));
        let none = session_of(UserId::generate(), None);

        let expires = held.hold(&ending, rfc_secret(), NOW).unwrap();
        let at_once = held.hold(&none, rfc_secret(), NOW).unwrap();
        let after = held.confirm(ending.id, &code("287082"), NOW + 1_000);

        assert_eq!(expires, NOW + 1_000);
        assert_eq!(at_once, NOW);
        assert!(matches!(after, Err(AccountError::NothingStarted)));
        assert!(matches!(
            held.confirm(none.id, &code("287082"), NOW),
            Err(AccountError::NothingStarted)
        ));
    }

    #[test]
    fn a_user_has_one_secret_waiting_whichever_session_started_it() {
        let held = Enrollments::default();
        let user = UserId::generate();
        let (first, second) = (
            session_of(user, Some(i64::MAX)),
            session_of(user, Some(i64::MAX)),
        );
        let stranger = session();
        held.hold(&first, rfc_secret(), NOW).unwrap();
        held.hold(&stranger, rfc_secret(), NOW).unwrap();

        held.hold(&second, rfc_secret(), NOW).unwrap();

        assert!(matches!(
            held.confirm(first.id, &code("287082"), NOW),
            Err(AccountError::NothingStarted)
        ));
        assert!(held.confirm(second.id, &code("287082"), NOW).is_ok());
        assert!(held.confirm(stranger.id, &code("287082"), NOW).is_ok());
    }

    #[test]
    fn a_full_table_refuses_a_newcomer_and_forgets_nobody() {
        let held = Enrollments::default();
        let waiting: Vec<Session> = (0..MAX_PENDING).map(|_| session()).collect();
        for (at, own) in (0_i64..).zip(&waiting) {
            held.hold(own, rfc_secret(), NOW + at).unwrap();
        }

        let newcomer = held.hold(&session(), rfc_secret(), NOW);
        // A user already waiting starts again in their own place.
        let again = held.hold(&waiting[0], rfc_secret(), NOW);
        // Once the first ends, a newcomer finds room.
        let later = session();
        let room = held.hold(&later, rfc_secret(), NOW + ENROLL_WINDOW_MS);

        assert!(matches!(newcomer, Err(AccountError::Busy)));
        assert!(again.is_ok());
        assert!(room.is_ok());
        assert_eq!(held.pending.lock().unwrap().len(), MAX_PENDING);
        // The room was `waiting[0]`'s, held again at `NOW`; the rest wait.
        let now = NOW + ENROLL_WINDOW_MS;
        assert!(matches!(
            held.confirm(waiting[0].id, &code("287082"), now),
            Err(AccountError::NothingStarted)
        ));
        // Still waiting: the code is checked, and is not this step's.
        assert!(matches!(
            held.confirm(waiting[1].id, &code("287082"), now),
            Err(AccountError::CodeRejected)
        ));
    }

    #[tokio::test]
    async fn starting_totp_with_a_full_table_is_busy() {
        let f = fixture().await;
        let held = Enrollments::default();
        for _ in 0..MAX_PENDING {
            held.hold(&session(), rfc_secret(), NOW).unwrap();
        }

        let busy = start_totp(&held, f.permit(), f.own(), NOW);

        assert!(matches!(busy, Err(AccountError::Busy)));
    }

    #[test]
    fn expired_secrets_are_dropped_when_another_is_held() {
        let held = Enrollments::default();
        held.hold(&session(), rfc_secret(), NOW).unwrap();

        held.hold(&session(), rfc_secret(), NOW + ENROLL_WINDOW_MS)
            .unwrap();

        assert_eq!(held.pending.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_clock_before_1970_cannot_confirm() {
        let held = Enrollments::default();
        let own = session();
        held.hold(&own, rfc_secret(), -ENROLL_WINDOW_MS).unwrap();

        let confirmed = held.confirm(own.id, &code("287082"), -1_000);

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
        rakitra_testkit::log::init();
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
        db.sign_in_with(&actor, user.id, &hash(), SignInProof::Password, new)
            .await
            .unwrap()
            .unwrap();
        let mut headers = HeaderMap::new();
        let value = format!("Bearer {}", token.to_text().expose_secret());
        headers.insert("authorization", HeaderValue::from_str(&value).unwrap());
        let caller = Caller::of(&db, Peer::new(1000), &Method::PUT, &headers, &clock())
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

        /// Turns TOTP on with RFC 6238's secret.
        async fn enroll(&self) {
            let held = Enrollments::default();
            held.hold(self.own(), rfc_secret(), NOW).unwrap();
            let code = secret("287082");
            let own = self.own();
            confirm_totp(
                &self.db,
                &self.keyring,
                &held,
                &clock(),
                self.permit(),
                own,
                &code,
            )
            .await
            .unwrap();
        }
    }

    /// A clock that always says `now`.
    fn clock_at(now: i64) -> Clock {
        Arc::new(move || now)
    }

    /// The clock of the tests that use the service: always `NOW`.
    fn clock() -> Clock {
        clock_at(NOW)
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
            let refused = set_password(&f.db, &clock(), f.permit(), f.own(), &secret(typed)).await;
            let error = refused.unwrap_err();
            assert!(error.to_string().contains(expected), "{typed:.20}: {error}");
            assert!(std::error::Error::source(&error).is_none());
        }
        let short = set_password(&f.db, &clock(), f.permit(), f.own(), &secret("short")).await;
        assert!(matches!(short, Err(AccountError::PasswordTooShort)));
        let long = set_password(
            &f.db,
            &clock(),
            f.permit(),
            f.own(),
            &secret(&"x".repeat(5_000)),
        )
        .await;
        assert!(matches!(long, Err(AccountError::PasswordTooLong)));
        let odd = set_password(
            &f.db,
            &clock(),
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

        set_password(
            &f.db,
            &clock(),
            f.permit(),
            f.own(),
            &secret("a brand new password"),
        )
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

        let busy = set_password(
            &f.db,
            &clock(),
            f.permit(),
            f.own(),
            &secret("a brand new password"),
        )
        .await;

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
        held.hold(f.own(), rfc_secret(), NOW).unwrap();

        let malformed = confirm_totp(
            &f.db,
            &f.keyring,
            &held,
            &clock(),
            f.permit(),
            f.own(),
            &secret("12"),
        )
        .await;
        let codes = confirm_totp(
            &f.db,
            &f.keyring,
            &held,
            &clock(),
            f.permit(),
            f.own(),
            &secret("287 082"),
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
        held.hold(f.own(), rfc_secret(), NOW).unwrap();
        confirm_totp(
            &f.db,
            &f.keyring,
            &held,
            &clock(),
            f.permit(),
            f.own(),
            &secret("287082"),
        )
        .await
        .unwrap();

        let removed = remove_totp(&f.db, &clock(), f.permit(), f.own()).await;
        let again = remove_totp(&f.db, &clock(), f.permit(), f.own()).await;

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
    async fn new_recovery_codes_replace_the_old_ones_only_with_totp() {
        let f = fixture().await;
        let user = f.own().user.id;
        let none = new_recovery_codes(&f.db, &clock(), f.permit(), f.own()).await;
        f.enroll().await;

        let first = new_recovery_codes(&f.db, &clock(), f.permit(), f.own())
            .await
            .unwrap();
        let second = new_recovery_codes(&f.db, &clock(), f.permit(), f.own())
            .await
            .unwrap();

        assert!(matches!(none, Err(AccountError::NoTotp)));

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

        let password = set_password(
            &f.db,
            &clock(),
            f.permit(),
            f.own(),
            &secret("a brand new password"),
        )
        .await;
        let removed = remove_totp(&f.db, &clock(), f.permit(), f.own()).await;
        let codes = new_recovery_codes(&f.db, &clock(), f.permit(), f.own()).await;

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

    #[tokio::test]
    async fn a_change_written_after_sudo_mode_is_refused() {
        let f = fixture().await;
        f.enroll().await;
        let ended = NOW + SUDO_WINDOW_MS;

        let password = set_password(
            &f.db,
            &clock_at(ended),
            f.permit(),
            f.own(),
            &secret("a brand new password"),
        )
        .await;
        let codes = new_recovery_codes(&f.db, &clock_at(ended), f.permit(), f.own()).await;
        let removed = remove_totp(&f.db, &clock_at(ended), f.permit(), f.own()).await;
        // Revoked meanwhile, the session cannot confirm what it started.
        let held = Enrollments::default();
        held.hold(f.own(), rfc_secret(), NOW).unwrap();
        let actor = Actor::new("owner", "socket").unwrap();
        let user = f.own().user.id;
        f.db.revoke_sessions(&actor, user, None, NOW).await.unwrap();
        let code = secret("287082");
        let own = f.own();
        let confirmed =
            confirm_totp(&f.db, &f.keyring, &held, &clock(), f.permit(), own, &code).await;

        for refused in [
            password.map(|()| Vec::new()),
            codes,
            removed.map(|()| Vec::new()),
            confirmed,
        ] {
            assert!(
                matches!(refused, Err(AccountError::SudoEnded)),
                "{:?}",
                refused.map(|codes| codes.len())
            );
        }
        assert!(f.db.totp(&f.keyring, user).await.unwrap().is_some());
        assert!(
            f.db.password_hash(user)
                .await
                .unwrap()
                .verify(&secret(PASSWORD))
                .unwrap()
        );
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
            AccountError::SudoEnded,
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
                "busy; try again shortly",
                "no TOTP secret waits for this session",
                "the code is wrong",
                "the user has no such second factor",
                "sudo mode ended before the change was written",
            ]
        );
    }
}
