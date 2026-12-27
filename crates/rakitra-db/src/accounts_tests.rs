//! Accounts: migration 0005's CHECKs and the repository, that what it stores
//! keeps no credential in the clear, and that a TOTP step and a recovery
//! code are each taken once.

use std::sync::OnceLock;

use rakitra_auth::{
    NewPassword, PasswordHash, RecoveryHash, SessionToken, TotpSecret, generate_recovery_codes,
};
use rakitra_core::{UserId, Username};
use rakitra_crypto::{KeyId, Keyring, MasterKey};
use rusqlite::params;
use secrecy::SecretString;

use crate::{Actor, AuditEvent, Database, DbError, NewSession, Role, User};

/// A password hash made once: Argon2id is slow, and the tests need only
/// one to verify.
pub(crate) fn hash() -> PasswordHash {
    static HASH: OnceLock<PasswordHash> = OnceLock::new();
    HASH.get_or_init(|| {
        let password = SecretString::from("correct horse battery".to_owned());
        PasswordHash::new(&NewPassword::new(&password).unwrap()).unwrap()
    })
    .clone()
}

struct Fixture {
    parent: tempfile::TempDir,
    db: Database,
    user: User,
}

async fn fixture() -> Fixture {
    let parent = tempfile::tempdir().unwrap();
    let db = Database::open(&parent.path().join("data")).unwrap();
    let user = db
        .create_user(&owner(), &name("ops"), Role::Owner, &hash())
        .await
        .unwrap();
    Fixture { parent, db, user }
}

fn owner() -> Actor {
    Actor::new("owner", "socket").unwrap()
}

fn name(text: &str) -> Username {
    text.parse().unwrap()
}

fn key(n: u8) -> MasterKey {
    MasterKey::from_bytes(KeyId::new(u32::from(n)).unwrap(), &[n; 32]).unwrap()
}

pub(crate) fn ring(ids: &[u8]) -> Keyring {
    Keyring::new(ids.iter().copied().map(key)).unwrap()
}

fn id(n: u32) -> KeyId {
    KeyId::new(n).unwrap()
}

/// RFC 6238's test secret.
pub(crate) fn secret() -> TotpSecret {
    TotpSecret::from_bytes(b"12345678901234567890").unwrap()
}

pub(crate) fn recovery() -> ([String; 10], [RecoveryHash; 10]) {
    let codes = generate_recovery_codes().unwrap();
    let shown = std::array::from_fn(|at| codes[at].0.expose_secret().to_owned());
    let hashes = std::array::from_fn(|at| codes[at].1.clone());
    (shown, hashes)
}

/// A session that opens now and lasts an hour.
fn fresh() -> NewSession {
    let now = crate::database::now_unix_ms();
    NewSession {
        token: SessionToken::generate().unwrap().hash(),
        at_unix_ms: now,
        expires_at_unix_ms: now.saturating_add(3_600_000),
        idle_timeout_ms: 1_800_000,
        sudo_until_unix_ms: None,
        user_agent: None,
    }
}

/// Whether a sign-in with `proof` holds, opening a fresh session.
async fn held(
    db: &Database,
    actor: &Actor,
    id: UserId,
    proof: crate::SignInProof,
) -> Result<bool, DbError> {
    db.sign_in_with(actor, id, &hash(), proof, fresh())
        .await
        .map(|session| session.is_some())
}

async fn events(db: &Database) -> Vec<AuditEvent> {
    db.audit_events(0, 1000).await.unwrap()
}

/// The actions and targets after the first `skip` events.
async fn actions(db: &Database, skip: usize) -> Vec<(String, Option<String>)> {
    events(db)
        .await
        .into_iter()
        .skip(skip)
        .map(|event| (event.action, event.target))
        .collect()
}

/// Runs `sql` with CHECKs and foreign keys off, as an editor outside
/// Rakitra could. Triggers still run.
async fn tamper(db: &Database, sql: String) {
    db.write(move |conn| {
        conn.execute_batch(&format!(
            "PRAGMA foreign_keys = OFF; PRAGMA ignore_check_constraints = ON; {sql}; \
             PRAGMA ignore_check_constraints = OFF; PRAGMA foreign_keys = ON;"
        ))?;
        Ok(())
    })
    .await
    .unwrap();
}

/// Runs `sql` with every CHECK on, and says whether it was refused.
async fn refused(db: &Database, sql: &'static str, user: UserId) -> bool {
    let user = user.to_string();
    db.write(move |conn| Ok(conn.execute(sql, params![user]).is_err()))
        .await
        .unwrap()
}

fn not_found<T: std::fmt::Debug>(result: Result<T, DbError>) -> &'static str {
    match result {
        Err(DbError::NotFound { what }) => what,
        other => panic!("found: {other:?}"),
    }
}

fn corrupt<T: std::fmt::Debug>(result: Result<T, DbError>) -> &'static str {
    match result {
        Err(DbError::Corrupt { what }) => what,
        other => panic!("not corrupt: {other:?}"),
    }
}

// --- Users ------------------------------------------------------------------

#[tokio::test]
async fn a_user_is_created_with_a_password_and_found_by_id_and_name() {
    let f = fixture().await;

    let by_id = f.db.user(f.user.id).await.unwrap();
    let by_name = f.db.user_by_name(&name("ops")).await.unwrap();
    let missing = f.db.user_by_name(&name("nobody")).await.unwrap();
    let stored = f.db.password_hash(f.user.id).await.unwrap();

    assert_eq!(by_id, f.user);
    assert_eq!(by_name, Some(f.user.clone()));
    assert_eq!(missing, None);
    assert_eq!(f.user.role, Role::Owner);
    assert!(
        stored
            .verify(&SecretString::from("correct horse battery".to_owned()))
            .unwrap()
    );
    assert_eq!(
        actions(&f.db, 0).await,
        [(
            "user.create".to_owned(),
            Some(format!("ops ({})", f.user.id))
        )]
    );
}

#[tokio::test]
async fn a_username_is_taken_once_and_users_are_listed_by_name() {
    let f = fixture().await;

    let again =
        f.db.create_user(&owner(), &name("ops"), Role::Owner, &hash())
            .await;
    let admin =
        f.db.create_user(&owner(), &name("admin"), Role::Owner, &hash())
            .await
            .unwrap();

    assert!(matches!(
        again,
        Err(DbError::Duplicate { what: "username" })
    ));
    assert_eq!(f.db.users().await.unwrap(), [admin, f.user]);
}

#[tokio::test]
async fn the_last_owner_is_never_deleted() {
    let f = fixture().await;

    let last = f.db.delete_user(&owner(), f.user.id).await;

    assert!(
        matches!(
            last,
            Err(DbError::InUse {
                what: "user",
                by: "the last owner"
            })
        ),
        "{last:?}"
    );
    assert_eq!(f.db.user(f.user.id).await.unwrap(), f.user);
}

#[tokio::test]
async fn deleting_a_user_takes_every_credential_with_it() {
    let f = fixture().await;
    // Another owner, so this one is not the last.
    f.db.create_user(&owner(), &name("second"), Role::Owner, &hash())
        .await
        .unwrap();
    let (_, hashes) = recovery();
    f.db.set_totp(&owner(), &ring(&[1]), f.user.id, &secret(), None, None)
        .await
        .unwrap();
    f.db.set_recovery_codes(&owner(), f.user.id, &hashes, None)
        .await
        .unwrap();

    f.db.delete_user(&owner(), f.user.id).await.unwrap();

    assert_eq!(not_found(f.db.user(f.user.id).await), "user");
    assert_eq!(not_found(f.db.password_hash(f.user.id).await), "password");
    assert!(f.db.totp(&ring(&[1]), f.user.id).await.unwrap().is_none());
    assert!(f.db.recovery_codes(f.user.id).await.unwrap().is_empty());
    assert_eq!(
        not_found(f.db.delete_user(&owner(), f.user.id).await),
        "user"
    );
}

#[tokio::test]
async fn an_unknown_user_is_not_found_and_nothing_is_written() {
    let f = fixture().await;
    let ghost = UserId::generate();
    let before = events(&f.db).await.len();
    let (_, hashes) = recovery();

    let cases = [
        not_found(f.db.user(ghost).await),
        not_found(f.db.set_password(&owner(), ghost, &hash(), None).await),
        not_found(
            f.db.set_totp(&owner(), &ring(&[1]), ghost, &secret(), None, None)
                .await,
        ),
        not_found(f.db.remove_totp(&owner(), ghost, None).await),
        not_found(
            f.db.set_recovery_codes(&owner(), ghost, &hashes, None)
                .await,
        ),
        not_found(f.db.delete_user(&owner(), ghost).await),
    ];

    assert!(cases.iter().all(|what| *what == "user"), "{cases:?}");
    // Spending a code of a user who is gone fails like a spent code.
    assert!(
        !f.db
            .use_recovery_code(&owner(), ghost, 0, &hashes[0])
            .await
            .unwrap()
    );
    assert_eq!(not_found(f.db.password_hash(ghost).await), "password");
    assert_eq!(events(&f.db).await.len(), before);
}

#[tokio::test]
async fn a_new_password_replaces_the_old_and_is_audited() {
    let f = fixture().await;
    let other = PasswordHash::dummy();

    f.db.set_password(&owner(), f.user.id, &other, None)
        .await
        .unwrap();

    let stored = f.db.password_hash(f.user.id).await.unwrap();
    assert_eq!(stored.as_bytes(), other.as_bytes());
    assert_eq!(
        actions(&f.db, 1).await,
        [(
            "user.password".to_owned(),
            Some(format!("ops ({})", f.user.id))
        )]
    );
}

#[tokio::test]
async fn a_sign_in_record_reads_the_user_and_hash_together() {
    let f = fixture().await;

    let (user, hash) = f.db.sign_in_record("ops").await.unwrap().unwrap();
    let unknown = f.db.sign_in_record("nobody").await.unwrap();
    let not_a_name = f.db.sign_in_record("Not A Name").await.unwrap();

    assert_eq!(user, f.user);
    assert_eq!(hash.unwrap().as_bytes(), self::hash().as_bytes());
    assert!(unknown.is_none() && not_a_name.is_none());
    // A hash that does not decode, or none at all, reads as missing.
    tamper(
        &f.db,
        "UPDATE credentials SET value = zeroblob(49) WHERE kind = 'password'".into(),
    )
    .await;
    assert!(
        f.db.sign_in_record("ops")
            .await
            .unwrap()
            .unwrap()
            .1
            .is_none()
    );
    tamper(
        &f.db,
        "DELETE FROM credentials WHERE kind = 'password'".into(),
    )
    .await;
    let (user, hash) = f.db.sign_in_record("ops").await.unwrap().unwrap();
    assert_eq!((user, hash.is_none()), (f.user, true));
}

#[tokio::test]
async fn a_sign_in_takes_its_proof_and_is_audited_in_one_transaction() {
    use crate::SignInProof;
    let f = fixture().await;
    let (_, hashes) = recovery();
    f.db.set_totp(&owner(), &ring(&[1]), f.user.id, &secret(), None, None)
        .await
        .unwrap();
    f.db.set_recovery_codes(&owner(), f.user.id, &hashes, None)
        .await
        .unwrap();
    let serial =
        f.db.totp(&ring(&[1]), f.user.id)
            .await
            .unwrap()
            .unwrap()
            .serial();
    let actor = Actor::new("ops", "socket").unwrap();
    let before = events(&f.db).await.len();
    let step = |step| SignInProof::TotpStep { serial, step };
    let code = |slot: u8| SignInProof::Recovery {
        slot,
        hash: *hashes[usize::from(slot)].as_bytes(),
    };

    let results = [
        held(&f.db, &actor, f.user.id, SignInProof::Password).await,
        held(&f.db, &actor, f.user.id, step(9)).await,
        held(&f.db, &actor, f.user.id, step(9)).await,
        held(&f.db, &actor, f.user.id, step(u64::MAX)).await,
        held(
            &f.db,
            &actor,
            f.user.id,
            SignInProof::TotpStep {
                serial: serial ^ 1,
                step: 10,
            },
        )
        .await,
        held(&f.db, &actor, f.user.id, code(4)).await,
        held(&f.db, &actor, f.user.id, code(4)).await,
        held(&f.db, &actor, UserId::generate(), SignInProof::Password).await,
    ];

    let held: Vec<bool> = results.into_iter().map(Result::unwrap).collect();
    assert_eq!(held, [false, true, false, false, false, true, false, false]);
    let actions: Vec<String> = actions(&f.db, before)
        .await
        .into_iter()
        .map(|(action, _)| action)
        .collect();
    // Two sign-ins held, one with a recovery code; failed ones wrote nothing.
    assert_eq!(
        actions,
        ["user.sign_in", "user.recovery.use", "user.sign_in"]
    );
}

#[tokio::test]
async fn a_password_alone_stops_signing_in_once_totp_is_turned_on() {
    use crate::SignInProof;
    let f = fixture().await;
    let actor = Actor::new("ops", "socket").unwrap();

    let before = held(&f.db, &actor, f.user.id, SignInProof::Password).await;
    f.db.set_totp(&owner(), &ring(&[1]), f.user.id, &secret(), None, None)
        .await
        .unwrap();
    let after = held(&f.db, &actor, f.user.id, SignInProof::Password).await;

    assert_eq!((before.unwrap(), after.unwrap()), (true, false));
}

#[tokio::test]
async fn a_password_set_again_meanwhile_fails_the_sign_in_whatever_the_proof() {
    use crate::SignInProof;
    let f = fixture().await;
    let keys = ring(&[1]);
    let actor = Actor::new("ops", "socket").unwrap();
    let (_, hashes) = recovery();
    // The hash each sign-in was checked against, then replaced.
    let new = PasswordHash::dummy();
    let sign_in = async |password: &PasswordHash, proof| {
        f.db.sign_in_with(&actor, f.user.id, password, proof, fresh())
            .await
            .unwrap()
            .is_some()
    };
    f.db.set_password(&owner(), f.user.id, &new, None)
        .await
        .unwrap();
    let old_alone = sign_in(&hash(), SignInProof::Password).await;
    let new_alone = sign_in(&new, SignInProof::Password).await;
    f.db.set_totp(&owner(), &keys, f.user.id, &secret(), None, None)
        .await
        .unwrap();
    f.db.set_recovery_codes(&owner(), f.user.id, &hashes, None)
        .await
        .unwrap();
    let totp = f.db.totp(&keys, f.user.id).await.unwrap().unwrap();
    let step = SignInProof::TotpStep {
        serial: totp.serial(),
        step: 9,
    };
    let code = SignInProof::Recovery {
        slot: 4,
        hash: *hashes[4].as_bytes(),
    };
    let before = events(&f.db).await.len();

    let old = [sign_in(&hash(), step).await, sign_in(&hash(), code).await];
    let written = events(&f.db).await.len() - before;
    // Neither was taken by the sign-in that failed.
    let current = [sign_in(&new, step).await, sign_in(&new, code).await];

    assert_eq!((old_alone, new_alone), (false, true));
    assert_eq!((old, written, current), ([false; 2], 0, [true; 2]));
}

#[tokio::test]
async fn a_password_gone_meanwhile_fails_the_sign_in() {
    let f = fixture().await;
    tamper(
        &f.db,
        "DELETE FROM credentials WHERE kind = 'password'".into(),
    )
    .await;

    let gone = held(&f.db, &owner(), f.user.id, crate::SignInProof::Password).await;

    assert!(!gone.unwrap());
}

// --- TOTP -------------------------------------------------------------------

#[tokio::test]
async fn a_totp_secret_is_sealed_for_its_user_and_opens_back() {
    let f = fixture().await;

    f.db.set_totp(&owner(), &ring(&[1]), f.user.id, &secret(), None, None)
        .await
        .unwrap();
    let totp = f.db.totp(&ring(&[1]), f.user.id).await.unwrap().unwrap();

    assert_eq!(totp.secret.expose_secret(), secret().expose_secret());
    assert_eq!(totp.last_step, None);
    assert_eq!(f.db.totp_key_counts().await.unwrap(), [(id(1), 1)]);
    assert_eq!(actions(&f.db, 1).await[0].0, "user.totp.set");
}

#[tokio::test]
async fn a_user_has_totp_once_a_secret_is_set() {
    let f = fixture().await;

    let before = f.db.has_totp(f.user.id).await.unwrap();
    f.db.set_totp(&owner(), &ring(&[1]), f.user.id, &secret(), None, None)
        .await
        .unwrap();
    let after = f.db.has_totp(f.user.id).await.unwrap();

    assert!(!before);
    assert!(after);
}

/// The user's TOTP secret as read now.
async fn read_totp(f: &Fixture) -> crate::Totp {
    f.db.totp(&ring(&[1]), f.user.id).await.unwrap().unwrap()
}

#[tokio::test]
async fn a_step_is_taken_once_and_only_after_the_last() {
    let f = fixture().await;
    f.db.set_totp(&owner(), &ring(&[1]), f.user.id, &secret(), None, None)
        .await
        .unwrap();
    let totp = read_totp(&f).await;

    let first = f.db.use_totp_step(f.user.id, &totp, 5).await.unwrap();
    let again = f.db.use_totp_step(f.user.id, &totp, 5).await.unwrap();
    let earlier = f.db.use_totp_step(f.user.id, &totp, 4).await.unwrap();
    let later = f.db.use_totp_step(f.user.id, &totp, 6).await.unwrap();
    // A step past 63 bits is refused, never stored to lock the secret out.
    let huge =
        f.db.use_totp_step(f.user.id, &totp, u64::MAX)
            .await
            .unwrap();

    assert_eq!(
        (first, again, earlier, later, huge),
        (true, false, false, true, false)
    );
    assert_eq!(read_totp(&f).await.last_step, Some(6));
    let other = UserId::generate();
    assert!(
        !f.db.use_totp_step(other, &totp, 7).await.unwrap(),
        "no such user"
    );
}

#[tokio::test]
async fn a_code_of_a_replaced_secret_takes_no_step() {
    let f = fixture().await;
    f.db.set_totp(&owner(), &ring(&[1]), f.user.id, &secret(), None, None)
        .await
        .unwrap();
    // A sign-in reads the old secret; the owner replaces it meanwhile.
    let old = read_totp(&f).await;
    f.db.set_totp(&owner(), &ring(&[1]), f.user.id, &secret(), None, None)
        .await
        .unwrap();

    let stale = f.db.use_totp_step(f.user.id, &old, 10).await.unwrap();
    let current = read_totp(&f).await;
    let fresh = f.db.use_totp_step(f.user.id, &current, 10).await.unwrap();

    assert!(!stale, "a code checked against the old secret");
    assert!(fresh);
    // Removed meanwhile: nothing to take either.
    f.db.remove_totp(&owner(), f.user.id, None).await.unwrap();
    assert!(!f.db.use_totp_step(f.user.id, &current, 11).await.unwrap());
}

#[tokio::test]
async fn a_rotation_between_reading_and_taking_a_step_does_not_refuse_the_code() {
    let f = fixture().await;
    f.db.set_totp(&owner(), &ring(&[1]), f.user.id, &secret(), None, None)
        .await
        .unwrap();
    // A sign-in reads the secret; rotation re-seals it with key 2 meanwhile.
    let read = read_totp(&f).await;
    let rotated = f.db.rekey_totp(&ring(&[1, 2])).await.unwrap();

    let taken = f.db.use_totp_step(f.user.id, &read, 12).await.unwrap();

    assert_eq!(rotated.resealed, 1);
    assert!(taken, "the same secret, sealed anew");
}

#[tokio::test]
async fn the_step_that_confirmed_a_secret_counts_as_taken() {
    let f = fixture().await;

    f.db.set_totp(&owner(), &ring(&[1]), f.user.id, &secret(), Some(40), None)
        .await
        .unwrap();
    let totp = read_totp(&f).await;

    assert_eq!(totp.last_step, Some(40));
    assert!(!f.db.use_totp_step(f.user.id, &totp, 40).await.unwrap());
    assert!(f.db.use_totp_step(f.user.id, &totp, 41).await.unwrap());
    // A new secret starts from its own confirmation, or from none.
    f.db.set_totp(&owner(), &ring(&[1]), f.user.id, &secret(), None, None)
        .await
        .unwrap();
    assert_eq!(read_totp(&f).await.last_step, None);
    let huge =
        f.db.set_totp(
            &owner(),
            &ring(&[1]),
            f.user.id,
            &secret(),
            Some(u64::MAX),
            None,
        )
        .await;
    assert!(
        matches!(
            huge,
            Err(DbError::Invalid {
                what: "TOTP step",
                ..
            })
        ),
        "{huge:?}"
    );
}

#[tokio::test]
async fn removing_totp_leaves_none_and_twice_is_not_found() {
    let f = fixture().await;
    f.db.set_totp(&owner(), &ring(&[1]), f.user.id, &secret(), None, None)
        .await
        .unwrap();

    f.db.remove_totp(&owner(), f.user.id, None).await.unwrap();

    assert!(f.db.totp(&ring(&[1]), f.user.id).await.unwrap().is_none());
    assert_eq!(
        not_found(f.db.remove_totp(&owner(), f.user.id, None).await),
        "TOTP secret"
    );
    assert_eq!(f.db.totp_key_counts().await.unwrap(), []);
}

#[tokio::test]
async fn no_credential_is_stored_in_the_clear() {
    let f = fixture().await;
    let (shown, hashes) = recovery();
    f.db.set_totp(&owner(), &ring(&[1]), f.user.id, &secret(), None, None)
        .await
        .unwrap();
    f.db.set_recovery_codes(&owner(), f.user.id, &hashes, None)
        .await
        .unwrap();
    f.db.write(|conn| {
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")?;
        Ok(())
    })
    .await
    .unwrap();

    let mut stored = Vec::new();
    for entry in std::fs::read_dir(f.parent.path().join("data")).unwrap() {
        let path = entry.unwrap().path();
        if path.is_file() {
            stored.extend(std::fs::read(path).unwrap());
        }
    }

    let contains = |needle: &[u8]| stored.windows(needle.len()).any(|w| w == needle);
    assert!(!contains(b"12345678901234567890"), "TOTP secret");
    assert!(!contains(b"correct horse battery"), "password");
    for code in shown {
        assert!(!contains(code.as_bytes()), "recovery code");
        assert!(!contains(code.replace('-', "").as_bytes()), "recovery code");
    }
}

#[tokio::test]
async fn a_secret_moved_to_another_user_does_not_open() {
    let f = fixture().await;
    let other =
        f.db.create_user(&owner(), &name("other"), Role::Owner, &hash())
            .await
            .unwrap();
    f.db.set_totp(&owner(), &ring(&[1]), f.user.id, &secret(), None, None)
        .await
        .unwrap();
    // The trigger keeps a row where it is; a copy made outside Rakitra is
    // caught by the seal.
    assert!(
        refused(
            &f.db,
            "UPDATE credentials SET user_id = 'x' WHERE user_id = ?1",
            f.user.id
        )
        .await
    );
    tamper(
        &f.db,
        format!(
            "INSERT INTO credentials SELECT '{}', kind, slot, value, key_id, last_step, \
             serial, created_at FROM credentials WHERE kind = 'totp'",
            other.id
        ),
    )
    .await;

    let moved = f.db.totp(&ring(&[1]), other.id).await;

    assert!(matches!(moved, Err(DbError::Crypto(_))), "{moved:?}");
}

#[tokio::test]
async fn the_schema_refuses_credentials_of_the_wrong_shape() {
    let f = fixture().await;
    let user = f.user.id;
    let statements: [&'static str; 8] = [
        // A password hash of another length or version.
        "INSERT INTO credentials VALUES (?1, 'password', 1, zeroblob(49), NULL, NULL, NULL, 0)",
        "UPDATE credentials SET value = zeroblob(49) WHERE user_id = ?1",
        "UPDATE credentials SET value = CAST(x'01' || zeroblob(47) AS BLOB) WHERE user_id = ?1",
        // A TOTP secret whose key id disagrees with its header, or of
        // another length.
        "INSERT INTO credentials VALUES (?1, 'totp', 0, \
         CAST(x'0100000002' || zeroblob(60) AS BLOB), 1, NULL, 1, 0)",
        "INSERT INTO credentials VALUES (?1, 'totp', 0, \
         CAST(x'0100000001' || zeroblob(59) AS BLOB), 1, NULL, 1, 0)",
        // A recovery code past slot 9, or not 32 bytes.
        "INSERT INTO credentials VALUES (?1, 'recovery', 10, zeroblob(32), NULL, NULL, NULL, 0)",
        "INSERT INTO credentials VALUES (?1, 'recovery', 0, zeroblob(31), NULL, NULL, NULL, 0)",
        // Another kind.
        "INSERT INTO credentials VALUES (?1, 'passkey', 0, zeroblob(32), NULL, NULL, NULL, 0)",
    ];

    for sql in statements {
        assert!(refused(&f.db, sql, user).await, "{sql}");
    }
    assert!(
        !refused(
            &f.db,
            "INSERT INTO credentials VALUES (?1, 'totp', 0, \
             CAST(x'0100000001' || zeroblob(60) AS BLOB), 1, NULL, 1, 0)",
            user
        )
        .await,
        "a well-shaped sealed secret"
    );
}

// --- Recovery codes ---------------------------------------------------------

#[tokio::test]
async fn a_recovery_code_is_spent_once_and_audited_when_spent() {
    let f = fixture().await;
    let (shown, hashes) = recovery();
    f.db.set_recovery_codes(&owner(), f.user.id, &hashes, None)
        .await
        .unwrap();
    let typed = RecoveryHash::of(&SecretString::from(shown[3].clone())).unwrap();
    let stored = f.db.recovery_codes(f.user.id).await.unwrap();
    let all: Vec<RecoveryHash> = stored.iter().map(|code| code.hash.clone()).collect();
    let at = typed.find_in(&all).unwrap();
    let slot = stored[at].slot;
    let before = events(&f.db).await.len();

    let first =
        f.db.use_recovery_code(&owner(), f.user.id, slot, &typed)
            .await;
    let again =
        f.db.use_recovery_code(&owner(), f.user.id, slot, &typed)
            .await;
    let wrong = f.db.use_recovery_code(&owner(), f.user.id, 0, &typed).await;

    assert_eq!(slot, 3);
    assert_eq!(
        (first.unwrap(), again.unwrap(), wrong.unwrap()),
        (true, false, false)
    );
    assert_eq!(f.db.recovery_codes(f.user.id).await.unwrap().len(), 9);
    assert_eq!(
        actions(&f.db, before).await,
        [(
            "user.recovery.use".to_owned(),
            Some(format!("ops ({})", f.user.id))
        )]
    );
}

#[tokio::test]
async fn one_code_in_two_slots_is_refused() {
    let f = fixture().await;
    let (_, mut hashes) = recovery();
    hashes[5] = hashes[3].clone();

    let twice =
        f.db.set_recovery_codes(&owner(), f.user.id, &hashes, None)
            .await;

    assert!(
        matches!(
            twice,
            Err(DbError::Invalid {
                what: "recovery codes",
                ..
            })
        ),
        "{twice:?}"
    );
    assert!(f.db.recovery_codes(f.user.id).await.unwrap().is_empty());
}

#[tokio::test]
async fn new_recovery_codes_replace_every_old_one() {
    let f = fixture().await;
    let (old_shown, old) = recovery();
    let (_, new) = recovery();
    f.db.set_recovery_codes(&owner(), f.user.id, &old, None)
        .await
        .unwrap();
    f.db.set_recovery_codes(&owner(), f.user.id, &new, None)
        .await
        .unwrap();

    let stored = f.db.recovery_codes(f.user.id).await.unwrap();
    let all: Vec<RecoveryHash> = stored.iter().map(|code| code.hash.clone()).collect();

    assert_eq!(
        stored.iter().map(|code| code.slot).collect::<Vec<_>>(),
        (0..10).collect::<Vec<u8>>()
    );
    let old_code = RecoveryHash::of(&SecretString::from(old_shown[0].clone())).unwrap();
    assert_eq!(old_code.find_in(&all), None);
    assert_eq!(new[7].find_in(&all), Some(7));
}

#[tokio::test]
async fn users_with_totp_and_no_recovery_code_left_are_counted() {
    let f = fixture().await;
    f.db.set_totp(&owner(), &ring(&[1]), f.user.id, &secret(), None, None)
        .await
        .unwrap();
    assert_eq!(f.db.totp_users_without_recovery(id(1)).await.unwrap(), 1);
    let (_, hashes) = recovery();
    f.db.set_recovery_codes(&owner(), f.user.id, &hashes, None)
        .await
        .unwrap();

    let with_codes = f.db.totp_users_without_recovery(id(1)).await.unwrap();
    let other_key = f.db.totp_users_without_recovery(id(2)).await.unwrap();

    assert_eq!((with_codes, other_key), (0, 0));
}

// --- Rotation ---------------------------------------------------------------

#[tokio::test]
async fn rotation_reseals_totp_secrets_in_audited_batches() {
    let f = fixture().await;
    let mut users = vec![f.user.id];
    for n in 0..4 {
        let user =
            f.db.create_user(&owner(), &name(&format!("u{n}")), Role::Owner, &hash())
                .await
                .unwrap();
        users.push(user.id);
    }
    for user in &users {
        f.db.set_totp(&owner(), &ring(&[1]), *user, &secret(), None, None)
            .await
            .unwrap();
    }
    let before = events(&f.db).await.len();
    let both = ring(&[1, 2]);

    let first = f.db.rekey_totp_in(&both, 2, 1).await.unwrap();
    let rest = f.db.rekey_totp(&both).await.unwrap();
    let again = f.db.rekey_totp(&both).await.unwrap();

    assert_eq!((first.resealed, first.complete), (2, false));
    assert_eq!((rest.resealed, rest.complete), (3, true));
    assert_eq!(
        (again.resealed, again.unopened, again.complete),
        (0, 0, true)
    );
    assert_eq!(f.db.totp_key_counts().await.unwrap(), [(id(2), 5)]);
    for user in users {
        let totp = f.db.totp(&ring(&[2]), user).await.unwrap().unwrap();
        assert_eq!(totp.secret.expose_secret(), secret().expose_secret());
    }
    let rekeys = events(&f.db).await.split_off(before);
    assert!(
        rekeys.iter().all(|event| event.action == "user.totp.rekey"
            && event.actor == "rakitrad"
            && event.source == "rotation"),
        "{rekeys:?}"
    );
    assert_eq!(
        rekeys
            .iter()
            .map(|event| event.target.clone().unwrap())
            .collect::<Vec<_>>(),
        ["2 TOTP secrets to key 2", "3 TOTP secrets to key 2"]
    );
}

#[tokio::test]
async fn rotation_passes_a_secret_it_cannot_open_and_the_wrong_key_is_found() {
    let f = fixture().await;
    let other =
        f.db.create_user(&owner(), &name("other"), Role::Owner, &hash())
            .await
            .unwrap();
    f.db.set_totp(&owner(), &ring(&[1]), f.user.id, &secret(), None, None)
        .await
        .unwrap();
    f.db.set_totp(&owner(), &ring(&[3]), other.id, &secret(), None, None)
        .await
        .unwrap();
    // Key 3 under its id but with other bytes.
    let wrong = MasterKey::from_bytes(id(3), &[9; 32]).unwrap();
    let ring_wrong = Keyring::new([key(1), wrong, key(4)]).unwrap();

    let failing = f.db.totp_keys_that_fail(&ring_wrong).await.unwrap();
    let rekeyed = f.db.rekey_totp(&ring_wrong).await.unwrap();

    assert_eq!(failing, [id(3)]);
    assert_eq!(
        (rekeyed.resealed, rekeyed.unopened, rekeyed.complete),
        (1, 1, true)
    );
    assert_eq!(
        f.db.totp_key_counts().await.unwrap(),
        [(id(3), 1), (id(4), 1)]
    );
    assert_eq!(
        f.db.totp_keys_that_fail(&ring(&[1, 3, 4])).await.unwrap(),
        []
    );
}

#[tokio::test]
async fn one_secret_that_opens_clears_its_key() {
    let f = fixture().await;
    let other =
        f.db.create_user(&owner(), &name("other"), Role::Owner, &hash())
            .await
            .unwrap();
    f.db.set_totp(&owner(), &ring(&[1]), f.user.id, &secret(), None, None)
        .await
        .unwrap();
    f.db.set_totp(&owner(), &ring(&[1]), other.id, &secret(), None, None)
        .await
        .unwrap();
    // The first sample, by rowid, no longer opens; the second still does.
    tamper(
        &f.db,
        format!(
            "UPDATE credentials SET value = CAST(substr(value, 1, 44) \
                 || CASE WHEN substr(value, 45, 1) = x'00' THEN x'01' ELSE x'00' END \
                 || substr(value, 46) AS BLOB) \
             WHERE kind = 'totp' AND user_id = '{}'",
            f.user.id
        ),
    )
    .await;

    assert_eq!(f.db.totp_keys_that_fail(&ring(&[1])).await.unwrap(), []);
    assert!(matches!(
        f.db.totp(&ring(&[1]), f.user.id).await,
        Err(DbError::Crypto(_))
    ));
}

// --- Rows changed outside Rakitra -------------------------------------------

#[tokio::test]
async fn rows_changed_outside_rakitra_are_reported_as_corrupt() {
    let f = fixture().await;
    f.db.set_totp(&owner(), &ring(&[1]), f.user.id, &secret(), None, None)
        .await
        .unwrap();
    let (_, hashes) = recovery();
    f.db.set_recovery_codes(&owner(), f.user.id, &hashes, None)
        .await
        .unwrap();

    tamper(
        &f.db,
        "UPDATE credentials SET last_step = -1 WHERE kind = 'totp'".into(),
    )
    .await;
    let step = f.db.totp(&ring(&[1]), f.user.id).await;
    tamper(
        &f.db,
        "UPDATE credentials SET last_step = NULL, serial = NULL WHERE kind = 'totp'".into(),
    )
    .await;
    let serial = f.db.totp(&ring(&[1]), f.user.id).await;
    tamper(
        &f.db,
        "UPDATE credentials SET key_id = 0 WHERE kind = 'totp'".into(),
    )
    .await;
    let counts = f.db.totp_key_counts().await;
    tamper(
        &f.db,
        "UPDATE credentials SET value = zeroblob(49) WHERE kind = 'password'".into(),
    )
    .await;
    let password = f.db.password_hash(f.user.id).await;
    tamper(
        &f.db,
        "UPDATE credentials SET value = zeroblob(31) WHERE kind = 'recovery' AND slot = 0".into(),
    )
    .await;
    let codes = f.db.recovery_codes(f.user.id).await;
    tamper(&f.db, "UPDATE users SET role = 'admin'".into()).await;
    let role = f.db.user(f.user.id).await;

    assert_eq!(corrupt(step), "TOTP step");
    assert_eq!(corrupt(serial), "TOTP serial");
    assert_eq!(corrupt(counts), "credential key id");
    assert_eq!(corrupt(password), "password hash");
    assert_eq!(corrupt(codes), "recovery code");
    assert_eq!(corrupt(role), "user role");
}

#[tokio::test]
async fn a_bad_recovery_slot_and_an_odd_user_id_are_caught() {
    let f = fixture().await;
    f.db.set_totp(&owner(), &ring(&[1]), f.user.id, &secret(), None, None)
        .await
        .unwrap();
    let (_, hashes) = recovery();
    f.db.set_recovery_codes(&owner(), f.user.id, &hashes, None)
        .await
        .unwrap();

    tamper(
        &f.db,
        "INSERT INTO credentials SELECT user_id, kind, 300, randomblob(32), key_id, last_step, \
         serial, created_at FROM credentials WHERE kind = 'recovery' AND slot = 1"
            .into(),
    )
    .await;
    let codes = f.db.recovery_codes(f.user.id).await;
    // A TOTP row whose user id is not an id: rotation and the key check
    // pass it as one that does not open.
    tamper(
        &f.db,
        "INSERT INTO credentials SELECT 'not-an-id', kind, slot, value, key_id, last_step, \
         serial, created_at FROM credentials WHERE kind = 'totp'"
            .into(),
    )
    .await;
    let rekeyed = f.db.rekey_totp(&ring(&[1, 2])).await.unwrap();

    assert_eq!(corrupt(codes), "recovery code");
    assert_eq!((rekeyed.resealed, rekeyed.unopened), (1, 1));
    assert_eq!(
        f.db.totp_keys_that_fail(&ring(&[1, 2])).await.unwrap(),
        [id(1)]
    );
}

// --- Helpers for other crates' tests ------------------------------------------

#[cfg(feature = "testing")]
#[tokio::test]
async fn the_damage_helpers_leave_rows_that_no_longer_decode() {
    let f = fixture().await;
    f.db.set_totp(&owner(), &ring(&[1]), f.user.id, &secret(), None, None)
        .await
        .unwrap();

    f.db.damage_credential(f.user.id, "password").await.unwrap();
    f.db.damage_credential(f.user.id, "totp").await.unwrap();
    f.db.damage_user(f.user.id).await.unwrap();

    let hash = f.db.password_hash(f.user.id).await;
    let totp = f.db.totp(&ring(&[1]), f.user.id).await;
    let users = f.db.users().await;
    assert!(matches!(hash, Err(DbError::Corrupt { .. })), "{hash:?}");
    assert!(totp.is_err(), "{totp:?}");
    assert!(matches!(users, Err(DbError::Corrupt { .. })), "{users:?}");
}

// --- Root's emergency path ---------------------------------------------------

fn root() -> Actor {
    Actor::new("root", "socket:uid=0").unwrap()
}

#[tokio::test]
async fn the_first_owner_is_made_only_while_there_is_no_user() {
    let parent = tempfile::tempdir().unwrap();
    let db = Database::open(&parent.path().join("data")).unwrap();

    let first = db.create_first_owner(&root(), &name("ops"), &hash()).await;
    let before = events(&db).await.len();
    let second = db.create_first_owner(&root(), &name("dev"), &hash()).await;

    let first = first.unwrap();
    assert_eq!(first.role, Role::Owner);
    assert_eq!(db.users().await.unwrap(), std::slice::from_ref(&first));
    let event = events(&db).await.pop().unwrap();
    assert_eq!(event.action, "user.create");
    assert_eq!(
        (event.actor.as_str(), event.source.as_str()),
        ("root", "socket:uid=0")
    );
    assert!(
        matches!(
            second,
            Err(DbError::Invalid {
                what: "first owner",
                rule: "only while there is no user"
            })
        ),
        "{second:?}"
    );
    assert_eq!(events(&db).await.len(), before);
    assert!(db.user_by_name(&name("dev")).await.unwrap().is_none());

    let f = fixture().await;
    let taken =
        f.db.create_first_owner(&root(), &name("dev"), &hash())
            .await;
    assert!(matches!(taken, Err(DbError::Invalid { .. })), "{taken:?}");
}

#[tokio::test]
async fn a_second_factor_reset_removes_both_and_every_session() {
    let f = fixture().await;
    let (_, hashes) = recovery();
    // Signed in before enrolling, which keeps that one session.
    let proof = crate::SignInProof::Password;
    let actor = owner();
    let mut new = fresh();
    new.sudo_until_unix_ms = Some(new.at_unix_ms + 600_000);
    let now = new.at_unix_ms + 1;
    let password = hash();
    let session = f.db.sign_in_with(&actor, f.user.id, &password, proof, new);
    let keep = Some(crate::Keep {
        session: session.await.unwrap().unwrap().id,
        clock: std::sync::Arc::new(move || now),
    });
    f.db.set_totp(
        &owner(),
        &ring(&[1]),
        f.user.id,
        &secret(),
        None,
        keep.clone(),
    )
    .await
    .unwrap();
    f.db.set_recovery_codes(&owner(), f.user.id, &hashes, keep)
        .await
        .unwrap();
    let before = events(&f.db).await.len();

    f.db.reset_second_factor(&root(), f.user.id).await.unwrap();
    // Nothing left to remove is still a reset, and is audited.
    f.db.reset_second_factor(&root(), f.user.id).await.unwrap();

    assert!(f.db.totp(&ring(&[1]), f.user.id).await.unwrap().is_none());
    assert!(f.db.recovery_codes(f.user.id).await.unwrap().is_empty());
    let time = crate::SessionTime {
        now_unix_ms: crate::database::now_unix_ms(),
        idle_timeout_ms: 1_800_000,
    };
    assert_eq!(f.db.sessions(f.user.id, time).await.unwrap(), []);
    let target = Some(format!("ops ({})", f.user.id));
    assert_eq!(
        actions(&f.db, before).await,
        [
            ("user.second_factor.reset".to_owned(), target.clone()),
            ("user.second_factor.reset".to_owned(), target),
        ]
    );
    assert_eq!(
        f.db.password_hash(f.user.id).await.unwrap().as_bytes(),
        hash().as_bytes()
    );
}

#[tokio::test]
async fn a_second_factor_reset_of_an_unknown_user_writes_nothing() {
    let f = fixture().await;
    let before = events(&f.db).await.len();

    let ghost = f.db.reset_second_factor(&root(), UserId::generate()).await;

    assert_eq!(not_found(ghost), "user");
    assert_eq!(events(&f.db).await.len(), before);
}

#[tokio::test]
async fn a_missing_credential_table_fails_every_use_of_a_credential() {
    let f = fixture().await;
    let keyring = ring(&[1]);
    let (actor, id) = (owner(), f.user.id);
    f.db.set_totp(&actor, &keyring, id, &secret(), Some(1), None)
        .await
        .unwrap();
    f.db.write(|conn| {
        conn.execute_batch("PRAGMA foreign_keys = OFF; DROP TABLE credentials;")?;
        Ok(())
    })
    .await
    .unwrap();

    assert!(f.db.password_hash(id).await.is_err());
    assert!(f.db.set_password(&actor, id, &hash(), None).await.is_err());
    assert!(
        f.db.set_totp(&actor, &keyring, id, &secret(), None, None)
            .await
            .is_err()
    );
    assert!(f.db.remove_totp(&actor, id, None).await.is_err());
    assert!(f.db.reset_second_factor(&actor, id).await.is_err());
    assert!(f.db.totp(&keyring, id).await.is_err());
    assert!(f.db.has_totp(id).await.is_err());
    assert!(f.db.recovery_codes(id).await.is_err());
    assert!(f.db.totp_key_counts().await.is_err());
    assert!(
        f.db.totp_users_without_recovery(KeyId::new(1).unwrap())
            .await
            .is_err()
    );
    assert!(f.db.totp_keys_that_fail(&keyring).await.is_err());
    assert!(f.db.rekey_totp(&keyring).await.is_err());
}

#[tokio::test]
async fn a_missing_user_table_fails_every_use_of_accounts() {
    let f = fixture().await;
    let (actor, id) = (owner(), f.user.id);
    f.db.write(|conn| {
        conn.execute_batch("PRAGMA foreign_keys = OFF; DROP TABLE users;")?;
        Ok(())
    })
    .await
    .unwrap();

    assert!(
        f.db.create_user(&actor, &name("new"), Role::Owner, &hash())
            .await
            .is_err()
    );
    assert!(
        f.db.create_first_owner(&actor, &name("new"), &hash())
            .await
            .is_err()
    );
    assert!(f.db.user(id).await.is_err());
    assert!(f.db.user_by_name(&name("ops")).await.is_err());
    assert!(f.db.sign_in_record("ops").await.is_err());
    assert!(f.db.users().await.is_err());
    assert!(f.db.delete_user(&actor, id).await.is_err());
}
