//! Sessions: migration 0006's CHECKs and triggers, the timeouts, the cap
//! per user, revoking, and the sign-in and re-authentication that open and
//! elevate them.

use rakitra_auth::{PasswordHash, SessionToken};
use rakitra_core::{SessionId, UserId};
use rusqlite::params;

use crate::accounts_tests::hash;
use crate::{
    Actor, Database, DbError, Keep, MAX_SESSIONS_PER_USER, NewSession, Reauthentication, Role,
    Session, SessionTime, SignInProof, TOUCH_EVERY_MS, User, UserAgent,
};

/// The start of every test session: 2026-12-11 in Unix milliseconds.
const START: i64 = 1_796_947_200_000;
const IDLE: i64 = 30 * 60_000;
const HOUR: i64 = 3_600_000;

struct Fixture {
    _parent: tempfile::TempDir,
    db: Database,
    user: User,
}

async fn fixture() -> Fixture {
    let parent = tempfile::tempdir().unwrap();
    let db = Database::open(&parent.path().join("data")).unwrap();
    let user = add_user(&db, "ops").await;
    Fixture {
        _parent: parent,
        db,
        user,
    }
}

async fn add_user(db: &Database, name: &str) -> User {
    db.create_user(&owner(), &name.parse().unwrap(), Role::Owner, &hash())
        .await
        .unwrap()
}

fn owner() -> Actor {
    Actor::new("owner", "socket").unwrap()
}

fn actor() -> Actor {
    Actor::new("ops", "203.0.113.7").unwrap()
}

fn at(now: i64) -> SessionTime {
    SessionTime {
        now_unix_ms: now,
        idle_timeout_ms: IDLE,
    }
}

/// A session opening at `start` for twelve hours, with its token.
fn new_at(start: i64) -> (SessionToken, NewSession) {
    let token = SessionToken::generate().unwrap();
    let new = NewSession {
        token: token.hash(),
        at_unix_ms: start,
        expires_at_unix_ms: start.saturating_add(12 * HOUR),
        idle_timeout_ms: IDLE,
        sudo_until_unix_ms: Some(start.saturating_add(10 * 60_000)),
        user_agent: UserAgent::lossy("rakitra-cli/0.1"),
    };
    (token, new)
}

/// `session`, kept by a change of credentials written at `now`.
fn kept(session: &Session, now: i64) -> Keep {
    Keep {
        session: session.id,
        clock: std::sync::Arc::new(move || now),
    }
}

/// Signs `user` in with a password at `start`.
async fn open(db: &Database, user: &User, start: i64) -> (SessionToken, Session) {
    let (token, new) = new_at(start);
    let session = db
        .sign_in_with(&actor(), user.id, &hash(), SignInProof::Password, new)
        .await
        .unwrap()
        .unwrap();
    (token, session)
}

async fn find(db: &Database, token: &SessionToken, now: i64) -> Option<Session> {
    db.session(token.hash(), at(now)).await.unwrap()
}

async fn actions(db: &Database) -> Vec<(String, Option<String>)> {
    db.audit_events(0, 1000)
        .await
        .unwrap()
        .into_iter()
        .map(|event| (event.action, event.target))
        .collect()
}

async fn last_action(db: &Database) -> (String, Option<String>) {
    actions(db).await.pop().unwrap()
}

// --- Opening and finding ----------------------------------------------------

#[tokio::test]
async fn a_sign_in_opens_a_session_found_by_its_token_only() {
    let f = fixture().await;

    let (token, opened) = open(&f.db, &f.user, START).await;
    let found = find(&f.db, &token, START + 1).await.unwrap();

    assert_eq!(found, opened);
    assert_eq!(found.user, f.user);
    assert_eq!(found.created_at_unix_ms, START);
    assert_eq!(found.last_seen_at_unix_ms, START);
    assert_eq!(found.expires_at_unix_ms, START + 12 * HOUR);
    assert_eq!(found.sudo_until_unix_ms, Some(START + 600_000));
    assert_eq!(found.source, "203.0.113.7");
    assert_eq!(
        found.user_agent.as_ref().map(UserAgent::as_str),
        Some("rakitra-cli/0.1")
    );
    let other = SessionToken::generate().unwrap();
    assert_eq!(find(&f.db, &other, START + 1).await, None);
    assert_eq!(
        last_action(&f.db).await,
        ("user.sign_in".into(), Some(format!("ops ({})", f.user.id)))
    );
    // Only the hash is stored.
    let stored: Vec<u8> = f
        .db
        .read(|conn| Ok(conn.query_row("SELECT token_hash FROM sessions", [], |row| row.get(0))?))
        .await
        .unwrap();
    assert_eq!(stored, token.hash().as_bytes());
}

#[tokio::test]
async fn a_session_with_times_that_do_not_fit_opens_nothing_and_takes_no_proof() {
    let f = fixture().await;
    let (_, hashes) = crate::accounts_tests::recovery();
    f.db.set_recovery_codes(&owner(), f.user.id, &hashes, None)
        .await
        .unwrap();
    let code = SignInProof::Recovery {
        slot: 0,
        hash: *hashes[0].as_bytes(),
    };
    let before = actions(&f.db).await.len();

    for (expires, sudo) in [(START, None), (START + HOUR, Some(START + HOUR + 1))] {
        let (_, mut new) = new_at(START);
        new.expires_at_unix_ms = expires;
        new.sudo_until_unix_ms = sudo;
        let refused =
            f.db.sign_in_with(&actor(), f.user.id, &hash(), code, new)
                .await;
        assert!(
            matches!(
                refused,
                Err(DbError::Invalid {
                    what: "session",
                    ..
                })
            ),
            "{refused:?}"
        );
    }

    assert_eq!(actions(&f.db).await.len(), before);
    assert_eq!(f.db.recovery_codes(f.user.id).await.unwrap().len(), 10);
    assert_eq!(f.db.sessions(f.user.id, at(START)).await.unwrap(), []);
}

#[tokio::test]
async fn a_failed_proof_opens_no_session() {
    let f = fixture().await;
    let ghost = UserId::generate();
    let wrong = SignInProof::Recovery {
        slot: 0,
        hash: [7; 32],
    };

    let (_, new) = new_at(START);
    let none =
        f.db.sign_in_with(&actor(), f.user.id, &hash(), wrong, new)
            .await;
    let (_, new) = new_at(START);
    let gone =
        f.db.sign_in_with(&actor(), ghost, &hash(), SignInProof::Password, new)
            .await;

    assert_eq!((none.unwrap(), gone.unwrap()), (None, None));
    assert_eq!(f.db.sessions(f.user.id, at(START)).await.unwrap(), []);
}

// --- Timeouts and last use --------------------------------------------------

#[tokio::test]
async fn a_session_ends_at_its_idle_timeout() {
    let f = fixture().await;
    let (token, _) = open(&f.db, &f.user, START).await;

    assert!(find(&f.db, &token, START + IDLE - 1).await.is_some());
    // That read moved its last use; a fresh session shows the edge.
    let (token, _) = open(&f.db, &f.user, START).await;
    assert!(find(&f.db, &token, START + IDLE).await.is_none());
}

#[tokio::test]
async fn using_a_session_keeps_it_alive_until_its_absolute_timeout() {
    let f = fixture().await;
    let (token, _) = open(&f.db, &f.user, START).await;
    let end = START + 12 * HOUR;

    // Used every 20 minutes, it never idles out.
    let mut now = START;
    while now + 20 * 60_000 < end {
        now += 20 * 60_000;
        assert!(find(&f.db, &token, now).await.is_some(), "{now}");
    }
    assert!(find(&f.db, &token, end - 1).await.is_some());
    assert!(find(&f.db, &token, end).await.is_none());
}

#[tokio::test]
async fn the_last_use_is_written_at_most_once_a_minute_and_never_back() {
    let f = fixture().await;
    let (token, _) = open(&f.db, &f.user, START).await;

    let early = find(&f.db, &token, START + TOUCH_EVERY_MS - 1).await;
    let moved = find(&f.db, &token, START + TOUCH_EVERY_MS).await;
    let back = find(&f.db, &token, START + 5).await;

    assert_eq!(early.unwrap().last_seen_at_unix_ms, START);
    assert_eq!(moved.unwrap().last_seen_at_unix_ms, START + TOUCH_EVERY_MS);
    // A clock read late, or a request that started before, moves nothing.
    assert_eq!(back.unwrap().last_seen_at_unix_ms, START + TOUCH_EVERY_MS);
}

#[tokio::test]
async fn a_session_read_without_a_use_keeps_its_last_use_and_its_timeouts() {
    let f = fixture().await;
    let (token, session) = open(&f.db, &f.user, START).await;
    let peek = |now| f.db.session_without_use(token.hash(), at(now));

    let later = peek(START + TOUCH_EVERY_MS).await.unwrap().unwrap();
    let still = find(&f.db, &token, START + 1).await.unwrap();

    assert_eq!(later.id, session.id);
    assert_eq!(later.last_seen_at_unix_ms, START);
    assert_eq!(still.last_seen_at_unix_ms, START);
    assert!(peek(START + IDLE - 1).await.unwrap().is_some());
    assert!(peek(START + IDLE).await.unwrap().is_none());
    f.db.revoke_session(&owner(), f.user.id, session.id, at(START + 1))
        .await
        .unwrap();
    assert!(peek(START + 2).await.unwrap().is_none());
}

#[test]
fn sudo_holds_until_its_end() {
    let session = |sudo| Session {
        id: SessionId::generate(),
        user: User {
            id: UserId::generate(),
            username: "ops".parse().unwrap(),
            role: Role::Owner,
            created_at_unix_ms: 0,
        },
        created_at_unix_ms: 0,
        last_seen_at_unix_ms: 0,
        expires_at_unix_ms: 100,
        sudo_until_unix_ms: sudo,
        source: "socket".into(),
        user_agent: None,
    };

    assert!(session(Some(10)).in_sudo(9));
    assert!(!session(Some(10)).in_sudo(10));
    assert!(!session(None).in_sudo(0));
}

// --- The cap per user -------------------------------------------------------

#[tokio::test]
async fn signing_in_past_the_cap_drops_the_session_used_longest_ago() {
    let f = fixture().await;
    let mut tokens = Vec::new();
    for n in 0..MAX_SESSIONS_PER_USER {
        let start = START + i64::try_from(n).unwrap();
        tokens.push(open(&f.db, &f.user, start).await.0);
    }
    // The first is used again, so the second is the one used longest ago.
    let now = START + TOUCH_EVERY_MS + 100;
    assert!(find(&f.db, &tokens[0], now).await.is_some());

    let (newest, _) = open(&f.db, &f.user, now).await;

    let left = f.db.sessions(f.user.id, at(now)).await.unwrap();
    assert_eq!(left.len(), MAX_SESSIONS_PER_USER);
    assert!(find(&f.db, &tokens[1], now).await.is_none());
    assert!(find(&f.db, &tokens[0], now).await.is_some());
    assert!(find(&f.db, &tokens[2], now).await.is_some());
    assert!(find(&f.db, &newest, now).await.is_some());
    // The list starts with the one used last.
    assert_eq!(left[0].created_at_unix_ms, now);
}

#[tokio::test]
async fn signing_in_past_the_cap_drops_ended_sessions_before_good_ones() {
    let f = fixture().await;
    let mut tokens = Vec::new();
    for n in 1..MAX_SESSIONS_PER_USER {
        tokens.push(
            open(&f.db, &f.user, START + i64::try_from(n).unwrap())
                .await
                .0,
        );
    }
    // The 16th opened last, so it was used last, but it ends at once.
    let (ended, mut short) = new_at(START + 16);
    short.expires_at_unix_ms = START + 17;
    short.sudo_until_unix_ms = None;
    f.db.sign_in_with(&actor(), f.user.id, &hash(), SignInProof::Password, short)
        .await
        .unwrap()
        .unwrap();
    let now = START + 20;

    open(&f.db, &f.user, now).await;

    // Every good session stayed, the one used longest ago too; the ended
    // one is gone from the table, not only from the answers.
    for token in &tokens {
        assert!(find(&f.db, token, now).await.is_some());
    }
    let hash = ended.hash().as_bytes().to_vec();
    let stored: i64 =
        f.db.read(move |conn| {
            let sql = "SELECT count(*) FROM sessions WHERE token_hash = ?1";
            Ok(conn.query_row(sql, [hash], |row| row.get(0))?)
        })
        .await
        .unwrap();
    assert_eq!(stored, 0);
    let left = f.db.sessions(f.user.id, at(now)).await.unwrap();
    assert_eq!(left.len(), MAX_SESSIONS_PER_USER);
}

#[tokio::test]
async fn the_cap_is_per_user() {
    let f = fixture().await;
    let other = add_user(&f.db, "dev").await;
    for n in 0..MAX_SESSIONS_PER_USER {
        open(&f.db, &f.user, START + i64::try_from(n).unwrap()).await;
    }

    open(&f.db, &other, START).await;

    let mine = f.db.sessions(f.user.id, at(START + 100)).await.unwrap();
    let theirs = f.db.sessions(other.id, at(START + 100)).await.unwrap();
    assert_eq!((mine.len(), theirs.len()), (MAX_SESSIONS_PER_USER, 1));
}

// --- Listing, revoking, signing out, purging --------------------------------

#[tokio::test]
async fn the_list_holds_only_good_sessions_of_that_user() {
    let f = fixture().await;
    let other = add_user(&f.db, "dev").await;
    let (_, old) = open(&f.db, &f.user, START).await;
    let (_, recent) = open(&f.db, &f.user, START + IDLE).await;
    open(&f.db, &other, START + IDLE).await;

    let listed = f.db.sessions(f.user.id, at(START + IDLE)).await.unwrap();
    let ids: Vec<SessionId> = listed.iter().map(|session| session.id).collect();

    // The first idled out at START + IDLE.
    assert_eq!(ids, [recent.id]);
    assert_ne!(old.id, recent.id);
    let ghost = f.db.sessions(UserId::generate(), at(START)).await.unwrap();
    assert_eq!(ghost, []);
}

#[tokio::test]
async fn revoking_a_session_ends_it_and_is_audited() {
    let f = fixture().await;
    let (token, session) = open(&f.db, &f.user, START).await;

    f.db.revoke_session(&owner(), f.user.id, session.id, at(START + 1))
        .await
        .unwrap();

    assert!(find(&f.db, &token, START + 2).await.is_none());
    assert_eq!(
        last_action(&f.db).await,
        (
            "session.revoke".into(),
            Some(format!("ops ({})", session.id))
        )
    );
}

#[tokio::test]
async fn only_an_existing_session_of_that_user_is_revoked() {
    let f = fixture().await;
    let other = add_user(&f.db, "dev").await;
    let (token, session) = open(&f.db, &f.user, START).await;
    let before = actions(&f.db).await.len();

    let results = [
        f.db.revoke_session(&owner(), other.id, session.id, at(START))
            .await,
        f.db.revoke_session(&owner(), f.user.id, SessionId::generate(), at(START))
            .await,
        f.db.revoke_session(&owner(), UserId::generate(), session.id, at(START))
            .await,
    ];

    assert!(matches!(
        results[0],
        Err(DbError::NotFound { what: "session" })
    ));
    assert!(matches!(
        results[1],
        Err(DbError::NotFound { what: "session" })
    ));
    assert!(matches!(
        results[2],
        Err(DbError::NotFound { what: "user" })
    ));
    assert!(find(&f.db, &token, START + 1).await.is_some());
    assert_eq!(actions(&f.db).await.len(), before);
}

#[tokio::test]
async fn revoking_all_sessions_keeps_only_the_one_named() {
    let f = fixture().await;
    let other = add_user(&f.db, "dev").await;
    let (a, _) = open(&f.db, &f.user, START).await;
    let (b, keep) = open(&f.db, &f.user, START).await;
    let (theirs, _) = open(&f.db, &other, START).await;

    let gone =
        f.db.revoke_sessions(&owner(), f.user.id, Some(keep.id), START)
            .await
            .unwrap();
    assert_eq!(gone, 1);
    assert!(find(&f.db, &a, START + 1).await.is_none());
    assert!(find(&f.db, &b, START + 1).await.is_some());
    assert_eq!(
        last_action(&f.db).await,
        (
            "session.revoke_all".into(),
            Some(format!("ops ({})", f.user.id))
        )
    );

    let gone =
        f.db.revoke_sessions(&owner(), f.user.id, None, START)
            .await
            .unwrap();
    assert_eq!(gone, 1);
    assert!(find(&f.db, &b, START + 1).await.is_none());
    assert!(find(&f.db, &theirs, START + 1).await.is_some());
    let ghost =
        f.db.revoke_sessions(&owner(), UserId::generate(), None, START)
            .await;
    assert!(matches!(ghost, Err(DbError::NotFound { what: "user" })));
}

#[tokio::test]
async fn signing_out_ends_the_session_once() {
    let f = fixture().await;
    let (token, session) = open(&f.db, &f.user, START).await;
    let before = actions(&f.db).await.len();

    let first = f.db.sign_out(&actor(), &session, START + 1).await.unwrap();
    let second = f.db.sign_out(&actor(), &session, START + 2).await.unwrap();

    assert_eq!((first, second), (true, false));
    assert!(find(&f.db, &token, START + 3).await.is_none());
    let after = actions(&f.db).await;
    assert_eq!(after.len(), before + 1);
    assert_eq!(after[before].0, "user.sign_out");
}

#[tokio::test]
async fn purging_deletes_only_sessions_no_longer_good() {
    let f = fixture().await;
    open(&f.db, &f.user, START).await;
    let (_, mut long) = new_at(START);
    long.expires_at_unix_ms = START + IDLE + 1;
    f.db.sign_in_with(&actor(), f.user.id, &hash(), SignInProof::Password, long)
        .await
        .unwrap();
    // Another user's, so signing in does not clear the first two.
    let other = add_user(&f.db, "dev").await;
    let (kept, _) = open(&f.db, &other, START + IDLE).await;

    // At START + IDLE the first two idled out; the third is good.
    let gone = f.db.purge_sessions(at(START + IDLE)).await.unwrap();

    assert_eq!(gone, 2);
    assert!(find(&f.db, &kept, START + IDLE).await.is_some());
    let stored: i64 = f
        .db
        .read(|conn| Ok(conn.query_row("SELECT count(*) FROM sessions", [], |row| row.get(0))?))
        .await
        .unwrap();
    assert_eq!(stored, 1);
    // Past the absolute end it goes too, however recently used.
    let end = START + IDLE + 12 * HOUR;
    assert_eq!(f.db.purge_sessions(at(end)).await.unwrap(), 1);
}

#[tokio::test]
async fn a_new_password_revokes_every_other_session() {
    let f = fixture().await;
    let hash = crate::accounts_tests::hash();
    let (a, _) = open(&f.db, &f.user, START).await;
    let (b, keep) = open(&f.db, &f.user, START).await;

    f.db.set_password(&owner(), f.user.id, &hash, Some(kept(&keep, START + 1)))
        .await
        .unwrap();
    assert!(find(&f.db, &a, START + 1).await.is_none());
    assert!(find(&f.db, &b, START + 1).await.is_some());

    f.db.set_password(&owner(), f.user.id, &hash, None)
        .await
        .unwrap();
    assert!(find(&f.db, &b, START + 1).await.is_none());
}

#[tokio::test]
async fn deleting_a_user_deletes_their_sessions() {
    let f = fixture().await;
    let other = add_user(&f.db, "dev").await;
    let (token, _) = open(&f.db, &other, START).await;

    f.db.delete_user(&owner(), other.id).await.unwrap();

    assert!(find(&f.db, &token, START + 1).await.is_none());
}

// --- Re-authentication ------------------------------------------------------

/// Re-authenticates `session` at `now` for a window to `until`, rotating
/// it to a fresh token: that token and the session, if it held.
/// Re-authenticates the fixture's user's `session`.
async fn raise(
    f: &Fixture,
    session: SessionId,
    proof: SignInProof,
    now: i64,
    until: i64,
) -> Result<Option<(SessionToken, Session)>, DbError> {
    raise_as(&f.db, f.user.id, session, proof, now, until).await
}

async fn raise_as(
    db: &Database,
    user: UserId,
    session: SessionId,
    proof: SignInProof,
    now: i64,
    until: i64,
) -> Result<Option<(SessionToken, Session)>, DbError> {
    let token = SessionToken::generate().unwrap();
    let raised = db
        .reauth_with(
            &actor(),
            &hash(),
            proof,
            Reauthentication {
                user,
                session,
                time: at(now),
                sudo_until_unix_ms: until,
                token: token.hash(),
            },
        )
        .await?;
    Ok(raised.map(|session| (token, session)))
}

#[tokio::test]
async fn reauth_rotates_the_session_and_opens_its_sudo_window() {
    let f = fixture().await;
    let (old, mut new) = new_at(START);
    new.sudo_until_unix_ms = None;
    let session =
        f.db.sign_in_with(&actor(), f.user.id, &hash(), SignInProof::Password, new)
            .await
            .unwrap()
            .unwrap();
    let now = START + HOUR / 4;
    assert!(!session.in_sudo(now));

    let (token, raised) = raise(&f, session.id, SignInProof::Password, now, now + 600_000)
        .await
        .unwrap()
        .unwrap();
    let found = find(&f.db, &token, now).await.unwrap();

    assert_eq!(found, raised);
    assert_ne!(found.id, session.id);
    assert_eq!(found.sudo_until_unix_ms, Some(now + 600_000));
    assert!(found.in_sudo(now + 599_999));
    assert_eq!(found.last_seen_at_unix_ms, now);
    // The rest of the session carries over.
    assert_eq!(found.created_at_unix_ms, session.created_at_unix_ms);
    assert_eq!(found.expires_at_unix_ms, session.expires_at_unix_ms);
    assert_eq!(
        (&found.source, &found.user_agent),
        (&session.source, &session.user_agent)
    );
    // The old token is no session any more, so a copy of it gains nothing.
    assert!(find(&f.db, &old, now).await.is_none());
    assert_eq!(f.db.sessions(f.user.id, at(now)).await.unwrap(), [found]);
    assert_eq!(
        last_action(&f.db).await,
        ("user.reauth".into(), Some(format!("ops ({})", f.user.id)))
    );
}

#[tokio::test]
async fn reauth_never_opens_the_window_past_the_session_end() {
    let f = fixture().await;
    let (mut token, mut session) = open(&f.db, &f.user, START).await;
    let late = START + 12 * HOUR - 1;
    let mut now = START;
    while now + IDLE / 2 < late {
        now += IDLE / 2;
        find(&f.db, &token, now).await.unwrap();
    }

    (token, session) = raise(&f, session.id, SignInProof::Password, late, late + HOUR)
        .await
        .unwrap()
        .unwrap();

    assert_eq!(session.sudo_until_unix_ms, Some(START + 12 * HOUR));
    assert!(find(&f.db, &token, late).await.is_some());
}

#[tokio::test]
async fn reauth_never_shortens_an_open_window_and_refuses_one_already_over() {
    let f = fixture().await;
    let (_, session) = open(&f.db, &f.user, START).await;
    let (_, hashes) = crate::accounts_tests::recovery();
    f.db.set_recovery_codes(
        &owner(),
        f.user.id,
        &hashes,
        Some(kept(&session, START + 1)),
    )
    .await
    .unwrap();
    let code = SignInProof::Recovery {
        slot: 0,
        hash: *hashes[0].as_bytes(),
    };
    let before = actions(&f.db).await.len();

    // The window from signing in ends at START + 10 min.
    for until in [START + 1, START] {
        let refused = raise(&f, session.id, code, START + 1, until).await;
        assert!(
            matches!(
                refused,
                Err(DbError::Invalid {
                    what: "sudo window",
                    ..
                })
            ),
            "{until}: {:?}",
            refused.map(|raised| raised.map(|(_, session)| session))
        );
    }
    assert_eq!(actions(&f.db).await.len(), before);
    assert_eq!(f.db.recovery_codes(f.user.id).await.unwrap().len(), 10);

    let (_, raised) = raise(&f, session.id, SignInProof::Password, START + 2, START + 3)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(raised.sudo_until_unix_ms, Some(START + 600_000));
}

#[tokio::test]
async fn a_new_second_factor_revokes_every_other_session() {
    let f = fixture().await;
    let ring = crate::accounts_tests::ring(&[1]);
    let secret = crate::accounts_tests::secret();
    let (_, hashes) = crate::accounts_tests::recovery();
    // Opened before TOTP is on: a password alone signs in only until then.
    let (first, keep) = open(&f.db, &f.user, START).await;
    let (second, _) = open(&f.db, &f.user, START).await;
    let (third, _) = open(&f.db, &f.user, START).await;

    f.db.set_recovery_codes(&owner(), f.user.id, &hashes, Some(kept(&keep, START + 1)))
        .await
        .unwrap();
    assert!(find(&f.db, &second, START + 1).await.is_none());
    assert!(find(&f.db, &third, START + 1).await.is_none());
    assert!(find(&f.db, &first, START + 1).await.is_some());

    let (fourth, _) = open(&f.db, &f.user, START).await;
    f.db.set_totp(
        &owner(),
        &ring,
        f.user.id,
        &secret,
        None,
        Some(kept(&keep, START + 1)),
    )
    .await
    .unwrap();
    assert!(find(&f.db, &fourth, START + 1).await.is_none());
    assert!(find(&f.db, &first, START + 1).await.is_some());

    f.db.remove_totp(&owner(), f.user.id, None).await.unwrap();
    assert!(find(&f.db, &first, START + 1).await.is_none());
}

#[tokio::test]
async fn a_reauth_is_audited_on_the_database_clock_with_its_recovery_code() {
    let f = fixture().await;
    // A session on a clock far behind the database's (2001).
    let old = 1_000_000_000_000;
    let (_, session) = open(&f.db, &f.user, old).await;
    let (_, hashes) = crate::accounts_tests::recovery();
    f.db.set_recovery_codes(&owner(), f.user.id, &hashes, Some(kept(&session, old + 1)))
        .await
        .unwrap();
    let code = SignInProof::Recovery {
        slot: 0,
        hash: *hashes[0].as_bytes(),
    };

    let raised = raise(&f, session.id, code, old + 1, old + 2).await;

    assert!(raised.unwrap().is_some());
    let events = f.db.audit_events(0, 1000).await.unwrap();
    let last: Vec<(&str, i64)> = events
        .iter()
        .rev()
        .take(2)
        .map(|event| (event.action.as_str(), event.at_unix_ms))
        .collect();
    assert_eq!(last[0].0, "user.reauth");
    assert_eq!(last[1].0, "user.recovery.use");
    assert!(last.iter().all(|(_, at)| *at >= START), "{last:?}");
}

#[tokio::test]
async fn a_password_set_again_meanwhile_fails_a_reauth_and_keeps_the_session() {
    let f = fixture().await;
    let (token, session) = open(&f.db, &f.user, START).await;
    let keep = Some(kept(&session, START + 1));
    f.db.set_password(&owner(), f.user.id, &PasswordHash::dummy(), keep)
        .await
        .unwrap();
    let before = actions(&f.db).await.len();

    let now = START + 2;
    let raised = raise(&f, session.id, SignInProof::Password, now, now + HOUR).await;

    assert!(raised.unwrap().is_none());
    assert_eq!(actions(&f.db).await.len(), before);
    let found = find(&f.db, &token, now).await.unwrap();
    assert_eq!(
        (found.id, found.sudo_until_unix_ms),
        (session.id, session.sudo_until_unix_ms)
    );
}

#[tokio::test]
async fn reauth_fails_without_a_good_session_or_proof() {
    let f = fixture().await;
    let (_, session) = open(&f.db, &f.user, START).await;
    let wrong = SignInProof::Recovery {
        slot: 0,
        hash: [7; 32],
    };
    let dev = add_user(&f.db, "dev").await;
    let before = actions(&f.db).await.len();
    let reauth = |id, proof, now: i64| raise(&f, id, proof, now, now + 1000);

    let results = [
        reauth(session.id, wrong, START + 1).await,
        reauth(SessionId::generate(), SignInProof::Password, START + 1).await,
        reauth(session.id, SignInProof::Password, START + IDLE).await,
        // Proved for another account.
        raise_as(
            &f.db,
            dev.id,
            session.id,
            SignInProof::Password,
            START + 1,
            START + 2,
        )
        .await,
    ];

    for result in results {
        assert!(result.unwrap().is_none());
    }
    assert_eq!(actions(&f.db).await.len(), before);
}

// --- Schema -----------------------------------------------------------------

/// Inserts a session row as raw SQL; the error SQLite gives, if any.
async fn insert(db: &Database, user: UserId, row: RawSession) -> Result<(), String> {
    db.write(move |conn| {
        conn.execute(
            "INSERT INTO sessions (id, user_id, token_hash, created_at, last_seen_at, \
             expires_at, sudo_until, source, user_agent) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                row.id,
                user.to_string(),
                row.hash,
                row.created,
                row.seen,
                row.expires,
                row.sudo,
                row.source,
                row.agent
            ],
        )?;
        Ok(())
    })
    .await
    .map_err(|error| message(&error))
}

/// What SQLite said, for a failed statement.
fn message(error: &DbError) -> String {
    std::error::Error::source(error).map_or_else(|| error.to_string(), ToString::to_string)
}

#[derive(Clone)]
struct RawSession {
    id: String,
    hash: Vec<u8>,
    created: i64,
    seen: i64,
    expires: i64,
    sudo: Option<i64>,
    source: String,
    agent: Option<String>,
}

fn raw() -> RawSession {
    RawSession {
        id: SessionId::generate().to_string(),
        hash: SessionToken::generate().unwrap().hash().as_bytes().to_vec(),
        created: 100,
        seen: 100,
        expires: 200,
        sudo: Some(150),
        source: "socket".into(),
        agent: Some("ua".into()),
    }
}

#[tokio::test]
async fn the_schema_refuses_sessions_of_the_wrong_shape() {
    let f = fixture().await;
    let with = |change: fn(&mut RawSession)| {
        let mut row = raw();
        change(&mut row);
        row
    };
    let cases: [(&str, RawSession); 13] = [
        ("id", with(|r| r.id = "x".into())),
        (
            "v4 id",
            with(|r| r.id = "0190f3c4-7a1b-4c2d-8e3f-4a5b6c7d8e9f".into()),
        ),
        ("hash", with(|r| r.hash = vec![0; 31])),
        ("seen", with(|r| r.seen = 99)),
        ("expires", with(|r| r.expires = 100)),
        ("sudo early", with(|r| r.sudo = Some(100))),
        ("sudo late", with(|r| r.sudo = Some(201))),
        ("source", with(|r| r.source = String::new())),
        ("long source", with(|r| r.source = "s".repeat(257))),
        ("agent", with(|r| r.agent = Some(String::new()))),
        ("agent tab", with(|r| r.agent = Some("a\tb".into()))),
        ("agent é", with(|r| r.agent = Some("é".into()))),
        ("long agent", with(|r| r.agent = Some("a".repeat(257)))),
    ];

    for (what, row) in cases {
        let refused = insert(&f.db, f.user.id, row).await;
        assert!(refused.is_err(), "{what}");
    }
    let edge = RawSession {
        sudo: Some(200),
        source: "s".repeat(256),
        agent: Some("~".repeat(256)),
        ..raw()
    };
    insert(&f.db, f.user.id, edge).await.unwrap();
    let missing = insert(&f.db, UserId::generate(), raw()).await;
    assert!(missing.unwrap_err().contains("FOREIGN KEY"));
}

#[tokio::test]
async fn the_schema_holds_a_token_once_and_the_cap_per_user() {
    let f = fixture().await;
    let first = raw();
    insert(&f.db, f.user.id, first.clone()).await.unwrap();
    let twice = RawSession {
        id: SessionId::generate().to_string(),
        ..first
    };
    assert!(
        insert(&f.db, f.user.id, twice)
            .await
            .unwrap_err()
            .contains("UNIQUE")
    );

    // The trigger holds the same number as the code.
    for _ in 1..MAX_SESSIONS_PER_USER {
        insert(&f.db, f.user.id, raw()).await.unwrap();
    }
    let refused = insert(&f.db, f.user.id, raw()).await.unwrap_err();
    let limit = format!("at most {MAX_SESSIONS_PER_USER} sessions");
    assert!(refused.contains(&limit), "{refused}");
}

#[tokio::test]
async fn a_stored_session_only_moves_its_last_use_forward_and_its_sudo_window() {
    let f = fixture().await;
    insert(&f.db, f.user.id, raw()).await.unwrap();
    let other = add_user(&f.db, "dev").await;
    let update = |set: String| {
        f.db.write(move |conn| Ok(conn.execute(&format!("UPDATE sessions SET {set}"), [])?))
    };

    for set in [
        format!("id = '{}'", SessionId::generate()),
        format!("user_id = '{}'", other.id),
        "token_hash = zeroblob(32)".to_owned(),
        "created_at = 99".to_owned(),
        "expires_at = 190".to_owned(),
        "source = 'elsewhere'".to_owned(),
        "user_agent = NULL".to_owned(),
        "last_seen_at = 99".to_owned(),
    ] {
        let refused = message(&update(set.clone()).await.unwrap_err());
        assert!(refused.contains("only moves"), "{set}: {refused}");
    }
    assert_eq!(update("last_seen_at = 120".into()).await.unwrap(), 1);
    assert_eq!(update("sudo_until = 190".into()).await.unwrap(), 1);
    assert_eq!(update("sudo_until = NULL".into()).await.unwrap(), 1);
}

#[tokio::test]
async fn a_session_row_that_does_not_decode_is_corrupt() {
    let f = fixture().await;
    let (token, _) = open(&f.db, &f.user, START).await;
    f.db.write(|conn| {
        conn.execute_batch("PRAGMA ignore_check_constraints = ON")?;
        conn.execute_batch("DROP TRIGGER sessions_stay_put")?;
        conn.execute("UPDATE sessions SET user_agent = 'a\tb'", [])?;
        Ok(())
    })
    .await
    .unwrap();

    let found = f.db.session(token.hash(), at(START + 1)).await;

    assert!(
        matches!(
            found,
            Err(DbError::Corrupt {
                what: "session user agent"
            })
        ),
        "{found:?}"
    );
}

#[tokio::test]
async fn reauth_with_a_clock_gone_back_before_the_session_is_refused() {
    let f = fixture().await;
    let (old, mut new) = new_at(START);
    new.sudo_until_unix_ms = None;
    let session =
        f.db.sign_in_with(&actor(), f.user.id, &hash(), SignInProof::Password, new)
            .await
            .unwrap()
            .unwrap();
    let before = actions(&f.db).await.len();
    let now = START - HOUR / 3;

    for until in [START - HOUR / 6, START] {
        let refused = raise(&f, session.id, SignInProof::Password, now, until).await;
        assert!(
            matches!(
                refused,
                Err(DbError::Invalid {
                    what: "sudo window",
                    rule: "must end after the session began",
                })
            ),
            "{until}: {:?}",
            refused.map(|raised| raised.map(|(_, session)| session))
        );
    }

    assert_eq!(actions(&f.db).await.len(), before);
    assert_eq!(
        f.db.session(old.hash(), at(START)).await.unwrap(),
        Some(session.clone())
    );
    let (_, raised) = raise(&f, session.id, SignInProof::Password, now, START + 1)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(raised.sudo_until_unix_ms, Some(START + 1));
}

#[tokio::test]
async fn a_session_no_longer_good_is_not_revoked() {
    let f = fixture().await;
    let (_, idle) = open(&f.db, &f.user, START).await;
    let (_, late) = open(&f.db, &f.user, START + IDLE).await;
    let before = actions(&f.db).await.len();

    // Idle for exactly the timeout, and past its absolute end.
    let idled =
        f.db.revoke_session(&owner(), f.user.id, idle.id, at(START + IDLE))
            .await;
    let ended = late.expires_at_unix_ms;
    let over =
        f.db.revoke_session(&owner(), f.user.id, late.id, at(ended))
            .await;

    for refused in [idled, over] {
        assert!(
            matches!(refused, Err(DbError::NotFound { what: "session" })),
            "{refused:?}"
        );
    }
    assert_eq!(actions(&f.db).await.len(), before);
    // One idle timeout before its end, the late one is still revoked.
    f.db.revoke_session(&owner(), f.user.id, late.id, at(START + IDLE + 1))
        .await
        .unwrap();
}

#[tokio::test]
async fn a_change_of_credentials_needs_its_session_in_sudo_mode() {
    let f = fixture().await;
    let hash = crate::accounts_tests::hash();
    let ring = crate::accounts_tests::ring(&[1]);
    let secret = crate::accounts_tests::secret();
    let (_, hashes) = crate::accounts_tests::recovery();
    let other = add_user(&f.db, "dev").await;
    let (a, own) = open(&f.db, &f.user, START).await;
    let (_, theirs) = open(&f.db, &other, START).await;
    let (_, revoked) = open(&f.db, &f.user, START).await;
    // Turning TOTP on from `own` revokes `revoked`.
    f.db.set_totp(
        &owner(),
        &ring,
        f.user.id,
        &secret,
        None,
        Some(kept(&own, START)),
    )
    .await
    .unwrap();
    let before = actions(&f.db).await.len();
    // Sudo mode ends at START + 10 min, and the absolute timeout at 12 h.
    let sudo_end = START + 10 * 60_000;
    let refusals = [
        kept(&own, sudo_end),
        kept(&theirs, START + 1),
        kept(&revoked, START + 1),
        kept(&own, START + 12 * HOUR),
    ];

    for keep in refusals {
        let k = || Some(keep.clone());
        let results = [
            f.db.set_password(&owner(), f.user.id, &hash, k()).await,
            f.db.set_totp(&owner(), &ring, f.user.id, &secret, None, k())
                .await,
            f.db.remove_totp(&owner(), f.user.id, k()).await,
            f.db.set_recovery_codes(&owner(), f.user.id, &hashes, k())
                .await,
            f.db.renew_recovery_codes(&owner(), f.user.id, &hashes, keep.clone())
                .await,
            f.db.enroll_totp(
                &owner(),
                &ring,
                f.user.id,
                (&secret, 1),
                &hashes,
                keep.clone(),
            )
            .await,
        ];
        for result in results {
            assert!(
                matches!(result, Err(DbError::SudoEnded)),
                "{keep:?}: {result:?}"
            );
        }
    }

    assert_eq!(actions(&f.db).await.len(), before);
    let totp = f.db.totp(&ring, f.user.id).await.unwrap().unwrap();
    assert_eq!(totp.last_step, None);
    assert!(f.db.recovery_codes(f.user.id).await.unwrap().is_empty());
    assert!(find(&f.db, &a, START + 1).await.is_some());
    // The last millisecond of sudo mode still counts.
    f.db.remove_totp(&owner(), f.user.id, Some(kept(&own, sudo_end - 1)))
        .await
        .unwrap();
    assert!(f.db.totp(&ring, f.user.id).await.unwrap().is_none());
    // Without TOTP, sudo mode is still checked first.
    let late =
        f.db.remove_totp(&owner(), f.user.id, Some(kept(&own, sudo_end)))
            .await;
    assert!(matches!(late, Err(DbError::SudoEnded)), "{late:?}");
}

#[tokio::test]
async fn totp_and_its_recovery_codes_are_enrolled_together_or_not_at_all() {
    let f = fixture().await;
    let ring = crate::accounts_tests::ring(&[1]);
    let secret = crate::accounts_tests::secret();
    let (_, hashes) = crate::accounts_tests::recovery();
    let (_, own) = open(&f.db, &f.user, START).await;
    let (other, _) = open(&f.db, &f.user, START).await;
    let mut twice = hashes.clone();
    twice[1] = twice[0].clone();
    let before = actions(&f.db).await.len();

    let doubled =
        f.db.enroll_totp(
            &owner(),
            &ring,
            f.user.id,
            (&secret, 7),
            &twice,
            kept(&own, START + 1),
        )
        .await;
    let huge =
        f.db.enroll_totp(
            &owner(),
            &ring,
            f.user.id,
            (&secret, u64::MAX),
            &hashes,
            kept(&own, START + 1),
        )
        .await;
    let codes_first =
        f.db.renew_recovery_codes(&owner(), f.user.id, &hashes, kept(&own, START + 1))
            .await;

    assert!(
        matches!(
            doubled,
            Err(DbError::Invalid {
                what: "recovery codes",
                ..
            })
        ),
        "{doubled:?}"
    );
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
    assert!(
        matches!(
            codes_first,
            Err(DbError::NotFound {
                what: "second factor"
            })
        ),
        "{codes_first:?}"
    );
    assert_eq!(actions(&f.db).await.len(), before);
    assert!(f.db.totp(&ring, f.user.id).await.unwrap().is_none());
    assert!(find(&f.db, &other, START + 1).await.is_some());

    f.db.enroll_totp(
        &owner(),
        &ring,
        f.user.id,
        (&secret, 7),
        &hashes,
        kept(&own, START + 1),
    )
    .await
    .unwrap();

    let totp = f.db.totp(&ring, f.user.id).await.unwrap().unwrap();
    assert_eq!(totp.last_step, Some(7));
    assert_eq!(f.db.recovery_codes(f.user.id).await.unwrap().len(), 10);
    assert!(find(&f.db, &other, START + 1).await.is_none());
    let target = Some(format!("ops ({})", f.user.id));
    let all = actions(&f.db).await;
    assert_eq!(
        all[before..],
        [
            ("user.recovery.set".to_owned(), target.clone()),
            ("user.totp.set".to_owned(), target.clone()),
        ]
    );
    // With TOTP on, codes are renewed.
    let (_, fresh) = crate::accounts_tests::recovery();
    f.db.renew_recovery_codes(&owner(), f.user.id, &fresh, kept(&own, START + 2))
        .await
        .unwrap();
    let stored = f.db.recovery_codes(f.user.id).await.unwrap();
    assert_eq!(stored[0].hash.as_bytes(), fresh[0].as_bytes());
}

#[test]
fn a_kept_session_prints_its_id_but_not_its_clock() {
    let id = SessionId::generate();
    let keep = Keep {
        session: id,
        clock: std::sync::Arc::new(|| 1),
    };

    assert_eq!(
        format!("{keep:?}"),
        format!("Keep {{ session: {id:?}, .. }}")
    );
}

#[tokio::test]
async fn an_actor_in_sudo_mode_changes_only_while_its_session_is() {
    let f = fixture().await;
    let hash = crate::accounts_tests::hash();
    let (_, own) = open(&f.db, &f.user, START).await;
    let (_, gone) = open(&f.db, &f.user, START).await;
    f.db.revoke_session(&owner(), f.user.id, gone.id, at(START))
        .await
        .unwrap();
    let sudo_end = START + 10 * 60_000;
    let as_of = |session: &Session, now: i64| owner().in_sudo(kept(session, now));
    let before = actions(&f.db).await.len();

    let refused = [
        f.db.create_user(
            &as_of(&own, sudo_end),
            &"dev".parse().unwrap(),
            Role::Owner,
            &hash,
        )
        .await,
        f.db.create_user(
            &as_of(&gone, START + 1),
            &"dev".parse().unwrap(),
            Role::Owner,
            &hash,
        )
        .await,
    ];
    let made =
        f.db.create_user(
            &as_of(&own, sudo_end - 1),
            &"dev".parse().unwrap(),
            Role::Owner,
            &hash,
        )
        .await;

    for result in refused {
        assert!(matches!(result, Err(DbError::SudoEnded)), "{result:?}");
    }
    assert_eq!(made.unwrap().username.as_str(), "dev");
    assert_eq!(actions(&f.db).await.len(), before + 1);
}

#[test]
fn actors_are_equal_by_what_they_audit_and_the_session_they_act_through() {
    let id = SessionId::generate();
    let keep = |now: i64| Keep {
        session: id,
        clock: std::sync::Arc::new(move || now),
    };
    let other = Keep {
        session: SessionId::generate(),
        clock: std::sync::Arc::new(|| 1),
    };

    assert_eq!(owner().in_sudo(keep(1)), owner().in_sudo(keep(2)));
    assert_ne!(owner().in_sudo(keep(1)), owner().in_sudo(other));
    assert_ne!(owner().in_sudo(keep(1)), owner());
    assert_ne!(owner(), actor());
    assert_ne!(owner(), Actor::new("ops", "elsewhere").unwrap());
}
