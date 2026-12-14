//! Each app's Git source: set, replaced, read, deleted, gone with its app,
//! needed to queue a `git` deployment, and held to the schema's rules.

use std::path::PathBuf;

use rakitra_core::{AppId, GitBranch, GitUrl};

use crate::{Actor, App, Database, DbError, DeploymentKind, NewApp, ServerRole};

struct Fixture {
    _parent: tempfile::TempDir,
    db: Database,
    app: App,
}

fn owner() -> Actor {
    Actor::new("owner", "socket").unwrap()
}

fn url(text: &str) -> GitUrl {
    text.parse().unwrap()
}

fn branch(text: &str) -> GitBranch {
    text.parse().unwrap()
}

async fn fixture() -> Fixture {
    let parent = tempfile::tempdir().unwrap();
    let dir: PathBuf = parent.path().join("data");
    let db = Database::open(&dir).unwrap();
    let actor = owner();
    let server = db
        .add_server(&actor, &"main".parse().unwrap(), ServerRole::Main)
        .await
        .unwrap();
    let project = db
        .create_project(&actor, &"shop".parse().unwrap())
        .await
        .unwrap();
    let environment = db
        .create_environment(&actor, project.id, &"production".parse().unwrap())
        .await
        .unwrap();
    let new = NewApp {
        environment_id: environment.id,
        server_id: server.id,
        name: "web".parse().unwrap(),
        memory: None,
        cpu: None,
    };
    let app = db.create_app(&actor, &new).await.unwrap();
    Fixture {
        _parent: parent,
        db,
        app,
    }
}

async fn actions(db: &Database) -> Vec<(String, Option<String>)> {
    let events = db.audit_events(0, 1000).await.unwrap();
    events
        .into_iter()
        .map(|event| (event.action, event.target))
        .collect()
}

/// Runs `sql` on the writer as it is, constraints on.
async fn raw(db: &Database, sql: String) -> Result<(), DbError> {
    db.write(move |conn| {
        conn.execute_batch(&sql)?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn an_app_has_no_git_source_until_one_is_set() {
    let f = fixture().await;
    assert_eq!(f.db.git_source(f.app.id).await.unwrap(), None);

    let set =
        f.db.set_git_source(
            &owner(),
            f.app.id,
            &url("https://git.example.com/shop/web.git"),
            &branch("main"),
        )
        .await
        .unwrap();

    assert_eq!(set.app_id, f.app.id);
    assert_eq!(set.url.as_str(), "https://git.example.com/shop/web.git");
    assert_eq!(set.branch.as_str(), "main");
    assert_eq!(set.created_at_unix_ms, set.updated_at_unix_ms);
    assert_eq!(f.db.git_source(f.app.id).await.unwrap(), Some(set));
    let target = format!("web ({})", f.app.id);
    assert!(
        actions(&f.db)
            .await
            .contains(&("git_source.set".to_owned(), Some(target)))
    );
}

#[tokio::test]
async fn setting_again_replaces_the_source_and_keeps_when_it_was_first_set() {
    let f = fixture().await;
    f.db.set_git_source(
        &owner(),
        f.app.id,
        &url("https://a.example/x"),
        &branch("main"),
    )
    .await
    .unwrap();
    // As if it were set long ago, so the change shows in milliseconds.
    raw(
        &f.db,
        "UPDATE git_sources SET created_at = 1, updated_at = 1".to_owned(),
    )
    .await
    .unwrap();

    let second =
        f.db.set_git_source(
            &owner(),
            f.app.id,
            &url("https://b.example/y"),
            &branch("release/v2"),
        )
        .await
        .unwrap();

    assert_eq!(second.created_at_unix_ms, 1);
    assert!(second.updated_at_unix_ms > 1);
    let stored = f.db.git_source(f.app.id).await.unwrap().unwrap();
    assert_eq!(stored, second);
    assert_eq!(stored.url.as_str(), "https://b.example/y");
    assert_eq!(stored.branch.as_str(), "release/v2");
}

#[tokio::test]
async fn deleting_removes_the_source_and_is_audited() {
    let f = fixture().await;
    f.db.set_git_source(
        &owner(),
        f.app.id,
        &url("https://a.example/x"),
        &branch("main"),
    )
    .await
    .unwrap();

    f.db.delete_git_source(&owner(), f.app.id).await.unwrap();

    assert_eq!(f.db.git_source(f.app.id).await.unwrap(), None);
    let target = format!("web ({})", f.app.id);
    assert!(
        actions(&f.db)
            .await
            .contains(&("git_source.delete".to_owned(), Some(target)))
    );
    let again = f.db.delete_git_source(&owner(), f.app.id).await;
    assert!(matches!(
        again,
        Err(DbError::NotFound { what: "git source" })
    ));
}

#[tokio::test]
async fn an_unknown_app_has_no_source_to_set_read_or_delete() {
    let f = fixture().await;
    let unknown = AppId::generate();
    let before = actions(&f.db).await;

    let set =
        f.db.set_git_source(
            &owner(),
            unknown,
            &url("https://a.example/x"),
            &branch("main"),
        )
        .await;
    let read = f.db.git_source(unknown).await;
    let deleted = f.db.delete_git_source(&owner(), unknown).await;

    assert!(matches!(set, Err(DbError::NotFound { what: "app" })));
    assert!(matches!(read, Err(DbError::NotFound { what: "app" })));
    assert!(matches!(deleted, Err(DbError::NotFound { what: "app" })));
    assert_eq!(actions(&f.db).await, before);
}

#[tokio::test]
async fn a_git_deployment_needs_a_git_source() {
    let f = fixture().await;
    let before = actions(&f.db).await;

    let refused =
        f.db.queue_deployment(&owner(), f.app.id, DeploymentKind::Git, None)
            .await;

    assert!(matches!(
        refused,
        Err(DbError::NotFound { what: "git source" })
    ));
    assert!(
        f.db.deployments(f.app.id, None, 10)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(actions(&f.db).await, before);

    f.db.set_git_source(
        &owner(),
        f.app.id,
        &url("https://a.example/x"),
        &branch("main"),
    )
    .await
    .unwrap();
    let queued =
        f.db.queue_deployment(&owner(), f.app.id, DeploymentKind::Git, None)
            .await
            .unwrap();
    assert_eq!(queued.kind, DeploymentKind::Git);

    // Other kinds never needed one.
    f.db.delete_git_source(&owner(), f.app.id).await.unwrap();
    f.db.queue_deployment(&owner(), f.app.id, DeploymentKind::Upload, None)
        .await
        .unwrap();
}

#[tokio::test]
async fn the_source_goes_with_its_app() {
    let f = fixture().await;
    f.db.set_git_source(
        &owner(),
        f.app.id,
        &url("https://a.example/x"),
        &branch("main"),
    )
    .await
    .unwrap();

    f.db.delete_app(&owner(), f.app.id).await.unwrap();

    let left: i64 =
        f.db.read(|conn| Ok(conn.query_row("SELECT count(*) FROM git_sources", [], |r| r.get(0))?))
            .await
            .unwrap();
    assert_eq!(left, 0);
}

#[tokio::test]
async fn an_app_with_a_source_cannot_be_dropped_behind_its_back() {
    let f = fixture().await;
    f.db.set_git_source(
        &owner(),
        f.app.id,
        &url("https://a.example/x"),
        &branch("main"),
    )
    .await
    .unwrap();

    let dropped = raw(&f.db, format!("DELETE FROM apps WHERE id = '{}'", f.app.id)).await;

    assert!(dropped.is_err());
}

#[tokio::test]
async fn the_schema_keeps_what_a_row_can_hold_near_the_rules() {
    let f = fixture().await;
    let app = f.app.id;
    let long_url = format!("https://a.example/{}", "x".repeat(495));
    let longest_url = format!("https://a.example/{}", "x".repeat(494));
    let long_branch = "b".repeat(256);
    let longest_branch = "b".repeat(255);
    let refused = [
        ("http://a.example/x".to_owned(), "main".to_owned()),
        ("https://a.example".to_owned(), "main".to_owned()),
        ("https://a.e/".to_owned(), "main".to_owned()),
        ("ssh://a.example/x".to_owned(), "main".to_owned()),
        ("https://ä.example/x".to_owned(), "main".to_owned()),
        (long_url, "main".to_owned()),
        ("https://a.example/x".to_owned(), String::new()),
        ("https://a.example/x".to_owned(), "mäin".to_owned()),
        ("https://a.example/x".to_owned(), long_branch),
    ];
    for (url, branch) in refused {
        let insert = format!("INSERT INTO git_sources VALUES ('{app}', '{url}', '{branch}', 1, 1)");
        assert!(raw(&f.db, insert).await.is_err(), "{url} {branch}");
    }
    for (url, branch) in [
        ("https://a.b/c".to_owned(), "m".to_owned()),
        (longest_url, longest_branch),
    ] {
        raw(&f.db, "DELETE FROM git_sources".to_owned())
            .await
            .unwrap();
        let insert = format!("INSERT INTO git_sources VALUES ('{app}', '{url}', '{branch}', 1, 1)");
        raw(&f.db, insert).await.unwrap();
    }
}

#[tokio::test]
async fn a_row_changed_outside_rakitra_is_reported_corrupt() {
    let f = fixture().await;
    let app = f.app.id;
    let cases = [
        ("https://localhost/x", "main", "git source url"),
        ("https://a.example/x", "-main", "git source branch"),
    ];
    for (url, branch, what) in cases {
        raw(&f.db, "DELETE FROM git_sources".to_owned())
            .await
            .unwrap();
        let insert = format!("INSERT INTO git_sources VALUES ('{app}', '{url}', '{branch}', 1, 1)");
        raw(&f.db, insert).await.unwrap();

        let read = f.db.git_source(app).await;

        assert!(
            matches!(read, Err(DbError::Corrupt { what: found }) if found == what),
            "{read:?}"
        );
    }
}
