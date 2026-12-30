//! Passkeys: migration 0034 and the repository (ADR 0060).

use rakitra_auth::{RECOVERY_CODE_COUNT, SessionToken};
use rakitra_core::PasskeyId;

use crate::accounts_tests::{hash, recovery};
use crate::{
    Actor, Database, DbError, GrantRole, Keep, MAX_PASSKEYS, NewPasskey, NewSession,
    Reauthentication, Role, Scope, Session, SessionTime, SignInProof, User,
};

const HOUR: i64 = 3_600_000;
const SITE: &str = "panel.example.com";

fn actor() -> Actor {
    Actor::new("ops", "203.0.113.7").unwrap()
}

async fn database() -> (tempfile::TempDir, Database, User) {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open(&dir.path().join("data")).unwrap();
    let user = user(&db, "ops").await;
    (dir, db, user)
}

async fn user(db: &Database, name: &str) -> User {
    db.create_user(&actor(), &name.parse().unwrap(), Role::Owner, &hash())
        .await
        .unwrap()
}

fn now() -> i64 {
    crate::database::now_unix_ms()
}

/// A session in sudo mode, opening now.
fn fresh() -> NewSession {
    let at = now();
    NewSession {
        token: SessionToken::generate().unwrap().hash(),
        at_unix_ms: at,
        expires_at_unix_ms: at.saturating_add(HOUR),
        idle_timeout_ms: HOUR,
        sudo_until_unix_ms: Some(at.saturating_add(HOUR)),
        user_agent: None,
    }
}

async fn open(db: &Database, user: &User) -> Session {
    db.sign_in_with(&actor(), user.id, &hash(), SignInProof::Password, fresh())
        .await
        .unwrap()
        .unwrap()
}

fn keep(session: &Session) -> Keep {
    Keep {
        session: session.id,
        clock: std::sync::Arc::new(now),
    }
}

fn new(user: &User, name: &str, byte: u8) -> NewPasskey {
    NewPasskey {
        user: user.id,
        name: name.parse().unwrap(),
        relying_party: SITE.to_owned(),
        credential_id: vec![byte; 16],
        data: "{}".to_owned(),
    }
}

async fn add(db: &Database, own: &Session, new: NewPasskey) -> Result<bool, DbError> {
    let (_, hashes): (_, [_; RECOVERY_CODE_COUNT]) = recovery();
    db.add_passkey(&actor(), new, &hashes, keep(own))
        .await
        .map(|(_, first)| first)
}

async fn live(db: &Database, user: &User) -> usize {
    let time = SessionTime {
        now_unix_ms: now(),
        idle_timeout_ms: HOUR,
    };
    db.sessions(user.id, time).await.unwrap().len()
}

#[tokio::test]
async fn the_first_passkey_is_a_second_factor_and_ends_other_sessions() {
    let (_dir, db, user) = database().await;
    let own = open(&db, &user).await;
    open(&db, &user).await;
    let before = db.has_second_factor(user.id).await.unwrap();

    let first = add(&db, &own, new(&user, "laptop", 1)).await.unwrap();
    let after_first = live(&db, &user).await;
    let second = add(&db, &own, new(&user, "phone", 2)).await.unwrap();

    assert!(!before);
    assert!(first);
    assert!(!second);
    assert_eq!(after_first, 1);
    assert!(db.has_second_factor(user.id).await.unwrap());
    assert_eq!(db.recovery_codes(user.id).await.unwrap().len(), 10);
    let listed = db.passkeys(user.id).await.unwrap();
    assert_eq!(
        listed.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(),
        ["laptop", "phone"]
    );
}

#[tokio::test]
async fn a_password_alone_no_longer_signs_in() {
    let (_dir, db, user) = database().await;
    let own = open(&db, &user).await;
    add(&db, &own, new(&user, "laptop", 1)).await.unwrap();

    let session = db
        .sign_in_with(&actor(), user.id, &hash(), SignInProof::Password, fresh())
        .await
        .unwrap();

    assert!(session.is_none());
}

#[tokio::test]
async fn names_are_unique_per_user_and_credentials_everywhere() {
    let (_dir, db, first) = database().await;
    let other = user(&db, "dev").await;
    let own = open(&db, &first).await;
    let theirs = open(&db, &other).await;
    add(&db, &own, new(&first, "laptop", 1)).await.unwrap();

    let name = add(&db, &own, new(&first, "laptop", 2)).await;
    let credential = add(&db, &theirs, new(&other, "laptop", 1)).await;
    let same_name = add(&db, &theirs, new(&other, "laptop", 3)).await;

    assert!(
        matches!(
            name,
            Err(DbError::Duplicate {
                what: "passkey name"
            })
        ),
        "{name:?}"
    );
    assert!(
        matches!(credential, Err(DbError::Duplicate { what: "passkey" })),
        "{credential:?}"
    );
    assert!(same_name.is_ok(), "{same_name:?}");
}

#[tokio::test]
async fn a_user_has_at_most_sixteen_passkeys() {
    let (_dir, db, user) = database().await;
    let own = open(&db, &user).await;
    for n in 0..MAX_PASSKEYS {
        let byte = u8::try_from(n).unwrap();
        add(&db, &own, new(&user, &format!("k{n}"), byte))
            .await
            .unwrap();
    }

    let more = add(&db, &own, new(&user, "more", 200)).await;

    assert!(matches!(more, Err(DbError::Full { .. })), "{more:?}");
    assert_eq!(db.passkeys(user.id).await.unwrap().len(), MAX_PASSKEYS);
}

#[tokio::test]
async fn adding_needs_the_users_own_session_in_sudo_mode() {
    let (_dir, db, first) = database().await;
    let other = user(&db, "dev").await;
    let theirs = open(&db, &other).await;

    let refused = add(&db, &theirs, new(&first, "laptop", 1)).await;

    assert!(matches!(refused, Err(DbError::SudoEnded)), "{refused:?}");
    assert_eq!(db.passkeys(first.id).await.unwrap(), Vec::new());
}

#[tokio::test]
async fn a_passkey_signs_in_its_own_user_only_while_it_exists() {
    let (_dir, db, first) = database().await;
    let other = user(&db, "dev").await;
    let own = open(&db, &first).await;
    add(&db, &own, new(&first, "laptop", 1)).await.unwrap();
    let id = db.passkeys(first.id).await.unwrap()[0].id;

    let signed_in = db
        .sign_in_with_passkey(&actor(), first.id, id, fresh())
        .await
        .unwrap();
    let wrong_user = db
        .sign_in_with_passkey(&actor(), other.id, id, fresh())
        .await
        .unwrap();
    let unknown = db
        .sign_in_with_passkey(&actor(), first.id, PasskeyId::generate(), fresh())
        .await
        .unwrap();
    db.remove_passkey(&actor(), first.id, id, None)
        .await
        .unwrap();
    let removed = db
        .sign_in_with_passkey(&actor(), first.id, id, fresh())
        .await
        .unwrap();

    assert!(signed_in.is_some());
    assert!(wrong_user.is_none());
    assert!(unknown.is_none());
    assert!(removed.is_none());
}

#[tokio::test]
async fn a_passkey_reauthenticates_and_rotates_the_session() {
    let (_dir, db, user) = database().await;
    let own = open(&db, &user).await;
    add(&db, &own, new(&user, "laptop", 1)).await.unwrap();
    let id = db.passkeys(user.id).await.unwrap()[0].id;
    let at = now();

    let raised = db
        .reauth_with_passkey(
            &actor(),
            id,
            Reauthentication {
                user: user.id,
                session: own.id,
                time: SessionTime {
                    now_unix_ms: at,
                    idle_timeout_ms: HOUR,
                },
                sudo_until_unix_ms: at + 60_000,
                token: SessionToken::generate().unwrap().hash(),
            },
        )
        .await
        .unwrap()
        .unwrap();

    assert_ne!(raised.id, own.id);
    assert_eq!(live(&db, &user).await, 1);
}

#[tokio::test]
async fn removing_is_scoped_to_the_owner_and_ends_other_sessions() {
    let (_dir, db, first) = database().await;
    let other = user(&db, "dev").await;
    let own = open(&db, &first).await;
    add(&db, &own, new(&first, "laptop", 1)).await.unwrap();
    let id = db.passkeys(first.id).await.unwrap()[0].id;
    db.sign_in_with_passkey(&actor(), first.id, id, fresh())
        .await
        .unwrap()
        .unwrap();

    let not_theirs = db.remove_passkey(&actor(), other.id, id, None).await;
    let before = live(&db, &first).await;
    db.remove_passkey(&actor(), first.id, id, Some(keep(&own)))
        .await
        .unwrap();
    let again = db.remove_passkey(&actor(), first.id, id, None).await;

    assert!(
        matches!(not_theirs, Err(DbError::NotFound { what: "passkey" })),
        "{not_theirs:?}"
    );
    assert_eq!(before, 2);
    assert_eq!(live(&db, &first).await, 1);
    assert!(
        matches!(again, Err(DbError::NotFound { what: "passkey" })),
        "{again:?}"
    );
}

#[tokio::test]
async fn a_new_password_from_the_server_and_a_reset_drop_passkeys() {
    let (_dir, db, first) = database().await;
    let other = user(&db, "dev").await;
    for (user, byte) in [(&first, 1), (&other, 2)] {
        let own = open(&db, user).await;
        add(&db, &own, new(user, "laptop", byte)).await.unwrap();
    }

    db.set_password(&actor(), first.id, &hash(), None)
        .await
        .unwrap();
    db.reset_second_factor(&actor(), other.id).await.unwrap();

    for user in [first, other] {
        assert_eq!(db.passkeys(user.id).await.unwrap(), Vec::new());
        assert!(!db.has_second_factor(user.id).await.unwrap());
    }
}

#[tokio::test]
async fn a_passkey_is_found_by_its_credential_and_keeps_what_it_reports() {
    let (_dir, db, user) = database().await;
    let own = open(&db, &user).await;
    add(&db, &own, new(&user, "laptop", 7)).await.unwrap();

    let found = db
        .passkey_by_credential(vec![7; 16])
        .await
        .unwrap()
        .unwrap();
    db.update_passkey(found.id, "{\"counter\":2}".to_owned())
        .await
        .unwrap();
    let after = db.passkeys(user.id).await.unwrap().remove(0);
    let unknown = db.passkey_by_credential(vec![8; 16]).await.unwrap();

    assert_eq!(found.relying_party, SITE);
    assert_eq!(found.last_used_at_unix_ms, None);
    assert_eq!(after.data, "{\"counter\":2}");
    assert!(after.last_used_at_unix_ms.is_some());
    assert!(unknown.is_none());
}

/// Gives the panel the domain the test passkeys are made for, and opens it.
async fn publish(db: &Database, public: bool) {
    db.set_panel_domain(&actor(), &SITE.parse().unwrap())
        .await
        .unwrap();
    db.set_panel_mode(&actor(), public, None).await.unwrap();
}

/// A user with one passkey made for `relying_party`, and their session.
async fn with_passkey(db: &Database, user: &User, relying_party: &str) -> (Session, PasskeyId) {
    let own = open(db, user).await;
    let passkey = NewPasskey {
        relying_party: relying_party.to_owned(),
        ..new(user, "laptop", 1)
    };
    add(db, &own, passkey).await.unwrap();
    let id = db.passkeys(user.id).await.unwrap()[0].id;
    (own, id)
}

async fn remove(db: &Database, user: &User, own: &Session, id: PasskeyId) -> Result<(), DbError> {
    db.remove_passkey(&actor(), user.id, id, Some(keep(own)))
        .await
}

#[tokio::test]
async fn an_owners_last_factor_stays_while_the_panel_is_public() {
    let (_dir, db, user) = database().await;
    let (own, id) = with_passkey(&db, &user, SITE).await;
    publish(&db, true).await;

    let refused = remove(&db, &user, &own, id).await;

    assert!(
        matches!(refused, Err(DbError::SecondFactorKept)),
        "{refused:?}"
    );
    assert_eq!(db.passkeys(user.id).await.unwrap().len(), 1);
}

#[tokio::test]
async fn one_of_two_panel_passkeys_may_go_and_the_last_may_not() {
    let (_dir, db, user) = database().await;
    let (own, first) = with_passkey(&db, &user, SITE).await;
    add(&db, &own, new(&user, "phone", 2)).await.unwrap();
    let second = db.passkeys(user.id).await.unwrap()[1].id;
    publish(&db, true).await;

    remove(&db, &user, &own, first).await.unwrap();
    let refused = remove(&db, &user, &own, second).await;

    assert!(
        matches!(refused, Err(DbError::SecondFactorKept)),
        "{refused:?}"
    );
}

#[tokio::test]
async fn a_private_panel_lets_the_last_factor_go() {
    let (_dir, db, user) = database().await;
    let (own, id) = with_passkey(&db, &user, SITE).await;
    publish(&db, false).await;

    remove(&db, &user, &own, id).await.unwrap();

    assert!(!db.has_second_factor(user.id).await.unwrap());
}

#[tokio::test]
async fn a_passkey_the_panel_does_not_accept_may_go() {
    let (_dir, db, user) = database().await;
    let (own, id) = with_passkey(&db, &user, "localhost").await;
    publish(&db, true).await;

    remove(&db, &user, &own, id).await.unwrap();

    assert_eq!(db.passkeys(user.id).await.unwrap(), Vec::new());
}

#[tokio::test]
async fn a_member_keeps_the_last_factor_only_while_an_admin() {
    let (_dir, db, _owner) = database().await;
    let member = db
        .create_user(&actor(), &"mia".parse().unwrap(), Role::Member, &hash())
        .await
        .unwrap();
    let project = db
        .create_project(&actor(), &"shop".parse().unwrap())
        .await
        .unwrap();
    let scope = Scope::Project(project.id);
    let (own, id) = with_passkey(&db, &member, SITE).await;
    publish(&db, true).await;
    db.set_grant(&actor(), member.id, scope, GrantRole::Admin)
        .await
        .unwrap();
    let own = {
        // A grant may have ended the session.
        let found = db
            .sessions(
                member.id,
                SessionTime {
                    now_unix_ms: now(),
                    idle_timeout_ms: HOUR,
                },
            )
            .await
            .unwrap();
        found.into_iter().next().unwrap_or(own)
    };

    let as_admin = remove(&db, &member, &own, id).await;
    db.set_grant(&actor(), member.id, scope, GrantRole::Developer)
        .await
        .unwrap();
    let as_developer = remove(&db, &member, &own, id).await;

    assert!(
        matches!(as_admin, Err(DbError::SecondFactorKept)),
        "{as_admin:?}"
    );
    as_developer.unwrap();
}
