//! API tokens: migration 0033 and the repository (ADR 0059).

use rakitra_core::ProjectId;

use crate::accounts_tests::hash;
use crate::{Actor, Database, DbError, MAX_API_TOKENS, NewApiToken, Role, TokenAccess, User};

fn actor() -> Actor {
    Actor::new("owner", "socket").unwrap()
}

async fn database() -> (tempfile::TempDir, Database) {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open(&dir.path().join("data")).unwrap();
    (dir, db)
}

const FAR: i64 = i64::MAX;

async fn setup(db: &Database) -> (User, ProjectId) {
    let user = db
        .create_user(&actor(), &"ci".parse().unwrap(), Role::Owner, &hash())
        .await
        .unwrap();
    let project = db
        .create_project(&actor(), &"shop".parse().unwrap())
        .await
        .unwrap()
        .id;
    (user, project)
}

fn new(user: &User, project: ProjectId, name: &str, byte: u8) -> NewApiToken {
    NewApiToken {
        user: user.id,
        project,
        name: name.parse().unwrap(),
        access: TokenAccess::Write,
        hash: [byte; 32],
        expires_at_unix_ms: FAR,
    }
}

#[tokio::test]
async fn a_token_is_found_by_its_hash_until_it_expires_or_is_deleted() {
    let (_dir, db) = database().await;
    let (user, project) = setup(&db).await;
    let mut soon = new(&user, project, "deploy", 1);
    let made = db.create_api_token(&actor(), soon.clone()).await.unwrap();
    soon.name = "short".parse().unwrap();
    soon.hash = [2; 32];
    soon.expires_at_unix_ms = made.created_at_unix_ms + 10;
    db.create_api_token(&actor(), soon).await.unwrap();

    let found = db
        .api_token_holder([1; 32], 5, true)
        .await
        .unwrap()
        .unwrap();
    let used = db.api_tokens(user.id).await.unwrap();
    let expired = db
        .api_token_holder([2; 32], made.created_at_unix_ms + 1000, false)
        .await
        .unwrap();
    let unknown = db.api_token_holder([9; 32], 5, false).await.unwrap();
    db.delete_api_token(&actor(), user.id, made.id)
        .await
        .unwrap();
    let deleted = db.api_token_holder([1; 32], 5, false).await.unwrap();

    assert_eq!(found.token.id, made.id);
    assert_eq!(found.user.id, user.id);
    assert_eq!(used[0].last_used_at_unix_ms, Some(5));
    assert!(expired.is_none());
    assert!(unknown.is_none());
    assert!(deleted.is_none());
}

#[tokio::test]
async fn names_are_unique_and_tokens_are_limited() {
    let (_dir, db) = database().await;
    let (user, project) = setup(&db).await;
    for n in 0..MAX_API_TOKENS {
        let byte = u8::try_from(n).unwrap();
        db.create_api_token(&actor(), new(&user, project, &format!("t{n}"), byte))
            .await
            .unwrap();
    }

    let again = db
        .create_api_token(&actor(), new(&user, project, "t0", 200))
        .await;
    let full = db
        .create_api_token(&actor(), new(&user, project, "extra", 201))
        .await;

    assert!(matches!(again, Err(DbError::Duplicate { .. })));
    assert!(matches!(full, Err(DbError::Full { .. })));
}

#[tokio::test]
async fn ending_every_session_deletes_the_tokens() {
    let (_dir, db) = database().await;
    let (user, project) = setup(&db).await;
    db.create_api_token(&actor(), new(&user, project, "deploy", 1))
        .await
        .unwrap();

    db.revoke_sessions(&actor(), user.id, None, 0)
        .await
        .unwrap();

    assert!(db.api_tokens(user.id).await.unwrap().is_empty());
}
