//! Signing in (step 2.1d, `docs/04-security.md`): a password, then a TOTP
//! code or a recovery code when the account has TOTP.
//!
//! Every way to fail gives the same [`SignInError::Failed`], and costs
//! almost the same: one read of the user and their password hash, whatever
//! the name, then one full Argon2id, against [`PasswordHash::dummy`] when
//! the name is no account, its row does not decode or its hash does not
//! read. What is left is the index lookup itself (`docs/04-security.md`).
//! Only a right password learns more: that a second factor is needed. A code is taken once, by the database's
//! compare-and-set, so two sign-ins with one code get one success.
//!
//! A sign-in that succeeds is audited (`user.sign_in`) and opens a session
//! in the same transaction (step 2.2): its token is shown to the client
//! once, and only its hash is stored. A failure is logged without the
//! username, which may hold a mistyped password.
//!
//! Both signing in and re-authenticating pass [`Throttle`] first (step
//! 2.3): a delayed account or source, or a flood, is answered with
//! [`SignInError::Throttled`] before any password is hashed.

use rakitra_auth::{AuthError, NewPassword, PasswordHash, RecoveryHash, SessionToken, TotpCode};
use rakitra_core::{PasskeyId, Username};
use rakitra_crypto::Keyring;
use rakitra_db::{
    Actor, Database, DbError, NewSession, Reauthentication, Session, SignInProof, User, UserAgent,
};
use secrecy::SecretString;
use tokio::sync::Semaphore;
use tracing::warn;

use crate::passkey::{Assertion, Ceremonies, Party, PasskeyError};
use crate::session::{ABSOLUTE_TIMEOUT_MS, IDLE_TIMEOUT_MS, SUDO_WINDOW_MS, time};
use crate::throttle::{Outcome, RetryAfter, Throttle};

/// A passkey's answer, opaque to the callers of this module.
#[derive(Debug)]
pub struct PasskeyAnswer(pub(crate) Assertion);

/// The second factor of a sign-in.
#[derive(Debug)]
pub enum SecondFactor {
    /// A code from the authenticator app, as typed.
    Totp(SecretString),
    /// One of the account's recovery codes, as typed.
    Recovery(SecretString),
    /// A passkey's answer to a challenge (ADR 0060).
    Passkey(Box<PasskeyAnswer>),
}

/// Why a sign-in did not go through.
#[derive(Debug)]
#[non_exhaustive]
pub enum SignInError {
    /// The username, the password or the second factor is wrong, or the
    /// code was used already. Always the same answer.
    Failed,
    /// The password is right and the account has TOTP: sign in again with
    /// a second factor.
    SecondFactorNeeded,
    /// Too many passwords are being checked at once; try again shortly.
    Busy,
    /// Too many wrong tries on this account, too many tries from this
    /// source that did not sign in, or too many sign-ins under way at
    /// once ([`Throttle`]): try again after the time given. Nothing was
    /// checked.
    Throttled(RetryAfter),
    /// Something broke on the way: the database, or the system itself.
    Internal(anyhow::Error),
}

impl std::fmt::Display for SignInError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Failed => "the username, password or code is wrong",
            Self::SecondFactorNeeded => "a second factor is needed",
            Self::Busy => "too many sign-ins at once; try again shortly",
            Self::Throttled(_) => "too many sign-ins; try again later",
            Self::Internal(_) => "signing in failed",
        })
    }
}

impl std::error::Error for SignInError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Internal(error) => Some(error.as_ref()),
            _ => None,
        }
    }
}

/// One try at signing in.
#[derive(Debug)]
pub struct Attempt<'a> {
    /// The username, as typed.
    pub username: &'a str,
    /// The password, as typed.
    pub password: &'a SecretString,
    /// The second factor, for an account with TOTP.
    pub second: Option<SecondFactor>,
    /// Now, in Unix milliseconds.
    pub now_unix_ms: i64,
    /// Where it comes from, such as `socket` or an IP address.
    pub source: &'a str,
    /// Whether an account without TOTP is refused, as through the panel
    /// domain (ADR 0022).
    pub require_totp: bool,
    /// The client's `User-Agent`, if it sent one.
    pub user_agent: Option<&'a str>,
}

/// A sign-in that went through: the session it opened, and that session's
/// token, to hand to the client once.
#[derive(Debug)]
pub struct SignedIn {
    /// The session, with its user.
    pub session: Session,
    /// Its token; only its hash is stored.
    pub token: SessionToken,
}

/// What a sign-in or a re-authentication showed, to settle its
/// [`Ticket`](crate::throttle::Ticket):
/// success is [`Outcome::Right`], and [`SignInError::Failed`] is
/// [`Outcome::Wrong`] unless the input was `proven` right and only the
/// state had changed meanwhile (the session ended, the password was set
/// again, the code was taken by a twin request). Anything else, such as a
/// second factor still needed, a busy queue or a breakdown, shows neither.
fn outcome<T>(result: &Result<T, SignInError>, proven: bool) -> Outcome {
    match result {
        Ok(_) => Outcome::Right,
        Err(SignInError::Failed) if !proven => Outcome::Wrong,
        Err(_) => Outcome::Neither,
    }
}

/// Something broke on the way.
fn internal(error: impl Into<anyhow::Error>) -> SignInError {
    SignInError::Internal(error.into())
}

/// Signs `attempt.username` in with its password and, for an account with
/// TOTP, its second factor, and opens a session that lasts
/// [`ABSOLUTE_TIMEOUT_MS`] at most and starts in sudo mode for
/// [`SUDO_WINDOW_MS`].
///
/// # Errors
///
/// [`SignInError::Failed`] for any wrong or reused input,
/// [`SignInError::SecondFactorNeeded`], [`SignInError::Throttled`],
/// [`SignInError::Busy`] when the Argon2id queue is full, and
/// [`SignInError::Internal`].
pub async fn sign_in(
    database: &Database,
    keyring: &Keyring,
    throttle: &Throttle,
    attempt: Attempt<'_>,
) -> Result<SignedIn, SignInError> {
    let Attempt {
        username,
        password,
        second,
        now_unix_ms: now,
        source,
        require_totp,
        user_agent,
    } = attempt;
    // Checked first, the same for every input: a bad source or clock must
    // not turn a right password into a different answer.
    Actor::new("rakitrad", source).map_err(internal)?;
    let now_unix_secs = u64::try_from(now.div_euclid(1000))
        .map_err(|_| internal(anyhow::anyhow!("the clock reads before 1970")))?;
    let (Some(expires), Some(sudo)) = (
        now.checked_add(ABSOLUTE_TIMEOUT_MS),
        now.checked_add(SUDO_WINDOW_MS),
    ) else {
        return Err(internal(anyhow::anyhow!(
            "the clock reads past the year 292 million"
        )));
    };
    let ticket = throttle
        .admit(username, source, now)
        .map_err(SignInError::Throttled)?;
    let mut proven = false;
    let result: Result<SignedIn, SignInError> = async {
        let (user, hash, proof) = prove(
            database,
            keyring,
            username,
            password,
            second,
            now_unix_secs,
            source,
        )
        .await?;
        // The same answer as a wrong password, and counted as one, so the
        // public domain cannot be used to try passwords of such accounts.
        let proof = proof.filter(|proof| !(require_totp && matches!(proof, SignInProof::Password)));
        proven = proof.is_some();
        let actor = Actor::new(user.username.as_str(), source).map_err(internal)?;
        let token = SessionToken::generate().map_err(internal)?;
        let session = NewSession {
            token: token.hash(),
            at_unix_ms: now,
            expires_at_unix_ms: expires,
            idle_timeout_ms: IDLE_TIMEOUT_MS,
            sudo_until_unix_ms: Some(sudo),
            user_agent: user_agent.and_then(UserAgent::lossy),
        };
        let opened = match proof {
            Some(proof) => database
                .sign_in_with(&actor, user.id, &hash, proof, session)
                .await
                .map_err(internal)?,
            None => None,
        };
        let Some(session) = opened else {
            warn!(source, "a sign-in failed after its password was checked");
            return Err(SignInError::Failed);
        };
        Ok(SignedIn { session, token })
    }
    .await;
    ticket.settle(outcome(&result, proven));
    result
}

/// One re-authentication of a session, for sudo mode.
#[derive(Debug)]
pub struct Reauth<'a> {
    /// The session to raise.
    pub session: &'a Session,
    /// Its user's password, as typed.
    pub password: &'a SecretString,
    /// The second factor, for an account with TOTP.
    pub second: Option<SecondFactor>,
    /// Now, in Unix milliseconds.
    pub now_unix_ms: i64,
    /// Where it comes from.
    pub source: &'a str,
}

/// Re-authenticates `reauth.session` with its user's password and, for an
/// account with TOTP, a second factor, exactly as signing in checks them:
/// its sudo window then runs [`SUDO_WINDOW_MS`] from now (`user.reauth`).
/// The session is rotated: it goes on under a new id and token, returned
/// here to hand to the client and to act with for the rest of the request,
/// and the old token no longer works.
///
/// # Errors
///
/// The errors of [`sign_in`]; [`SignInError::Failed`] also when the
/// session ended meanwhile.
pub async fn reauth(
    database: &Database,
    keyring: &Keyring,
    throttle: &Throttle,
    reauth: Reauth<'_>,
) -> Result<SignedIn, SignInError> {
    let Reauth {
        session,
        password,
        second,
        now_unix_ms: now,
        source,
    } = reauth;
    Actor::new("rakitrad", source).map_err(internal)?;
    let now_unix_secs = u64::try_from(now.div_euclid(1000))
        .map_err(|_| internal(anyhow::anyhow!("the clock reads before 1970")))?;
    let Some(sudo) = now.checked_add(SUDO_WINDOW_MS) else {
        return Err(internal(anyhow::anyhow!(
            "the clock reads past the year 292 million"
        )));
    };
    let name = session.user.username.as_str();
    let ticket = throttle
        .admit(name, source, now)
        .map_err(SignInError::Throttled)?;
    let mut proven = false;
    let result: Result<SignedIn, SignInError> = async {
        let (user, hash, proof) = prove(
            database,
            keyring,
            name,
            password,
            second,
            now_unix_secs,
            source,
        )
        .await?;
        proven = proof.is_some();
        let actor = Actor::new(user.username.as_str(), source).map_err(internal)?;
        let token = SessionToken::generate().map_err(internal)?;
        // The database checks that the session is the proved user's.
        let raised = match proof {
            Some(proof) => database
                .reauth_with(
                    &actor,
                    &hash,
                    proof,
                    Reauthentication {
                        user: user.id,
                        session: session.id,
                        time: time(now),
                        sudo_until_unix_ms: sudo,
                        token: token.hash(),
                    },
                )
                .await
                .map_err(internal)?,
            None => None,
        };
        let Some(session) = raised else {
            warn!(source, "a re-authentication failed");
            return Err(SignInError::Failed);
        };
        Ok(SignedIn { session, token })
    }
    .await;
    ticket.settle(outcome(&result, proven));
    result
}

/// Checks `password` for `username` and, for an account with TOTP,
/// `second`: the account, the hash the password was checked against (the
/// database takes the proof only while it is still the stored one) and the
/// proof to take, `None` when the second factor is wrong. Every other way
/// to fail is [`SignInError::Failed`], after the same work.
async fn prove(
    database: &Database,
    keyring: &Keyring,
    username: &str,
    password: &SecretString,
    second: Option<SecondFactor>,
    now_unix_secs: u64,
    source: &str,
) -> Result<(User, PasswordHash, Option<SignInProof>), SignInError> {
    // One read for every name, an account's or not, so the cost hardly
    // differs. Names are lowercase; a phone's capital is forgiven. A name
    // longer than any username is read as one that matches nothing.
    let name = if username.len() <= Username::MAX_LEN {
        username.to_ascii_lowercase()
    } else {
        String::new()
    };
    let record = match database.sign_in_record(&name).await {
        Ok(record) => record,
        Err(DbError::Corrupt { .. }) => {
            warn!("an account row does not decode");
            None
        }
        Err(error) => return Err(internal(error)),
    };
    let (user, hash) = match record {
        Some((user, Some(hash))) => (Some(user), hash),
        Some((user, None)) => {
            warn!(user = %user.id, "an account has no readable password hash");
            (None, PasswordHash::dummy())
        }
        None => (None, PasswordHash::dummy()),
    };
    let matches = verify(&SIGN_INS, hash.clone(), password).await?;
    let Some(user) = user.filter(|_| matches) else {
        warn!(source, "a sign-in failed");
        return Err(SignInError::Failed);
    };
    // A TOTP secret that does not open (its key is gone or wrong) or does
    // not decode still means the account has TOTP: only a recovery code
    // lets it in then.
    let totp = match database.totp(keyring, user.id).await {
        Ok(totp) => TotpState::from(totp),
        Err(error @ (DbError::Crypto(_) | DbError::Corrupt { .. })) => {
            warn!(user = %user.id, error = %error, "a TOTP secret does not open; only a recovery code signs this account in");
            TotpState::Unreadable
        }
        Err(error) => return Err(internal(error)),
    };
    let enrolled = !matches!(totp, TotpState::None)
        || database
            .has_second_factor(user.id)
            .await
            .map_err(internal)?;
    if !enrolled {
        return Ok((user, hash, Some(SignInProof::Password)));
    }
    let proof = match (totp, second) {
        (_, None) => return Err(SignInError::SecondFactorNeeded),
        (TotpState::Readable(totp), Some(SecondFactor::Totp(typed))) => match TotpCode::new(&typed)
        {
            Ok(code) => totp
                .secret
                .verify(&code, now_unix_secs, totp.last_step)
                .map_err(internal)?
                .map(|step| SignInProof::TotpStep {
                    serial: totp.serial(),
                    step,
                }),
            Err(_) => None,
        },
        (TotpState::Unreadable | TotpState::None, Some(SecondFactor::Totp(_))) => None,
        (_, Some(SecondFactor::Passkey(answer))) => {
            passkey_proof(database, &user, answer.0, now_unix_secs).await?
        }
        (_, Some(SecondFactor::Recovery(typed))) => recovery_proof(database, &user, &typed).await?,
    };
    Ok((user, hash, proof))
}

/// The proof of a passkey's answer, if it is one of `user`'s.
async fn passkey_proof(
    database: &Database,
    user: &User,
    answer: Assertion,
    now_unix_secs: u64,
) -> Result<Option<SignInProof>, SignInError> {
    let now = i64::try_from(now_unix_secs)
        .unwrap_or(i64::MAX)
        .saturating_mul(1000);
    match answer.verify(database, now).await {
        Ok((owner, id)) => Ok((owner == user.id).then_some(SignInProof::Passkey { id })),
        Err(PasskeyError::Rejected | PasskeyError::NoRelyingParty) => Ok(None),
        Err(PasskeyError::Internal(error)) => Err(SignInError::Internal(error)),
    }
}

/// A sign-in with a passkey alone.
#[derive(Debug)]
pub(crate) struct PasskeyAttempt<'a> {
    pub ceremonies: &'a Ceremonies,
    pub on_panel: bool,
    pub ceremony: &'a str,
    pub credential: serde_json::Value,
    pub now_unix_ms: i64,
    pub source: &'a str,
}

/// Verifies a passkey's answer, or fails as a wrong password does.
async fn passkey_owner(
    database: &Database,
    attempt: PasskeyAttempt<'_>,
) -> Result<(User, PasskeyId), SignInError> {
    let PasskeyAttempt {
        ceremonies,
        on_panel,
        ceremony,
        credential,
        now_unix_ms: now,
        source,
    } = attempt;
    let verified = async {
        let party = Party::of(database, on_panel).await?;
        ceremonies
            .verify(database, &party, ceremony, credential, now)
            .await
    };
    let (owner, id) = match verified.await {
        Ok(found) => found,
        Err(PasskeyError::Rejected | PasskeyError::NoRelyingParty) => {
            warn!(source, "a passkey sign-in failed");
            return Err(SignInError::Failed);
        }
        Err(PasskeyError::Internal(error)) => return Err(SignInError::Internal(error)),
    };
    let user = database
        .users()
        .await
        .map_err(internal)?
        .into_iter()
        .find(|user| user.id == owner)
        .ok_or(SignInError::Failed)?;
    Ok((user, id))
}

/// Signs in with a passkey alone. A signature cannot be guessed, so no
/// account is throttled for it; the challenges are what is bounded.
pub(crate) async fn sign_in_with_passkey(
    database: &Database,
    attempt: PasskeyAttempt<'_>,
    user_agent: Option<&str>,
) -> Result<SignedIn, SignInError> {
    let (now, source) = (attempt.now_unix_ms, attempt.source);
    let (Some(expires), Some(sudo)) = (
        now.checked_add(ABSOLUTE_TIMEOUT_MS),
        now.checked_add(SUDO_WINDOW_MS),
    ) else {
        return Err(internal(anyhow::anyhow!(
            "the clock reads past the year 292 million"
        )));
    };
    let (user, passkey) = passkey_owner(database, attempt).await?;
    let actor = Actor::new(user.username.as_str(), source).map_err(internal)?;
    let token = SessionToken::generate().map_err(internal)?;
    let session = NewSession {
        token: token.hash(),
        at_unix_ms: now,
        expires_at_unix_ms: expires,
        idle_timeout_ms: IDLE_TIMEOUT_MS,
        sudo_until_unix_ms: Some(sudo),
        user_agent: user_agent.and_then(UserAgent::lossy),
    };
    let session = database
        .sign_in_with_passkey(&actor, user.id, passkey, session)
        .await
        .map_err(internal)?
        .ok_or(SignInError::Failed)?;
    Ok(SignedIn { session, token })
}

/// Re-authenticates `session` with a passkey of its user's alone.
pub(crate) async fn reauth_with_passkey(
    database: &Database,
    attempt: PasskeyAttempt<'_>,
    session: &Session,
) -> Result<SignedIn, SignInError> {
    let (now, source) = (attempt.now_unix_ms, attempt.source);
    let Some(sudo) = now.checked_add(SUDO_WINDOW_MS) else {
        return Err(internal(anyhow::anyhow!(
            "the clock reads past the year 292 million"
        )));
    };
    let (user, passkey) = passkey_owner(database, attempt).await?;
    if user.id != session.user.id {
        return Err(SignInError::Failed);
    }
    let actor = Actor::new(user.username.as_str(), source).map_err(internal)?;
    let token = SessionToken::generate().map_err(internal)?;
    let to = Reauthentication {
        user: user.id,
        session: session.id,
        time: time(now),
        sudo_until_unix_ms: sudo,
        token: token.hash(),
    };
    let session = database
        .reauth_with_passkey(&actor, passkey, to)
        .await
        .map_err(internal)?
        .ok_or(SignInError::Failed)?;
    Ok(SignedIn { session, token })
}

/// Sign-ins hashing or waiting to hash at once. Argon2id runs one at a time
/// anyway; past this a sign-in is turned away `Busy` before it takes one of
/// the few blocking threads the database needs too.
const MAX_SIGN_INS: usize = 4;

/// The places for [`MAX_SIGN_INS`].
static SIGN_INS: Semaphore = Semaphore::const_new(MAX_SIGN_INS);

/// The places for [`MAX_SIGN_INS`], for a test to fill.
#[cfg(test)]
pub(crate) fn sign_in_places() -> &'static Semaphore {
    &SIGN_INS
}

/// An account's TOTP, as far as signing in cares.
enum TotpState {
    /// No TOTP: the password is enough.
    None,
    /// A secret that opened.
    Readable(rakitra_db::Totp),
    /// A secret whose key is gone or wrong.
    Unreadable,
}

impl From<Option<rakitra_db::Totp>> for TotpState {
    fn from(totp: Option<rakitra_db::Totp>) -> Self {
        totp.map_or(Self::None, Self::Readable)
    }
}

/// Runs Argon2id off the async runtime, holding one of `places` until the
/// hash is done: a sign-in dropped half-way (its client gone) still holds
/// its place while its Argon2id waits or runs.
async fn verify(
    places: &'static Semaphore,
    hash: PasswordHash,
    password: &SecretString,
) -> Result<bool, SignInError> {
    let Ok(place) = places.try_acquire() else {
        return Err(SignInError::Busy);
    };
    let password = password.clone();
    let verified = tokio::task::spawn_blocking(move || {
        let _place = place;
        hash.verify(&password)
    })
    .await
    .map_err(internal)?;
    match verified {
        Ok(matches) => Ok(matches),
        Err(AuthError::Busy) => Err(SignInError::Busy),
        Err(error) => Err(internal(error)),
    }
}

/// Hashes a new password off the async runtime, in one of the places
/// sign-ins take ([`MAX_SIGN_INS`]): a flood of password changes cannot
/// starve sign-ins of Argon2id, nor the other way round.
///
/// # Errors
///
/// [`SignInError::Busy`] when every place is taken, and
/// [`SignInError::Internal`] when hashing fails.
pub(crate) async fn hash_new(password: NewPassword) -> Result<PasswordHash, SignInError> {
    let Ok(place) = SIGN_INS.try_acquire() else {
        return Err(SignInError::Busy);
    };
    let hashed = tokio::task::spawn_blocking(move || {
        let _place = place;
        PasswordHash::new(&password)
    })
    .await
    .map_err(internal)?;
    match hashed {
        Ok(hash) => Ok(hash),
        Err(AuthError::Busy) => Err(SignInError::Busy),
        Err(error) => Err(internal(error)),
    }
}

/// The proof for the recovery code `typed`, if it is one of the account's.
async fn recovery_proof(
    database: &Database,
    user: &User,
    typed: &SecretString,
) -> Result<Option<SignInProof>, SignInError> {
    let Some(hash) = RecoveryHash::of(typed) else {
        return Ok(None);
    };
    let stored = database.recovery_codes(user.id).await.map_err(internal)?;
    let hashes: Vec<RecoveryHash> = stored.iter().map(|code| code.hash.clone()).collect();
    Ok(hash
        .find_in(&hashes)
        .and_then(|at| stored.get(at))
        .map(|code| SignInProof::Recovery {
            slot: code.slot,
            hash: *hash.as_bytes(),
        }))
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
pub(crate) mod tests {
    use std::sync::OnceLock;

    use rakitra_auth::{NewPassword, TotpSecret, generate_recovery_codes};
    use rakitra_crypto::{KeyId, MasterKey};
    use rakitra_db::Role;

    use super::*;

    pub(crate) const PASSWORD: &str = "correct horse battery";

    /// The password's hash, made once: Argon2id is slow.
    pub(crate) fn hash() -> PasswordHash {
        static HASH: OnceLock<PasswordHash> = OnceLock::new();
        HASH.get_or_init(|| {
            PasswordHash::new(&NewPassword::new(&secret(PASSWORD)).unwrap()).unwrap()
        })
        .clone()
    }

    fn secret(text: &str) -> SecretString {
        SecretString::from(text.to_owned())
    }

    fn ring(ids: &[u8]) -> Keyring {
        Keyring::new(
            ids.iter().map(|&n| {
                MasterKey::from_bytes(KeyId::new(u32::from(n)).unwrap(), &[n; 32]).unwrap()
            }),
        )
        .unwrap()
    }

    /// Tests sign in one at a time, so the process-wide limit of
    /// [`MAX_SIGN_INS`] never turns one of them away.
    pub(crate) static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    struct Fixture {
        _turn: tokio::sync::MutexGuard<'static, ()>,
        _dir: tempfile::TempDir,
        db: Database,
        user: User,
        throttle: Throttle,
    }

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
        Fixture {
            _turn: turn,
            _dir: dir,
            db,
            user,
            throttle: Throttle::new(0),
        }
    }

    /// Gives `ops` RFC 6238's secret, sealed with `ring`, and returns the
    /// recovery codes as shown.
    async fn enroll(f: &Fixture, ring: &Keyring) -> Vec<String> {
        let actor = Actor::new("owner", "socket").unwrap();
        let totp = TotpSecret::from_bytes(b"12345678901234567890").unwrap();
        f.db.set_totp(&actor, ring, f.user.id, &totp, None, None)
            .await
            .unwrap();
        let codes = generate_recovery_codes().unwrap();
        let hashes = std::array::from_fn(|at| codes[at].1.clone());
        f.db.set_recovery_codes(&actor, f.user.id, &hashes, None)
            .await
            .unwrap();
        codes
            .iter()
            .map(|(code, _)| code.expose_secret().to_owned())
            .collect()
    }

    /// Signs in as `username` with `password` and `second` at second 59,
    /// when RFC 6238's secret shows 287082.
    async fn try_in(
        f: &Fixture,
        keys: &Keyring,
        username: &str,
        password: &str,
        second: Option<SecondFactor>,
    ) -> Result<User, SignInError> {
        let password = secret(password);
        let attempt = Attempt {
            username,
            password: &password,
            second,
            now_unix_ms: 59_000,
            source: "socket",
            require_totp: false,
            user_agent: None,
        };
        sign_in(&f.db, keys, &f.throttle, attempt)
            .await
            .map(|signed| signed.session.user)
    }

    /// An attempt as `ops` with the right password, at `now_unix_ms`, from
    /// `source`.
    fn right<'a>(password: &'a SecretString, now_unix_ms: i64, source: &'a str) -> Attempt<'a> {
        Attempt {
            username: "ops",
            password,
            second: None,
            now_unix_ms,
            source,
            require_totp: false,
            user_agent: Some("rakitra-cli/0.1\n"),
        }
    }

    fn totp(code: &str) -> SecondFactor {
        SecondFactor::Totp(secret(code))
    }

    fn recovery(code: &str) -> SecondFactor {
        SecondFactor::Recovery(secret(code))
    }

    fn failed(result: &Result<User, SignInError>) -> bool {
        matches!(result, Err(SignInError::Failed))
    }

    #[tokio::test]
    async fn a_right_password_signs_in_and_is_audited() {
        let f = fixture().await;

        let user = try_in(&f, &ring(&[1]), "ops", PASSWORD, None)
            .await
            .unwrap();

        assert_eq!(user, f.user);
        let events = f.db.audit_events(0, 100).await.unwrap();
        let last = events.last().unwrap();
        assert_eq!(
            (
                last.action.as_str(),
                last.actor.as_str(),
                last.source.as_str()
            ),
            ("user.sign_in", "ops", "socket")
        );
    }

    #[tokio::test]
    async fn every_wrong_input_gets_the_same_answer() {
        let f = fixture().await;
        let keys = ring(&[1]);

        let cases = [
            try_in(&f, &keys, "ops", "correct horse batterY", None).await,
            try_in(&f, &keys, "nobody", PASSWORD, None).await,
            try_in(&f, &keys, "Not A Name", PASSWORD, None).await,
            try_in(&f, &keys, "", "", None).await,
        ];

        for result in cases {
            let error = result.unwrap_err();
            assert!(matches!(error, SignInError::Failed), "{error:?}");
            assert_eq!(error.to_string(), "the username, password or code is wrong");
        }
        // Only the account's own creation is audited.
        assert_eq!(f.db.audit_events(0, 100).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn an_account_with_totp_needs_a_code_and_takes_each_once() {
        let f = fixture().await;
        let keys = ring(&[1]);
        enroll(&f, &keys).await;

        let password_only = try_in(&f, &keys, "ops", PASSWORD, None).await;
        let wrong_password =
            try_in(&f, &keys, "ops", "wrong password!", Some(totp("287082"))).await;
        let wrong_code = try_in(&f, &keys, "ops", PASSWORD, Some(totp("000000"))).await;
        let malformed = try_in(&f, &keys, "ops", PASSWORD, Some(totp("12 34"))).await;
        let right = try_in(&f, &keys, "ops", PASSWORD, Some(totp("287 082"))).await;
        let replayed = try_in(&f, &keys, "ops", PASSWORD, Some(totp("287082"))).await;

        assert!(matches!(
            password_only,
            Err(SignInError::SecondFactorNeeded)
        ));
        assert!(failed(&wrong_password), "a wrong password learns nothing");
        assert!(failed(&wrong_code));
        assert!(failed(&malformed));
        assert_eq!(right.unwrap(), f.user);
        assert!(failed(&replayed), "a code is taken once");
    }

    #[tokio::test]
    async fn a_recovery_code_signs_in_once() {
        let f = fixture().await;
        let keys = ring(&[1]);
        let codes = enroll(&f, &keys).await;

        let first = try_in(&f, &keys, "ops", PASSWORD, Some(recovery(&codes[2]))).await;
        let again = try_in(&f, &keys, "ops", PASSWORD, Some(recovery(&codes[2]))).await;
        let unknown = try_in(
            &f,
            &keys,
            "ops",
            PASSWORD,
            Some(recovery("0000-0000-0000-0000")),
        )
        .await;
        let garbage = try_in(&f, &keys, "ops", PASSWORD, Some(recovery("not a code"))).await;

        assert_eq!(first.unwrap(), f.user);
        assert!(failed(&again));
        assert!(failed(&unknown));
        assert!(failed(&garbage));
        assert_eq!(f.db.recovery_codes(f.user.id).await.unwrap().len(), 9);
    }

    #[tokio::test]
    async fn an_unreadable_totp_secret_leaves_only_recovery_codes() {
        let f = fixture().await;
        let codes = enroll(&f, &ring(&[1])).await;
        // Key 1 is gone: the secret no longer opens.
        let keys = ring(&[2]);

        let password_only = try_in(&f, &keys, "ops", PASSWORD, None).await;
        let code = try_in(&f, &keys, "ops", PASSWORD, Some(totp("287082"))).await;
        let recovered = try_in(&f, &keys, "ops", PASSWORD, Some(recovery(&codes[0]))).await;

        assert!(matches!(
            password_only,
            Err(SignInError::SecondFactorNeeded)
        ));
        assert!(failed(&code));
        assert_eq!(recovered.unwrap(), f.user);
    }

    #[tokio::test]
    async fn a_password_changed_after_it_was_checked_opens_no_session() {
        let f = fixture().await;
        let keys = ring(&[1]);
        let typed = secret(PASSWORD);
        let (user, checked, proof) = prove(&f.db, &keys, "ops", &typed, None, 59, "socket")
            .await
            .unwrap();
        // The change lands between the check and the session.
        let actor = Actor::new("ops", "socket").unwrap();
        f.db.set_password(&actor, user.id, &PasswordHash::dummy(), None)
            .await
            .unwrap();
        let session = NewSession {
            token: SessionToken::generate().unwrap().hash(),
            at_unix_ms: 59_000,
            expires_at_unix_ms: 60_000,
            idle_timeout_ms: IDLE_TIMEOUT_MS,
            sudo_until_unix_ms: None,
            user_agent: None,
        };

        let opened =
            f.db.sign_in_with(&actor, user.id, &checked, proof.unwrap(), session)
                .await
                .unwrap();

        assert!(opened.is_none(), "{opened:?}");
    }

    #[tokio::test]
    async fn a_sign_in_opens_a_session_found_by_its_token() {
        let f = fixture().await;
        let password = secret(PASSWORD);
        let now = 1_796_947_200_000;

        let signed = sign_in(
            &f.db,
            &ring(&[1]),
            &f.throttle,
            right(&password, now, "203.0.113.7"),
        )
        .await
        .unwrap();
        let time = rakitra_db::SessionTime {
            now_unix_ms: now + 1,
            idle_timeout_ms: crate::session::IDLE_TIMEOUT_MS,
        };
        let found = f.db.session(signed.token.hash(), time).await.unwrap();

        assert_eq!(found.as_ref(), Some(&signed.session));
        let session = signed.session;
        assert_eq!(session.user, f.user);
        assert_eq!(session.created_at_unix_ms, now);
        assert_eq!(session.expires_at_unix_ms, now + 12 * 3_600_000);
        assert_eq!(session.sudo_until_unix_ms, Some(now + 10 * 60_000));
        assert_eq!(session.source, "203.0.113.7");
        let agent = session.user_agent.as_ref().map(UserAgent::as_str);
        assert_eq!(agent, Some("rakitra-cli/0.1?"));
    }

    /// Signs `ops` in at `now` and returns the session, with no sudo
    /// window left after `now + SUDO_WINDOW_MS`.
    async fn signed_in(f: &Fixture, keys: &Keyring, now: i64) -> Session {
        let password = secret(PASSWORD);
        let mut attempt = right(&password, now, "socket");
        attempt.second = None;
        sign_in(&f.db, keys, &f.throttle, attempt)
            .await
            .unwrap()
            .session
    }

    async fn try_reauth(
        f: &Fixture,
        keys: &Keyring,
        session: &Session,
        password: &str,
        second: Option<SecondFactor>,
        now: i64,
    ) -> Result<SignedIn, SignInError> {
        let password = secret(password);
        let attempt = Reauth {
            session,
            password: &password,
            second,
            now_unix_ms: now,
            source: "socket",
        };
        reauth(&f.db, keys, &f.throttle, attempt).await
    }

    #[tokio::test]
    async fn reauth_opens_a_fresh_sudo_window() {
        let f = fixture().await;
        let keys = ring(&[1]);
        let start = 1_796_947_200_000;
        let session = signed_in(&f, &keys, start).await;
        let later = start + 20 * 60_000;
        assert!(!session.in_sudo(later));

        let raised = try_reauth(&f, &keys, &session, PASSWORD, None, later)
            .await
            .unwrap();

        let found = f.db.sessions(f.user.id, time(later)).await.unwrap();
        assert_eq!(found, std::slice::from_ref(&raised.session));
        assert_eq!(found[0].sudo_until_unix_ms, Some(later + SUDO_WINDOW_MS));
        assert_ne!(raised.session.id, session.id);
        let by_token = f.db.session(raised.token.hash(), time(later)).await;
        assert_eq!(by_token.unwrap(), Some(raised.session));
        let events = f.db.audit_events(0, 100).await.unwrap();
        assert_eq!(events.last().unwrap().action, "user.reauth");
    }

    #[tokio::test]
    async fn reauth_checks_the_password_and_second_factor_like_signing_in() {
        let f = fixture().await;
        let keys = ring(&[1]);
        // 1970: RFC 6238's secret shows 287082 at second 59. A recovery
        // code signs in, so the TOTP step is still free for the reauth.
        let codes = enroll(&f, &keys).await;
        let password = secret(PASSWORD);
        let mut attempt = right(&password, 59_000, "socket");
        attempt.second = Some(recovery(&codes[0]));
        let session = sign_in(&f.db, &keys, &f.throttle, attempt)
            .await
            .unwrap()
            .session;

        let wrong = try_reauth(&f, &keys, &session, "wrong password!", None, 59_000).await;
        let needs = try_reauth(&f, &keys, &session, PASSWORD, None, 59_000).await;
        let right_code =
            try_reauth(&f, &keys, &session, PASSWORD, Some(totp("287082")), 59_000).await;
        let replayed =
            try_reauth(&f, &keys, &session, PASSWORD, Some(totp("287082")), 59_000).await;

        let user = |signed: SignedIn| signed.session.user;
        assert!(failed(&wrong.map(user)));
        assert!(matches!(needs, Err(SignInError::SecondFactorNeeded)));
        let session = right_code.unwrap().session;
        // The rotated session is the one to use now.
        let again = try_reauth(&f, &keys, &session, PASSWORD, Some(totp("287082")), 59_000).await;
        assert!(failed(&again.map(user)));
        assert!(failed(&replayed.map(user)));
    }

    #[tokio::test]
    async fn reauth_of_an_ended_session_fails() {
        let f = fixture().await;
        let keys = ring(&[1]);
        let start = 1_796_947_200_000;
        let session = signed_in(&f, &keys, start).await;

        let idle = try_reauth(&f, &keys, &session, PASSWORD, None, start + IDLE_TIMEOUT_MS).await;

        assert!(matches!(idle, Err(SignInError::Failed)), "{idle:?}");
    }

    #[tokio::test]
    async fn reauth_proves_the_session_s_own_user_not_another() {
        let f = fixture().await;
        let keys = ring(&[1]);
        let start = 1_796_947_200_000;
        let session = signed_in(&f, &keys, start).await;
        let actor = Actor::new("owner", "socket").unwrap();
        let dev =
            f.db.create_user(&actor, &"dev".parse().unwrap(), Role::Owner, &hash())
                .await
                .unwrap();
        let mut forged = session.clone();
        forged.user = dev;

        let refused = try_reauth(&f, &keys, &forged, PASSWORD, None, start + 1).await;

        assert!(matches!(refused, Err(SignInError::Failed)), "{refused:?}");
        let time = crate::session::time(start + 1);
        let found = f.db.sessions(f.user.id, time).await.unwrap();
        assert_eq!(found, [session]);
    }

    #[tokio::test]
    async fn reauth_with_a_bad_source_or_clock_fails_inside() {
        let f = fixture().await;
        let keys = ring(&[1]);
        let session = signed_in(&f, &keys, 1_796_947_200_000).await;
        let password = secret(PASSWORD);
        let attempt = |now_unix_ms, source| Reauth {
            session: &session,
            password: &password,
            second: None,
            now_unix_ms,
            source,
        };

        let results = [
            reauth(
                &f.db,
                &keys,
                &f.throttle,
                attempt(1_796_947_200_001, "a\u{200e}b"),
            )
            .await,
            reauth(&f.db, &keys, &f.throttle, attempt(-1, "socket")).await,
            reauth(&f.db, &keys, &f.throttle, attempt(i64::MAX, "socket")).await,
        ];

        for result in results {
            assert!(
                matches!(result, Err(SignInError::Internal(_))),
                "{result:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_clock_out_of_range_fails_alike_for_right_and_wrong_passwords() {
        let f = fixture().await;
        let keys = ring(&[1]);
        let (good, nope) = (secret(PASSWORD), secret("nope"));

        let results = [
            sign_in(&f.db, &keys, &f.throttle, right(&good, -1, "socket")).await,
            sign_in(&f.db, &keys, &f.throttle, right(&nope, -1, "socket")).await,
            sign_in(&f.db, &keys, &f.throttle, right(&good, i64::MAX, "socket")).await,
            sign_in(
                &f.db,
                &keys,
                &f.throttle,
                right(&good, i64::MAX - SUDO_WINDOW_MS, "socket"),
            )
            .await,
        ];

        for result in results {
            assert!(
                matches!(result, Err(SignInError::Internal(_))),
                "{result:?}"
            );
        }
        // Nothing was audited but the account's creation.
        assert_eq!(f.db.audit_events(0, 100).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_bad_source_fails_alike_for_right_and_wrong_passwords() {
        let f = fixture().await;
        let keys = ring(&[1]);
        let bad = "a\u{200e}b";

        let (good, nope) = (secret(PASSWORD), secret("nope"));
        let right_one = sign_in(&f.db, &keys, &f.throttle, right(&good, 59_000, bad)).await;
        let wrong = sign_in(&f.db, &keys, &f.throttle, right(&nope, 59_000, bad)).await;

        for result in [right_one, wrong] {
            assert!(
                matches!(result, Err(SignInError::Internal(_))),
                "{result:?}"
            );
        }
    }

    #[tokio::test]
    async fn an_account_without_a_readable_hash_fails_like_any_other() {
        let f = fixture().await;
        let keys = ring(&[1]);
        let long = "a".repeat(33);

        let too_long = try_in(&f, &keys, &long, PASSWORD, None).await;
        f.db.damage_credential(f.user.id, "password").await.unwrap();
        let damaged = try_in(&f, &keys, "ops", PASSWORD, None).await;

        assert!(failed(&too_long));
        assert!(failed(&damaged));
    }

    #[tokio::test]
    async fn an_account_row_that_does_not_decode_fails_like_any_other() {
        let f = fixture().await;
        f.db.damage_user(f.user.id).await.unwrap();

        let damaged = try_in(&f, &ring(&[1]), "ops", PASSWORD, None).await;

        assert!(failed(&damaged));
    }

    #[tokio::test]
    async fn a_totp_row_that_does_not_decode_leaves_only_recovery_codes() {
        let f = fixture().await;
        let keys = ring(&[1]);
        let codes = enroll(&f, &keys).await;
        f.db.damage_credential(f.user.id, "totp").await.unwrap();

        let code = try_in(&f, &keys, "ops", PASSWORD, Some(totp("287082"))).await;
        let recovered = try_in(&f, &keys, "ops", PASSWORD, Some(recovery(&codes[0]))).await;

        assert!(failed(&code));
        assert_eq!(recovered.unwrap(), f.user);
    }

    #[tokio::test]
    async fn a_full_sign_in_queue_turns_one_away_before_hashing() {
        static PLACES: Semaphore = Semaphore::const_new(1);
        let _turn = TURN.lock().await;
        let taken = PLACES.try_acquire().unwrap();

        let busy = verify(&PLACES, PasswordHash::dummy(), &secret(PASSWORD)).await;

        assert!(matches!(busy, Err(SignInError::Busy)), "{busy:?}");
        drop(taken);
        assert!(
            !verify(&PLACES, PasswordHash::dummy(), &secret(PASSWORD))
                .await
                .unwrap()
        );
    }

    #[test]
    fn a_dropped_sign_in_keeps_its_place_until_its_hash_is_done() {
        use std::future::Future;
        use std::task::{Context, Poll, Waker};

        static PLACES: Semaphore = Semaphore::const_new(1);
        // One blocking thread, held, so the sign-in's Argon2id must queue.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .max_blocking_threads(1)
            .build()
            .unwrap();
        let turn = runtime.block_on(TURN.lock());
        let (started, has_started) = std::sync::mpsc::channel();
        let (release, released) = std::sync::mpsc::channel::<()>();
        let blocker = runtime.spawn_blocking(move || {
            started.send(()).unwrap();
            released.recv().unwrap();
        });
        has_started.recv().unwrap();

        let held = runtime.block_on(async {
            let password = secret(PASSWORD);
            let mut sign_in = Box::pin(verify(&PLACES, PasswordHash::dummy(), &password));
            let polled = sign_in
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop()));
            assert!(matches!(polled, Poll::Pending));
            drop(sign_in);
            PLACES.available_permits()
        });
        release.send(()).unwrap();
        runtime.block_on(blocker).unwrap();
        let place = runtime.block_on(PLACES.acquire()).unwrap();
        drop((place, turn));

        assert_eq!(held, 0);
    }

    #[tokio::test]
    async fn a_capital_in_the_username_is_forgiven() {
        let f = fixture().await;

        let user = try_in(&f, &ring(&[1]), "Ops", PASSWORD, None)
            .await
            .unwrap();

        assert_eq!(user, f.user);
    }

    #[test]
    fn errors_say_what_happened_and_keep_their_cause() {
        let internal = internal(DbError::Corrupt { what: "x" });

        assert_eq!(internal.to_string(), "signing in failed");
        assert!(std::error::Error::source(&internal).is_some());
        for (error, text) in [
            (
                SignInError::Failed,
                "the username, password or code is wrong",
            ),
            (SignInError::SecondFactorNeeded, "a second factor is needed"),
            (
                SignInError::Busy,
                "too many sign-ins at once; try again shortly",
            ),
            (
                SignInError::Throttled(RetryAfter::new(1)),
                "too many sign-ins; try again later",
            ),
        ] {
            assert_eq!(error.to_string(), text);
            assert!(std::error::Error::source(&error).is_none());
        }
    }

    #[tokio::test]
    async fn an_account_is_held_after_five_failures_and_cleared_by_success() {
        let f = fixture().await;
        let keys = ring(&[1]);
        let (good, nope) = (secret(PASSWORD), secret("wrong horse battery"));
        let now = 1_796_947_200_000;
        let go = |password, now, source| {
            sign_in(&f.db, &keys, &f.throttle, right(password, now, source))
        };

        for n in 0..5 {
            let wrong = go(&nope, now, "203.0.113.7").await;
            assert!(matches!(wrong, Err(SignInError::Failed)), "{n}: {wrong:?}");
        }
        // Even the right password, from elsewhere, waits out the delay.
        let held = go(&good, now + 999, "198.51.100.1").await;
        let through = go(&good, now + 1_000, "198.51.100.1").await;
        for n in 0..4 {
            let wrong = go(&nope, now + 1_000, "192.0.2.1").await;
            assert!(matches!(wrong, Err(SignInError::Failed)), "{n}: {wrong:?}");
        }
        let again = go(&good, now + 1_000, "192.0.2.1").await;

        assert!(
            matches!(&held, Err(SignInError::Throttled(retry)) if retry.ms() == 1),
            "{held:?}"
        );
        assert!(through.is_ok(), "{through:?}");
        assert!(again.is_ok(), "{again:?}");
    }

    #[tokio::test]
    async fn failed_reauths_hold_the_session_s_account() {
        let f = fixture().await;
        let keys = ring(&[1]);
        let now = 1_796_947_200_000;
        let session = signed_in(&f, &keys, now).await;

        for n in 0..5 {
            let wrong = try_reauth(&f, &keys, &session, "wrong horse battery", None, now + 1).await;
            assert!(matches!(wrong, Err(SignInError::Failed)), "{n}: {wrong:?}");
        }
        let held = try_reauth(&f, &keys, &session, PASSWORD, None, now + 2).await;
        let password = secret(PASSWORD);
        let signing_in = sign_in(
            &f.db,
            &keys,
            &f.throttle,
            right(&password, now + 2, "socket"),
        )
        .await;

        assert!(
            matches!(&held, Err(SignInError::Throttled(retry)) if retry.ms() == 999),
            "{held:?}"
        );
        assert!(
            matches!(signing_in, Err(SignInError::Throttled(_))),
            "{signing_in:?}"
        );
        let found = f.db.sessions(f.user.id, time(now + 2)).await.unwrap();
        assert_eq!(found, [session]);
    }

    #[test]
    fn only_a_wrong_input_counts_as_a_failure() {
        let failed: Result<(), _> = Err(SignInError::Failed);
        assert_eq!(outcome(&Ok(()), false), Outcome::Right);
        assert_eq!(outcome(&Ok(()), true), Outcome::Right);
        assert_eq!(outcome(&failed, false), Outcome::Wrong);
        assert_eq!(outcome(&failed, true), Outcome::Neither);
        let others: [fn() -> SignInError; 4] = [
            || SignInError::SecondFactorNeeded,
            || SignInError::Busy,
            || SignInError::Throttled(RetryAfter::new(1)),
            || internal(DbError::Corrupt { what: "x" }),
        ];
        for other in others {
            let result: Result<(), _> = Err(other());
            assert_eq!(outcome(&result, false), Outcome::Neither, "{result:?}");
        }
    }

    #[tokio::test]
    async fn a_right_password_on_an_ended_session_is_not_a_wrong_try() {
        let f = fixture().await;
        let keys = ring(&[1]);
        let now = 1_796_947_200_000;
        let session = signed_in(&f, &keys, now).await;
        let ended = now + IDLE_TIMEOUT_MS;

        for n in 0..6 {
            let late = try_reauth(&f, &keys, &session, PASSWORD, None, ended).await;
            assert!(matches!(late, Err(SignInError::Failed)), "{n}: {late:?}");
        }
        let password = secret(PASSWORD);
        let again = sign_in(
            &f.db,
            &keys,
            &f.throttle,
            right(&password, ended, "203.0.113.7"),
        )
        .await;

        assert!(again.is_ok(), "{again:?}");
    }
}
