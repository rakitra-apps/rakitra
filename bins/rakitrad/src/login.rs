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
//! A sign-in is audited when it succeeds (`user.sign_in`). A failure is
//! logged without the username, which may hold a mistyped password; step
//! 2.3 limits how often one may fail.

use rakitra_auth::{AuthError, PasswordHash, RecoveryHash, TotpCode};
use rakitra_core::Username;
use rakitra_crypto::Keyring;
use rakitra_db::{Actor, Database, DbError, SignInProof, User};
use secrecy::SecretString;
use tokio::sync::Semaphore;
use tracing::warn;

/// The second factor of a sign-in.
#[derive(Debug)]
pub enum SecondFactor {
    /// A code from the authenticator app, as typed.
    Totp(SecretString),
    /// One of the account's recovery codes, as typed.
    Recovery(SecretString),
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
    /// Something broke on the way: the database, or the system itself.
    Internal(anyhow::Error),
}

impl std::fmt::Display for SignInError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Failed => "the username, password or code is wrong",
            Self::SecondFactorNeeded => "a TOTP code or a recovery code is needed",
            Self::Busy => "too many sign-ins at once; try again shortly",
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

/// Something broke on the way.
fn internal(error: impl Into<anyhow::Error>) -> SignInError {
    SignInError::Internal(error.into())
}

/// Signs `username` in with `password` and, for an account with TOTP,
/// `second`, at `now_unix_secs`, from `source` (such as `socket` or an IP
/// address). Returns the account.
///
/// # Errors
///
/// [`SignInError::Failed`] for any wrong or reused input,
/// [`SignInError::SecondFactorNeeded`], [`SignInError::Busy`] when the
/// Argon2id queue is full, and [`SignInError::Internal`].
pub async fn sign_in(
    database: &Database,
    keyring: &Keyring,
    username: &str,
    password: &SecretString,
    second: Option<SecondFactor>,
    now_unix_secs: u64,
    source: &str,
) -> Result<User, SignInError> {
    // Checked first, the same for every input: a bad source must not turn
    // a right password into a different answer.
    Actor::new("rakitrad", source).map_err(internal)?;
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
    let matches = verify(&SIGN_INS, hash, password).await?;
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
    let proof = match (totp, second) {
        (TotpState::None, _) => Some(SignInProof::Password),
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
        (TotpState::Unreadable, Some(SecondFactor::Totp(_))) => None,
        (_, Some(SecondFactor::Recovery(typed))) => recovery_proof(database, &user, &typed).await?,
    };
    let actor = Actor::new(user.username.as_str(), source).map_err(internal)?;
    let passed = match proof {
        Some(proof) => database
            .sign_in_with(&actor, user.id, proof)
            .await
            .map_err(internal)?,
        None => false,
    };
    if !passed {
        warn!(source, "a sign-in failed at its second factor");
        return Err(SignInError::Failed);
    }
    Ok(user)
}

/// Sign-ins hashing or waiting to hash at once. Argon2id runs one at a time
/// anyway; past this a sign-in is turned away `Busy` before it takes one of
/// the few blocking threads the database needs too.
const MAX_SIGN_INS: usize = 4;

/// The places for [`MAX_SIGN_INS`].
static SIGN_INS: Semaphore = Semaphore::const_new(MAX_SIGN_INS);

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
mod tests {
    use std::sync::OnceLock;

    use rakitra_auth::{NewPassword, TotpSecret, generate_recovery_codes};
    use rakitra_crypto::{KeyId, MasterKey};
    use rakitra_db::Role;

    use super::*;

    const PASSWORD: &str = "correct horse battery";

    /// The password's hash, made once: Argon2id is slow.
    fn hash() -> PasswordHash {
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
    static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    struct Fixture {
        _turn: tokio::sync::MutexGuard<'static, ()>,
        _dir: tempfile::TempDir,
        db: Database,
        user: User,
    }

    async fn fixture() -> Fixture {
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
        }
    }

    /// Gives `ops` RFC 6238's secret, sealed with `ring`, and returns the
    /// recovery codes as shown.
    async fn enroll(f: &Fixture, ring: &Keyring) -> Vec<String> {
        let actor = Actor::new("owner", "socket").unwrap();
        let totp = TotpSecret::from_bytes(b"12345678901234567890").unwrap();
        f.db.set_totp(&actor, ring, f.user.id, &totp, None)
            .await
            .unwrap();
        let codes = generate_recovery_codes().unwrap();
        let hashes = std::array::from_fn(|at| codes[at].1.clone());
        f.db.set_recovery_codes(&actor, f.user.id, &hashes)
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
        sign_in(
            &f.db,
            keys,
            username,
            &secret(password),
            second,
            59,
            "socket",
        )
        .await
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
    async fn a_bad_source_fails_alike_for_right_and_wrong_passwords() {
        let f = fixture().await;
        let keys = ring(&[1]);
        let bad = "a\u{200e}b";

        let right = sign_in(&f.db, &keys, "ops", &secret(PASSWORD), None, 59, bad).await;
        let wrong = sign_in(&f.db, &keys, "ops", &secret("nope"), None, 59, bad).await;

        for result in [right, wrong] {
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
            (
                SignInError::SecondFactorNeeded,
                "a TOTP code or a recovery code is needed",
            ),
            (
                SignInError::Busy,
                "too many sign-ins at once; try again shortly",
            ),
        ] {
            assert_eq!(error.to_string(), text);
            assert!(std::error::Error::source(&error).is_none());
        }
    }
}
