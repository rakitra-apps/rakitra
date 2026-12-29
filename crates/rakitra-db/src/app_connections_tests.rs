//! Connections between apps and the strict flag: what is stored, what is
//! refused, and that a refused change leaves neither a row nor an audit
//! event.

use rakitra_core::{
    AppId, AppName, ConnectionAddress, ConnectionName, ConnectionPort, MAX_CONNECTIONS_PER_APP,
};

use crate::{
    Actor, App, ConnectionTarget, Database, DbError, NewApp, NewTarget, Server, ServerRole,
};

struct Fixture {
    _parent: tempfile::TempDir,
    db: Database,
    server: Server,
    web: App,
    store: App,
}

fn owner() -> Actor {
    Actor::new("owner", "socket").unwrap()
}

async fn add_app(db: &Database, like: &App, server: &Server, name: &str) -> App {
    let new = NewApp {
        environment_id: like.environment_id,
        server_id: server.id,
        name: name.parse::<AppName>().unwrap(),
        memory: None,
        cpu: None,
        runtime: rakitra_core::AppRuntime::Native,
    };
    db.create_app(&owner(), &new).await.unwrap()
}

async fn fixture() -> Fixture {
    let parent = tempfile::tempdir().unwrap();
    let db = Database::open(&parent.path().join("data")).unwrap();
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
        runtime: rakitra_core::AppRuntime::Native,
    };
    let web = db.create_app(&actor, &new).await.unwrap();
    let store = add_app(&db, &web, &server, "store").await;
    Fixture {
        _parent: parent,
        db,
        server,
        web,
        store,
    }
}

fn name(text: &str) -> ConnectionName {
    text.parse().unwrap()
}

fn address(text: &str) -> ConnectionAddress {
    text.parse().unwrap()
}

async fn events(db: &Database, action: &str) -> Vec<String> {
    let audit = db.audit_events(0, 1000).await.unwrap();
    audit
        .into_iter()
        .filter(|event| event.action == action)
        .filter_map(|event| event.target)
        .collect()
}

#[tokio::test]
async fn connections_get_the_lowest_free_port_and_are_listed_by_name() {
    let f = fixture().await;
    let to_store = NewTarget::App(f.store.id);
    let to_address = NewTarget::Address(address("127.0.0.1:5432"));

    let first =
        f.db.add_connection(&owner(), f.web.id, &name("store"), to_store)
            .await
            .unwrap();
    let second =
        f.db.add_connection(&owner(), f.web.id, &name("db"), to_address)
            .await
            .unwrap();

    assert_eq!(first.port, ConnectionPort::MIN);
    assert_eq!(second.port.get(), 30_001);
    assert_eq!(
        first.target,
        ConnectionTarget::App {
            id: f.store.id,
            name: f.store.name.clone(),
        }
    );
    let network = f.db.app_network(f.web.id).await.unwrap();
    assert!(!network.strict);
    assert_eq!(network.connections, [second.clone(), first.clone()]);

    f.db.remove_connection(&owner(), f.web.id, &name("store"))
        .await
        .unwrap();
    let again =
        f.db.add_connection(&owner(), f.web.id, &name("cache"), to_store)
            .await
            .unwrap();
    assert_eq!(again.port, ConnectionPort::MIN);
    assert_eq!(events(&f.db, "app.connect").await.len(), 3);
    let removed = events(&f.db, "app.disconnect").await;
    assert_eq!(removed, [format!("web ({}) store", f.web.id)]);
}

#[tokio::test]
async fn a_name_is_unique_per_source() {
    let f = fixture().await;
    let target = NewTarget::Address(address("10.0.0.5:6379"));
    f.db.add_connection(&owner(), f.web.id, &name("cache"), target)
        .await
        .unwrap();

    let again =
        f.db.add_connection(&owner(), f.web.id, &name("cache"), target)
            .await;
    assert!(matches!(again, Err(DbError::Duplicate { .. })), "{again:?}");
    f.db.add_connection(&owner(), f.store.id, &name("cache"), target)
        .await
        .unwrap();
    assert_eq!(events(&f.db, "app.connect").await.len(), 2);
}

#[tokio::test]
async fn refuses_itself_another_server_and_unknown_apps() {
    let f = fixture().await;
    let worker =
        f.db.add_server(&owner(), &"w1".parse().unwrap(), ServerRole::Worker)
            .await
            .unwrap();
    let far = add_app(&f.db, &f.web, &worker, "far").await;
    assert_ne!(worker.id, f.server.id);

    for target in [f.web.id, far.id] {
        let refused =
            f.db.add_connection(&owner(), f.web.id, &name("x"), NewTarget::App(target))
                .await;
        assert!(
            matches!(refused, Err(DbError::Invalid { .. })),
            "{refused:?}"
        );
    }
    for (source, target) in [(f.web.id, AppId::generate()), (AppId::generate(), f.web.id)] {
        let refused =
            f.db.add_connection(&owner(), source, &name("x"), NewTarget::App(target))
                .await;
        assert!(
            matches!(refused, Err(DbError::NotFound { .. })),
            "{refused:?}"
        );
    }
    let missing = f.db.remove_connection(&owner(), f.web.id, &name("x")).await;
    assert!(matches!(missing, Err(DbError::NotFound { .. })));
    assert_eq!(events(&f.db, "app.connect").await.len(), 0);
    assert_eq!(events(&f.db, "app.disconnect").await.len(), 0);
}

#[tokio::test]
async fn an_app_has_a_bounded_number_of_connections() {
    let f = fixture().await;
    let target = NewTarget::App(f.store.id);
    for index in 0..MAX_CONNECTIONS_PER_APP {
        f.db.add_connection(&owner(), f.web.id, &name(&format!("c{index}")), target)
            .await
            .unwrap();
    }

    let over =
        f.db.add_connection(&owner(), f.web.id, &name("more"), target)
            .await;
    assert!(matches!(over, Err(DbError::Full { .. })), "{over:?}");
}

#[tokio::test]
async fn strict_is_off_until_turned_on() {
    let f = fixture().await;

    for strict in [true, true, false] {
        let network = f.db.set_strict(&owner(), f.web.id, strict).await.unwrap();
        assert_eq!(network.strict, strict);
        assert_eq!(f.db.app_network(f.web.id).await.unwrap(), network);
        assert!(!f.db.app_network(f.store.id).await.unwrap().strict);
    }
    assert_eq!(events(&f.db, "app.strict").await.len(), 3);
    let unknown = f.db.set_strict(&owner(), AppId::generate(), true).await;
    assert!(matches!(unknown, Err(DbError::NotFound { .. })));
    let unknown = f.db.app_network(AppId::generate()).await;
    assert!(matches!(unknown, Err(DbError::NotFound { .. })));
}

#[tokio::test]
async fn an_app_others_connect_to_is_not_deleted() {
    let f = fixture().await;
    f.db.add_connection(
        &owner(),
        f.web.id,
        &name("store"),
        NewTarget::App(f.store.id),
    )
    .await
    .unwrap();

    let refused = f.db.delete_app(&owner(), f.store.id).await;
    assert!(matches!(refused, Err(DbError::InUse { .. })), "{refused:?}");

    // The source takes its connections with it, and frees the target.
    f.db.delete_app(&owner(), f.web.id).await.unwrap();
    f.db.delete_app(&owner(), f.store.id).await.unwrap();
}

/// Runs `sql` past the checks of the schema, as damage on disk would.
async fn damage(db: &Database, sql: &'static str) {
    db.write(move |conn| {
        conn.execute_batch("PRAGMA ignore_check_constraints = ON")?;
        conn.execute_batch(sql)?;
        conn.execute_batch("PRAGMA ignore_check_constraints = OFF")?;
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_damaged_connection_is_corrupt_not_guessed() {
    for sql in [
        "UPDATE connections SET port = 0",
        "UPDATE connections SET port = 70000",
        "UPDATE connections SET name = 'NOT A NAME'",
        "UPDATE connections SET target_address = 'nowhere'",
    ] {
        let f = fixture().await;
        let target = NewTarget::Address(address("10.0.0.5:6379"));
        f.db.add_connection(&owner(), f.web.id, &name("cache"), target)
            .await
            .unwrap();
        damage(&f.db, sql).await;

        for read in [
            f.db.app_network(f.web.id).await.map(drop),
            f.db.server_network(f.server.id).await.map(drop),
        ] {
            assert!(
                matches!(read, Err(DbError::Corrupt { .. })),
                "{sql}: {read:?}"
            );
        }
    }
}

#[tokio::test]
async fn a_missing_table_fails_every_use_and_writes_nothing() {
    for sql in [
        "DROP TABLE connections",
        "DROP TABLE instances",
        "DROP TABLE audit_log",
    ] {
        let f = fixture().await;
        let target = NewTarget::App(f.store.id);
        f.db.add_connection(&owner(), f.web.id, &name("store"), target)
            .await
            .unwrap();
        damage(&f.db, sql).await;

        let added =
            f.db.add_connection(&owner(), f.web.id, &name("more"), target)
                .await;
        let removed =
            f.db.remove_connection(&owner(), f.web.id, &name("store"))
                .await;
        let strict = f.db.set_strict(&owner(), f.web.id, true).await;
        let listed = f.db.server_network(f.server.id).await;

        match sql {
            // Only the server's view asks for the instances.
            "DROP TABLE instances" => assert!(listed.is_err(), "{sql}"),
            // Nothing is changed without its audit event.
            "DROP TABLE audit_log" => {
                assert!(added.is_err() && removed.is_err() && strict.is_err());
                let network = f.db.app_network(f.web.id).await.unwrap();
                assert!(!network.strict);
                assert_eq!(network.connections.len(), 1);
            }
            _ => assert!(
                added.is_err() && removed.is_err() && strict.is_err() && listed.is_err(),
                "{sql}"
            ),
        }
    }
}
