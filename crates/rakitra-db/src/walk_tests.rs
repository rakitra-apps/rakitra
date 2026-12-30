//! Walks over the repository's operations (databases and backups, accounts,
//! deploys): every change refused at each table it writes fails as a whole
//! and leaves what was there, and every read with a table gone or a value
//! unreadable fails or answers as before.

use std::collections::BTreeMap;
use std::sync::Arc;

use rakitra_auth::{PasswordHash, RecoveryHash, SessionToken, TotpSecret, generate_recovery_codes};
use rakitra_core::{
    ApiTokenId, AppId, BackupId, DatabaseEngine, DatabaseId, DatabaseRuntime, DeploymentId,
    MemorySize, ProjectId, ReleaseId, SessionId, UserId,
};
use rakitra_crypto::KeyId;
use secrecy::SecretString;

use crate::certificates_tests::{Fixture, fixture, owner, raw, ring, tamper};
use crate::{
    Actor, BackupSchedule, BackupSubject, BackupTarget, Database, DbError, DeploymentFailure,
    DeploymentKind, DeploymentState, GrantRole, KEPT_RELEASES, NewApiToken, NewDatabase,
    NewSession, Reauthentication, Role, Scope, SessionTime, SignInProof, StartCommand,
    StartProgram, TokenAccess,
};

/// A fixture in which every change below has something to change.
struct World {
    f: Fixture,
    shop: DatabaseId,
    spare: DatabaseId,
    stored: BackupId,
    running: BackupId,
}

fn storage() -> BackupTarget {
    BackupTarget {
        endpoint: "https://s3.example.com".parse().unwrap(),
        region: "auto".parse().unwrap(),
        bucket: "backups".parse().unwrap(),
        prefix: "rakitra".parse().unwrap(),
        access_key: "AKIAEXAMPLE".parse().unwrap(),
    }
}

async fn new_database(f: &Fixture, name: &str) -> NewDatabase {
    let app = f.db.app(f.app).await.unwrap().unwrap();
    NewDatabase {
        environment_id: app.environment_id,
        server_id: app.server_id,
        name: name.parse().unwrap(),
        engine: DatabaseEngine::Postgres,
        runtime: DatabaseRuntime::Container,
        memory: MemorySize::try_from(256 * 1024 * 1024_u64).unwrap(),
    }
}

/// `shop` is attached, scheduled and has a stored backup; `spare` is being
/// restored from it; Rakitra's own backup is running.
async fn world() -> World {
    let f = fixture().await;
    let (db, actor, keys) = (&f.db, owner(), ring(&[1]));
    db.set_backup_target(&actor, &keys, &storage(), &SecretString::from("s3-secret"))
        .await
        .unwrap();
    let mut made = Vec::new();
    for name in ["shop", "spare"] {
        let new = new_database(&f, name).await;
        let database = db.create_database(&actor, &keys, &new).await.unwrap();
        db.set_database_ready(&actor, database.id, None)
            .await
            .unwrap();
        made.push(database.id);
    }
    let (shop, spare) = (made[0], made[1]);
    db.attach_database(
        &actor,
        Arc::new(ring(&[1])),
        shop,
        f.app,
        &"DATABASE_URL".parse().unwrap(),
    )
    .await
    .unwrap();
    let schedule = BackupSchedule {
        interval_hours: 24,
        keep: 1,
    };
    db.set_backup_schedule(&actor, BackupSubject::Database(shop), Some(schedule))
        .await
        .unwrap();
    let stored = db
        .start_backup(&actor, BackupSubject::Database(shop))
        .await
        .unwrap()
        .id;
    db.finish_backup(&actor, stored, Ok(42)).await.unwrap();
    db.start_restore(&actor, spare, stored).await.unwrap();
    let running = db
        .start_backup(&actor, BackupSubject::Rakitra)
        .await
        .unwrap()
        .id;
    World {
        f,
        shop,
        spare,
        stored,
        running,
    }
}

const CHANGES: usize = 20;

async fn change(w: &World, which: usize) -> Result<(), DbError> {
    let (db, actor) = (&w.f.db, owner());
    let shop = BackupSubject::Database(w.shop);
    let schedule = BackupSchedule {
        interval_hours: 12,
        keep: 2,
    };
    let secret = SecretString::from("another");
    match which {
        0 => {
            db.set_backup_target(&actor, &ring(&[1]), &storage(), &secret)
                .await
        }
        1 => db.remove_backup_target(&actor).await,
        2 => db.rekey_backup_target(&ring(&[1, 2])).await.map(drop),
        3 => db.set_backup_schedule(&actor, shop, Some(schedule)).await,
        4 => db.set_backup_schedule(&actor, shop, None).await,
        5 => db.start_backup(&actor, shop).await.map(drop),
        6 => db.finish_backup(&actor, w.running, Ok(1)).await,
        7 => {
            db.finish_backup(&actor, w.running, Err("no room".to_owned()))
                .await
        }
        8 => db.fail_running_backups().await.map(drop),
        9 => db.start_restore(&actor, w.shop, w.stored).await.map(drop),
        10 => db.finish_restore(&actor, w.spare, Ok(())).await,
        11 => {
            db.finish_restore(&actor, w.spare, Err("no room".to_owned()))
                .await
        }
        12 => db.fail_running_restores().await.map(drop),
        13 => db.delete_backup_record(&actor, w.stored).await,
        14 => {
            let new = new_database(&w.f, "more").await;
            db.create_database(&actor, &ring(&[1]), &new)
                .await
                .map(drop)
        }
        15 => db.set_database_ready(&actor, w.spare, None).await,
        16 => {
            let name = "OTHER_URL".parse().unwrap();
            db.attach_database(&actor, Arc::new(ring(&[1])), w.spare, w.f.app, &name)
                .await
        }
        17 => db.detach_database(&actor, w.shop, w.f.app).await,
        18 => db.delete_database(&actor, w.spare).await,
        _ => db.rekey_databases(&ring(&[1, 2])).await.map(drop),
    }
}

/// The rows of every table, sorted.
async fn contents(db: &Database) -> BTreeMap<String, Vec<String>> {
    db.write(|conn| {
        let mut tables = conn.prepare(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'",
        )?;
        let names = tables
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        let mut all = BTreeMap::new();
        for name in names {
            let mut statement = conn.prepare(&format!("SELECT * FROM \"{name}\""))?;
            let columns = statement.column_count();
            let mut rows = statement
                .query_map([], |row| {
                    (0..columns)
                        .map(|at| row.get::<_, rusqlite::types::Value>(at))
                        .collect::<Result<Vec<_>, _>>()
                        .map(|values| format!("{values:?}"))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            rows.sort();
            all.insert(name, rows);
        }
        Ok(all)
    })
    .await
    .unwrap()
}

/// Refuses each of `count` changes at each table it writes, one at a time.
async fn refused_changes<W>(
    count: usize,
    make: impl AsyncFn(usize) -> W,
    change: impl AsyncFn(&W, usize) -> Result<(), DbError>,
    database: impl Fn(&W) -> &Database,
) {
    for which in 0..count {
        let w = make(which).await;
        let before = contents(database(&w)).await;
        change(&w, which).await.unwrap();
        let after = contents(database(&w)).await;
        let written: Vec<&String> = after
            .iter()
            .filter(|(name, rows)| before.get(*name) != Some(*rows))
            .map(|(name, _)| name)
            .collect();
        assert!(!written.is_empty(), "change {which} wrote nothing");

        for table in written {
            for event in ["INSERT", "UPDATE", "DELETE"] {
                let w = make(which).await;
                let refusal = format!(
                    "CREATE TEMP TRIGGER refuse BEFORE {event} ON main.{table} \
                     BEGIN SELECT RAISE(ABORT, 'refused'); END"
                );
                tamper(database(&w), &refusal).await;
                let before = contents(database(&w)).await;

                if change(&w, which).await.is_err() {
                    let after = contents(database(&w)).await;
                    assert_eq!(after, before, "change {which}, {event} on {table}");
                }
            }
        }
    }
}

/// Damages every table and every column, one at a time, and reads.
async fn damaged_reads<W>(
    make: impl AsyncFn() -> W,
    answers: impl AsyncFn(&W) -> Vec<Result<String, DbError>>,
    database: impl Fn(&W) -> &Database,
) {
    let w = make().await;
    let filled: Vec<(String, Vec<String>)> = columns(database(&w)).await;
    for (table, names) in filled {
        let w = make().await;
        let whole: Vec<String> = answers(&w).await.into_iter().map(Result::unwrap).collect();
        tamper(database(&w), &format!("DROP TABLE \"{table}\"")).await;
        for (at, answer) in answers(&w).await.into_iter().enumerate() {
            if let Ok(answer) = answer {
                assert_eq!(answer, whole[at], "read {at} without {table}");
            }
        }

        for name in names {
            let w = make().await;
            let damage = format!("UPDATE OR IGNORE \"{table}\" SET \"{name}\" = x'00'");
            // A STRICT column refuses the blob: it cannot be damaged so.
            let loose = format!(
                "PRAGMA foreign_keys = OFF; PRAGMA ignore_check_constraints = ON; {damage}"
            );
            if raw(database(&w), loose).await.is_err() {
                continue;
            }
            // An error or an answer: never a panic.
            answers(&w).await;
        }
    }
}

/// The tables that hold a row, with their columns.
async fn columns(db: &Database) -> Vec<(String, Vec<String>)> {
    let filled: Vec<String> = contents(db)
        .await
        .into_iter()
        .filter(|(_, rows)| !rows.is_empty())
        .map(|(name, _)| name)
        .collect();
    db.write(move |conn| {
        let mut all = Vec::new();
        for table in filled {
            let statement = conn.prepare(&format!("SELECT * FROM \"{table}\""))?;
            let names = statement.column_names().map(str::to_owned).collect();
            all.push((table, names));
        }
        Ok(all)
    })
    .await
    .unwrap()
}

/// What every read answers, as text.
async fn answers(w: &World) -> Vec<Result<String, DbError>> {
    let (db, keys) = (&w.f.db, ring(&[1]));
    let shop = BackupSubject::Database(w.shop);
    macro_rules! read {
        ($($answer:expr),* $(,)?) => {
            vec![$($answer.await.map(|found| format!("{found:?}"))),*]
        };
    }
    read![
        db.backup_target(),
        db.backup_secret(&keys),
        db.backup_target_key_counts(),
        db.backup_target_keys_that_fail(&keys),
        db.backup_schedule(shop),
        db.due_backups(i64::MAX),
        db.restore_of(w.spare),
        db.backup_record(w.stored),
        db.backup_records(),
        db.backups_of(shop),
        db.expired_backups(shop, 0),
        db.managed_database(w.shop),
        db.managed_databases(),
        db.database_password(&keys, w.shop),
        db.database_apps(w.shop),
        db.database_key_counts(),
        db.database_keys_that_fail(&keys),
    ]
}

#[tokio::test]
async fn a_refused_change_to_databases_or_backups_changes_nothing() {
    refused_changes(CHANGES, async |_| world().await, change, |w| &w.f.db).await;
}

#[tokio::test]
async fn a_damaged_database_or_backup_row_is_an_error_not_a_panic() {
    damaged_reads(world, answers, |w| &w.f.db).await;
}

/// An owner and a member with a second factor, a session, a token and a
/// grant each.
struct People {
    f: Fixture,
    eve: UserId,
    bob: UserId,
    session: SessionId,
    token: ApiTokenId,
    project: ProjectId,
}

fn now() -> i64 {
    crate::database::now_unix_ms()
}

fn new_session() -> NewSession {
    NewSession {
        token: SessionToken::generate().unwrap().hash(),
        at_unix_ms: now(),
        expires_at_unix_ms: now().saturating_add(3_600_000),
        idle_timeout_ms: 1_800_000,
        sudo_until_unix_ms: None,
        user_agent: None,
    }
}

fn hashes() -> [RecoveryHash; 10] {
    let codes = generate_recovery_codes().unwrap();
    std::array::from_fn(|at| codes[at].1.clone())
}

fn secret() -> TotpSecret {
    TotpSecret::from_bytes(b"12345678901234567890").unwrap()
}

async fn people() -> People {
    let f = fixture().await;
    let (db, actor, keys) = (&f.db, owner(), ring(&[1]));
    let password = PasswordHash::dummy();
    let mut made = Vec::new();
    for (name, role) in [
        ("ops", Role::Owner),
        ("eve", Role::Member),
        ("bob", Role::Member),
    ] {
        let name = name.parse().unwrap();
        made.push(
            db.create_user(&actor, &name, role, &password)
                .await
                .unwrap()
                .id,
        );
    }
    let (eve, bob) = (made[1], made[2]);
    db.set_totp(&actor, &keys, eve, &secret(), Some(1), None)
        .await
        .unwrap();
    db.set_recovery_codes(&actor, eve, &hashes(), None)
        .await
        .unwrap();
    let totp = db.totp(&keys, eve).await.unwrap().unwrap();
    let proof = SignInProof::TotpStep {
        serial: totp.serial(),
        step: 2,
    };
    let session = db
        .sign_in_with(&actor, eve, &password, proof, new_session())
        .await
        .unwrap()
        .unwrap()
        .id;
    let app = db.app(f.app).await.unwrap().unwrap();
    let environment = db.environment(app.environment_id).await.unwrap().unwrap();
    let project = environment.project_id;
    db.set_grant(&actor, eve, Scope::Project(project), GrantRole::Admin)
        .await
        .unwrap();
    let token = db
        .create_api_token(&actor, new_token(eve, project, "ci", 7))
        .await
        .unwrap()
        .id;
    People {
        f,
        eve,
        bob,
        session,
        token,
        project,
    }
}

fn new_token(user: UserId, project: ProjectId, name: &str, byte: u8) -> NewApiToken {
    NewApiToken {
        user,
        project,
        name: name.parse().unwrap(),
        access: TokenAccess::Write,
        hash: [byte; 32],
        expires_at_unix_ms: i64::MAX,
    }
}

const ACCOUNT_CHANGES: usize = 15;

async fn account_change(w: &People, which: usize) -> Result<(), DbError> {
    let (db, actor, keys) = (&w.f.db, owner(), ring(&[1]));
    let password = PasswordHash::dummy();
    let scope = Scope::Project(w.project);
    match which {
        0 => {
            let name = "ani".parse().unwrap();
            db.create_user(&actor, &name, Role::Member, &password)
                .await
                .map(drop)
        }
        1 => db.delete_user(&actor, w.eve).await,
        2 => db.set_password(&actor, w.eve, &password, None).await,
        3 => {
            db.set_totp(&actor, &keys, w.bob, &secret(), None, None)
                .await
        }
        4 => db.remove_totp(&actor, w.eve, None).await,
        5 => db.reset_second_factor(&actor, w.eve).await,
        6 => db.set_recovery_codes(&actor, w.eve, &hashes(), None).await,
        7 => {
            let codes = db.recovery_codes(w.eve).await?;
            db.use_recovery_code(&actor, w.eve, codes[0].slot, &codes[0].hash)
                .await
                .map(drop)
        }
        8 => db.rekey_totp(&ring(&[1, 2])).await.map(drop),
        9 => {
            let codes = db.recovery_codes(w.eve).await?;
            let proof = SignInProof::Recovery {
                slot: codes[0].slot,
                hash: *codes[0].hash.as_bytes(),
            };
            db.sign_in_with(&actor, w.eve, &password, proof, new_session())
                .await
                .map(drop)
        }
        10 => {
            let codes = db.recovery_codes(w.eve).await?;
            let proof = SignInProof::Recovery {
                slot: codes[0].slot,
                hash: *codes[0].hash.as_bytes(),
            };
            let to = Reauthentication {
                user: w.eve,
                session: w.session,
                time: SessionTime {
                    now_unix_ms: now(),
                    idle_timeout_ms: 1_800_000,
                },
                sudo_until_unix_ms: now().saturating_add(60_000),
                token: SessionToken::generate().unwrap().hash(),
            };
            db.reauth_with(&actor, &password, proof, to).await.map(drop)
        }
        11 => db.set_grant(&actor, w.bob, scope, GrantRole::Viewer).await,
        12 => db.remove_grant(&actor, w.eve, scope).await,
        13 => db
            .create_api_token(&actor, new_token(w.eve, w.project, "cd", 8))
            .await
            .map(drop),
        _ => db.delete_api_token(&actor, w.eve, w.token).await,
    }
}

async fn account_answers(w: &People) -> Vec<Result<String, DbError>> {
    let (db, keys) = (&w.f.db, ring(&[1]));
    let name = "eve".parse().unwrap();
    let scope = Scope::Project(w.project);
    macro_rules! read {
        ($($answer:expr),* $(,)?) => {
            vec![$($answer.await.map(|found| format!("{found:?}"))),*]
        };
    }
    read![
        db.user(w.eve),
        db.user_by_name(&name),
        db.sign_in_record("eve"),
        db.users(),
        db.password_hash(w.eve),
        db.has_totp(w.eve),
        db.recovery_codes(w.eve),
        db.totp_key_counts(),
        db.totp_users_without_recovery(KeyId::new(1).unwrap()),
        db.totp_keys_that_fail(&keys),
        db.api_tokens(w.eve),
        db.api_token_holder([7; 32], now(), false),
        db.grants_of_user(w.eve),
        db.grants_in(scope),
        db.granted_role(w.eve, scope),
    ]
}

#[tokio::test]
async fn a_refused_change_to_accounts_changes_nothing() {
    refused_changes(
        ACCOUNT_CHANGES,
        async |_| people().await,
        account_change,
        |w| &w.f.db,
    )
    .await;
}

#[tokio::test]
async fn a_damaged_account_row_is_an_error_not_a_panic() {
    damaged_reads(people, account_answers, |w| &w.f.db).await;
}

/// The fixture's app, `steps` of the way through its deployments.
struct Deploys {
    f: Fixture,
    deployment: DeploymentId,
    release: ReleaseId,
}

fn start() -> StartCommand {
    StartCommand {
        program: StartProgram::Toolchain("node@22/bin/node".parse().unwrap()),
        args: vec!["server.js".parse().unwrap()],
    }
}

fn engine() -> Actor {
    Actor::new("rakitrad", "deploy").unwrap()
}

/// Takes the deployment `steps` of: queued, taken, built, next instance
/// open, live, switched.
async fn deploy(
    db: &Database,
    app: AppId,
    kind: DeploymentKind,
    steps: u8,
) -> (DeploymentId, ReleaseId) {
    let release = ReleaseId::generate();
    let id = db
        .queue_deployment(&owner(), app, kind, None)
        .await
        .unwrap()
        .id;
    if steps > 0 {
        db.take_queued_deployment(app).await.unwrap().unwrap();
    }
    if steps > 1 {
        db.release_built(&engine(), id, release, &start(), None)
            .await
            .unwrap();
    }
    if steps > 2 {
        db.open_next_instance(id).await.unwrap();
    }
    if steps > 3 {
        db.go_live(&engine(), id).await.unwrap();
    }
    if steps > 4 {
        db.finish_switch(id).await.unwrap();
    }
    (id, release)
}

const DEPLOY_CHANGES: usize = 12;

/// The steps done before deploy change `which`, and the earlier releases
/// that went live.
const BEFORE: [(Option<u8>, usize); DEPLOY_CHANGES] = [
    (None, 0),
    (Some(0), 0),
    (Some(1), 0),
    (Some(2), 0),
    (Some(3), 1),
    (Some(4), 1),
    (Some(3), 1),
    (Some(1), 0),
    (Some(1), 0),
    (Some(3), KEPT_RELEASES + 1),
    (Some(5), 1),
    (Some(5), 1),
];

async fn deploys(which: usize) -> Deploys {
    let f = fixture().await;
    let (steps, earlier) = BEFORE[which];
    let mut release = ReleaseId::generate();
    for _ in 0..earlier {
        release = deploy(&f.db, f.app, DeploymentKind::Upload, 5).await.1;
    }
    let mut deployment = DeploymentId::generate();
    if let Some(steps) = steps {
        let made = deploy(&f.db, f.app, DeploymentKind::Upload, steps).await;
        deployment = made.0;
        release = made.1;
    }
    if which == 8 {
        // A site to take live.
        let site = db_site(&f.db, deployment).await;
        release = site;
    }
    if which >= 10 {
        for domain in f.db.domains(f.app).await.unwrap() {
            f.db.remove_domain(&owner(), domain.id).await.unwrap();
        }
    }
    if which == 11 {
        f.db.delete_app(&owner(), f.app).await.unwrap();
    }
    Deploys {
        f,
        deployment,
        release,
    }
}

async fn db_site(db: &Database, deployment: DeploymentId) -> ReleaseId {
    let release = ReleaseId::generate();
    db.site_built(&engine(), deployment, release, None)
        .await
        .unwrap();
    release
}

async fn deploy_change(w: &Deploys, which: usize) -> Result<(), DbError> {
    let (db, app, id) = (&w.f.db, w.f.app, w.deployment);
    match which {
        0 => db
            .queue_deployment(&owner(), app, DeploymentKind::Upload, None)
            .await
            .map(drop),
        1 => db.take_queued_deployment(app).await.map(drop),
        2 => db
            .release_built(&engine(), id, ReleaseId::generate(), &start(), None)
            .await
            .map(drop),
        3 => db.open_next_instance(id).await.map(drop),
        4 | 9 => db.go_live(&engine(), id).await.map(drop),
        5 => db.finish_switch(id).await.map(drop),
        6 => db
            .fail_deployment(&engine(), id, DeploymentFailure::BuildFailed)
            .await
            .map(drop),
        7 => db
            .site_built(&engine(), id, ReleaseId::generate(), None)
            .await
            .map(drop),
        8 => db.go_live_site(&engine(), id).await.map(drop),
        10 => db.delete_app(&owner(), app).await,
        _ => {
            let name = "web".parse().unwrap();
            db.finish_app_cleanup(&owner(), &name).await
        }
    }
}

async fn deploy_answers(w: &Deploys) -> Vec<Result<String, DbError>> {
    let (db, app) = (&w.f.db, w.f.app);
    macro_rules! read {
        ($($answer:expr),* $(,)?) => {
            vec![$($answer.await.map(|found| format!("{found:?}"))),*]
        };
    }
    read![
        db.release(w.release),
        db.releases(app),
        db.releases_and_live(app),
        db.app_cleanups(),
        db.deployment(w.deployment),
        db.deployments(app, None, 10),
        db.app_site(app),
        db.site_dir(w.release),
        db.release_health(w.release),
        db.site_release_ids(),
        db.deployments_in(DeploymentState::Live),
        db.instances(),
        db.served_domains(),
    ]
}

#[tokio::test]
async fn a_refused_change_to_deploys_changes_nothing() {
    refused_changes(DEPLOY_CHANGES, deploys, deploy_change, |w| &w.f.db).await;
}

#[tokio::test]
async fn a_damaged_release_or_instance_row_is_an_error_not_a_panic() {
    damaged_reads(async || deploys(5).await, deploy_answers, |w| &w.f.db).await;
}
