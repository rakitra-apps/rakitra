//! Managed databases: migration 0035 and the repository (ADR 0062).

use rakitra_core::{
    DatabaseEngine, DatabaseId, DatabaseName, DatabaseRuntime, EnvVarName, EnvironmentId,
    MemorySize, ServerId,
};
use secrecy::ExposeSecret;
use std::sync::Arc;

use crate::certificates_tests::{Fixture, events, fixture, owner, ring, tamper};
use crate::{DbError, ManagedDatabase, NewDatabase};

/// The fixture's environment and server.
async fn place(f: &Fixture) -> (EnvironmentId, ServerId) {
    let app = f.db.app(f.app).await.unwrap().unwrap();
    (app.environment_id, app.server_id)
}

async fn new(f: &Fixture, name: &str, engine: DatabaseEngine) -> NewDatabase {
    let (environment_id, server_id) = place(f).await;
    NewDatabase {
        environment_id,
        server_id,
        name: name.parse().unwrap(),
        engine,
        runtime: DatabaseRuntime::Container,
        memory: MemorySize::try_from(256 * 1024 * 1024_u64).unwrap(),
    }
}

async fn create(f: &Fixture, name: &str, engine: DatabaseEngine) -> ManagedDatabase {
    let new = new(f, name, engine).await;
    f.db.create_database(&owner(), &ring(&[1]), &new)
        .await
        .unwrap()
}

async fn attach(f: &Fixture, database: &ManagedDatabase, env_name: &str) -> Result<(), DbError> {
    let env_name: EnvVarName = env_name.parse().unwrap();
    f.db.attach_database(
        &owner(),
        Arc::new(ring(&[1])),
        database.id,
        f.app,
        &env_name,
    )
    .await
}

#[tokio::test]
async fn a_new_database_gets_its_own_port_and_password_and_is_not_ready() {
    let f = fixture().await;

    let first = create(&f, "shop", DatabaseEngine::Postgres).await;
    let second = create(&f, "cache", DatabaseEngine::Valkey).await;
    let one = f.db.database_password(&ring(&[1]), first.id).await.unwrap();
    let other =
        f.db.database_password(&ring(&[1]), second.id)
            .await
            .unwrap();

    assert_eq!(first.loopback_port(), 31000);
    assert_eq!(second.loopback_port(), 31001);
    assert!(!first.ready);
    assert_ne!(one.expose_secret(), other.expose_secret());
    assert_eq!(f.db.managed_databases().await.unwrap().len(), 2);
}

#[tokio::test]
async fn a_name_is_used_once_and_only_postgresql_runs_natively() {
    let f = fixture().await;
    create(&f, "shop", DatabaseEngine::Postgres).await;
    let again = new(&f, "shop", DatabaseEngine::Valkey).await;
    let mut native = new(&f, "cache", DatabaseEngine::Valkey).await;
    native.runtime = DatabaseRuntime::Native;

    let again = f.db.create_database(&owner(), &ring(&[1]), &again).await;
    let native = f.db.create_database(&owner(), &ring(&[1]), &native).await;

    assert!(matches!(again, Err(DbError::Duplicate { .. })));
    assert!(matches!(native, Err(DbError::Invalid { .. })));
}

#[tokio::test]
async fn attaching_writes_a_sealed_url_and_detaching_removes_it() {
    let f = fixture().await;
    let database = create(&f, "shop", DatabaseEngine::Postgres).await;
    f.db.set_database_ready(&owner(), database.id, None)
        .await
        .unwrap();
    let name: EnvVarName = "DATABASE_URL".parse().unwrap();

    attach(&f, &database, "DATABASE_URL").await.unwrap();
    let url = f.db.env_var(&ring(&[1]), f.app, &name).await.unwrap();
    let attached = f.db.database_apps(database.id).await.unwrap();
    let kept = f.db.delete_database(&owner(), database.id).await;
    f.db.detach_database(&owner(), database.id, f.app)
        .await
        .unwrap();
    let gone = f.db.env_var(&ring(&[1]), f.app, &name).await;
    f.db.delete_database(&owner(), database.id).await.unwrap();

    let password = url
        .expose_secret()
        .strip_prefix("postgresql://rakitra:")
        .unwrap();
    assert!(password.contains("@127.0.0.1:"));
    assert_eq!(attached[0].app_id, f.app);
    assert!(matches!(kept, Err(DbError::InUse { .. })));
    assert!(matches!(gone, Err(DbError::NotFound { .. })));
    let secret = password.split('@').next().unwrap();
    for event in events(&f.db).await {
        assert!(!format!("{event:?}").contains(secret));
    }
}

#[tokio::test]
async fn attaching_is_refused_before_ready_twice_and_over_an_env_var() {
    let f = fixture().await;
    let database = create(&f, "shop", DatabaseEngine::Postgres).await;

    let early = attach(&f, &database, "DATABASE_URL").await;
    f.db.set_database_ready(&owner(), database.id, None)
        .await
        .unwrap();
    attach(&f, &database, "DATABASE_URL").await.unwrap();
    let twice = attach(&f, &database, "OTHER_URL").await;
    let other = create(&f, "cache", DatabaseEngine::Valkey).await;
    f.db.set_database_ready(&owner(), other.id, None)
        .await
        .unwrap();
    let taken = attach(&f, &other, "DATABASE_URL").await;

    assert!(matches!(early, Err(DbError::Invalid { .. })));
    assert!(matches!(twice, Err(DbError::Duplicate { .. })));
    assert!(matches!(taken, Err(DbError::Duplicate { .. })));
    // The refused attachment left nothing behind.
    assert_eq!(f.db.database_apps(other.id).await.unwrap(), Vec::new());
}

#[tokio::test]
async fn passwords_move_to_the_active_key() {
    let f = fixture().await;
    let database = create(&f, "shop", DatabaseEngine::Mariadb).await;
    let before =
        f.db.database_password(&ring(&[1]), database.id)
            .await
            .unwrap();

    f.db.rekey_databases(&ring(&[1, 2])).await.unwrap();
    let after =
        f.db.database_password(&ring(&[1, 2]), database.id)
            .await
            .unwrap();
    let counts = f.db.database_key_counts().await.unwrap();

    assert_eq!(before.expose_secret(), after.expose_secret());
    assert_eq!(counts.len(), 1);
    assert_eq!(counts[0].0.get(), 2);
}

#[test]
fn names_leave_room_for_the_identity() {
    assert!("a".repeat(26).parse::<DatabaseName>().is_ok());
    assert!("a".repeat(27).parse::<DatabaseName>().is_err());
}

#[tokio::test]
async fn a_database_or_attachment_row_changed_outside_rakitra_is_reported() {
    for (set, what) in [
        ("id = 'x'", "database id"),
        ("environment_id = 'x'", "database environment id"),
        ("server_id = 'x'", "database server id"),
        ("name = 'Shop'", "database name"),
        ("engine = 'oracle'", "database engine"),
        ("runtime = 'jail'", "database runtime"),
        ("port = 1", "database"),
        ("image = ''", "database image"),
        ("memory_bytes = -1", "database"),
    ] {
        let f = fixture().await;
        create(&f, "shop", DatabaseEngine::Postgres).await;
        tamper(&f.db, &format!("UPDATE databases SET {set}")).await;

        assert_eq!(corrupt(f.db.managed_databases().await), what, "{set}");
    }
    let f = fixture().await;
    let database = create(&f, "shop", DatabaseEngine::Postgres).await;
    f.db.set_database_ready(&owner(), database.id, None)
        .await
        .unwrap();
    attach(&f, &database, "DATABASE_URL").await.unwrap();
    for (set, what) in [
        ("env_name = '1'", "database env var name"),
        ("app_id = 'x'", "database app id"),
    ] {
        tamper(&f.db, &format!("UPDATE database_apps SET {set}")).await;

        assert_eq!(
            corrupt(f.db.database_apps(database.id).await),
            what,
            "{set}"
        );
    }
    tamper(&f.db, "UPDATE databases SET key_id = 7").await;

    let password = f.db.database_password(&ring(&[1]), database.id).await;

    assert_eq!(corrupt(password), "database password");
}

#[tokio::test]
async fn an_unknown_database_or_attachment_is_refused_and_a_native_one_named() {
    let f = fixture().await;
    let unknown = DatabaseId::generate();
    let mut native = new(&f, "ledger", DatabaseEngine::Postgres).await;
    native.runtime = DatabaseRuntime::Native;
    let native =
        f.db.create_database(&owner(), &ring(&[1]), &native)
            .await
            .unwrap();
    f.db.set_database_ready(&owner(), native.id, None)
        .await
        .unwrap();

    let password = f.db.database_password(&ring(&[1]), unknown).await;
    let ready = f.db.set_database_ready(&owner(), unknown, None).await;
    let detached = f.db.detach_database(&owner(), native.id, f.app).await;
    attach(&f, &native, "LEDGER_URL").await.unwrap();
    let name: EnvVarName = "LEDGER_URL".parse().unwrap();
    let url = f.db.env_var(&ring(&[1]), f.app, &name).await.unwrap();

    assert_eq!(native.loopback_port(), 5432);
    assert_eq!(native.inner_name(), "rakitra_ledger");
    assert!(
        url.expose_secret()
            .starts_with("postgresql://rakitra_ledger:")
    );
    assert!(matches!(password, Err(DbError::NotFound { .. })));
    assert!(matches!(ready, Err(DbError::NotFound { .. })));
    assert!(matches!(detached, Err(DbError::NotFound { .. })));
}

#[tokio::test]
async fn every_engine_gives_the_url_of_its_protocol() {
    for (engine, scheme) in [
        (DatabaseEngine::Mariadb, "mysql://"),
        (DatabaseEngine::Valkey, "redis://:"),
        (DatabaseEngine::Mongodb, "mongodb://"),
    ] {
        let f = fixture().await;
        let database = create(&f, "shop", engine).await;
        f.db.set_database_ready(&owner(), database.id, None)
            .await
            .unwrap();
        attach(&f, &database, "DB_URL").await.unwrap();
        let name: EnvVarName = "DB_URL".parse().unwrap();

        let url = f.db.env_var(&ring(&[1]), f.app, &name).await.unwrap();

        assert!(url.expose_secret().starts_with(scheme), "{engine:?}");
    }
}

fn corrupt<T: std::fmt::Debug>(result: Result<T, DbError>) -> &'static str {
    match result {
        Err(DbError::Corrupt { what }) => what,
        other => panic!("not reported as corrupt: {other:?}"),
    }
}
