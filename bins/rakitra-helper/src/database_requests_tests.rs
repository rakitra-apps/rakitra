//! The requests about databases, through the helper with faked system
//! programs (ADR 0062, ADR 0063).

use rakitra_core::{DatabaseEngine, DatabaseName, DatabaseRuntime};
use rakitra_ipc::helper::{
    DatabaseUnitSpec, HelperFailure, HelperRequest, HelperResponse, ServiceAction,
};

use crate::manager::Init;
use crate::system::tests::{Fixture, own};

const PASSWORD: &str = "0a1b2c3d";

fn name() -> DatabaseName {
    "main".parse().unwrap()
}

fn spec(engine: DatabaseEngine) -> DatabaseUnitSpec {
    let repository = engine.image().rsplit_once(':').unwrap().0;
    DatabaseUnitSpec {
        name: name(),
        engine,
        port: 31_000_u16.try_into().unwrap(),
        image: format!("{repository}@sha256:{}", "a".repeat(64))
            .parse()
            .unwrap(),
        memory: "192M".parse().unwrap(),
    }
}

/// A server with Podman, `PostgreSQL`, systemd 255, the database's user,
/// its env file and a staged dump.
fn ready() -> Fixture {
    let fixture = Fixture::new();
    let paths = &fixture.system.paths;
    std::fs::write(&paths.podman, "").unwrap();
    std::fs::write(&paths.psql, "").unwrap();
    let ids = own();
    fixture.passwd(&format!(
        "rk-db-main:x:{}:{}:rakitra app db-main:/nonexistent:/usr/sbin/nologin\n",
        ids.uid, ids.gid
    ));
    for subordinate in [&paths.subuid, &paths.subgid] {
        std::fs::write(subordinate, "rk-db-main:100000:65536\n").unwrap();
    }
    std::fs::create_dir(&paths.env).unwrap();
    std::fs::write(
        paths.env.join("db-main.env"),
        format!("RAKITRA_DB_PASSWORD=\"{PASSWORD}\"\n"),
    )
    .unwrap();
    let spool = paths.env_staging.with_file_name("backup-spool");
    std::fs::create_dir(&spool).unwrap();
    std::fs::write(spool.join("main.restore"), "dump").unwrap();
    fixture
        .runner()
        .print_next("--version", "systemd 255 (255.4-1ubuntu8)\n+PAM\n");
    fixture
}

fn failed(reason: HelperFailure) -> HelperResponse {
    HelperResponse::Failed { reason }
}

/// The request succeeds, and every command it runs that fails makes it fail
/// too.
async fn every_failure_is_answered(request: HelperRequest) -> Vec<String> {
    let (clean, walked) = Fixture::walk(ready, &request).await;
    assert_eq!(clean, HelperResponse::Done, "{request:?}");
    for (command, answer) in walked {
        assert!(
            matches!(answer, HelperResponse::Failed { .. }),
            "{request:?} went on after {command} failed"
        );
    }
    let fixture = ready();
    fixture.ask(request).await;
    fixture.ran()
}

fn dumps_and_restores(engine: DatabaseEngine, runtime: DatabaseRuntime) -> [HelperRequest; 2] {
    [
        HelperRequest::DumpDatabase {
            name: name(),
            engine,
            runtime,
        },
        HelperRequest::RestoreDatabase {
            name: name(),
            engine,
            runtime,
        },
    ]
}

#[tokio::test]
async fn a_database_unit_is_written_run_and_removed() {
    for engine in DatabaseEngine::ALL {
        every_failure_is_answered(HelperRequest::WriteDatabaseUnit { spec: spec(engine) }).await;
    }
    for action in [
        ServiceAction::Start,
        ServiceAction::Stop,
        ServiceAction::Restart,
    ] {
        every_failure_is_answered(HelperRequest::DatabaseService {
            name: name(),
            action,
        })
        .await;
    }
    let remove = HelperRequest::RemoveDatabaseUnit { name: name() };
    let fixture = ready();
    let unit = fixture.system.paths.units.join("rakitra-db-main.service");

    let without = fixture.ask(remove.clone()).await;
    let ran_without = fixture.ran();
    std::fs::write(&unit, "unit").unwrap();
    let with = fixture.ask(remove).await;

    assert_eq!(without, HelperResponse::Done);
    assert_eq!(ran_without, Vec::<String>::new());
    assert_eq!(with, HelperResponse::Done);
    assert!(!unit.exists());
}

#[tokio::test]
async fn a_native_database_is_made_and_dropped_and_no_statement_is_left() {
    for request in [
        HelperRequest::CreateNativeDatabase { name: name() },
        HelperRequest::DropNativeDatabase { name: name() },
    ] {
        let ran = every_failure_is_answered(request.clone()).await;
        let fixture = ready();
        fixture.ask(request).await;

        assert!(ran.iter().all(|line| !line.contains(PASSWORD)), "{ran:?}");
        assert!(!fixture.system.paths.env.join("db-main.sql").exists());
    }
}

#[tokio::test]
async fn every_engine_is_dumped_and_restored_in_its_container() {
    for engine in DatabaseEngine::ALL {
        for request in dumps_and_restores(engine, DatabaseRuntime::Container) {
            every_failure_is_answered(request).await;
        }
    }
}

#[tokio::test]
async fn a_native_postgresql_is_dumped_and_restored_and_no_other_engine_is() {
    for request in dumps_and_restores(DatabaseEngine::Postgres, DatabaseRuntime::Native) {
        let (clean, walked) = Fixture::walk(ready, &request).await;

        assert_eq!(clean, HelperResponse::Done, "{request:?}");
        assert_ne!(walked.len(), 0);
        assert!(
            walked
                .iter()
                .all(|(_, answer)| matches!(answer, HelperResponse::Failed { .. }))
        );
    }
    for request in dumps_and_restores(DatabaseEngine::Valkey, DatabaseRuntime::Native) {
        let fixture = ready();

        let answer = fixture.ask(request).await;

        assert_eq!(answer, failed(HelperFailure::NotInstalled));
        assert_eq!(fixture.ran(), Vec::<String>::new());
    }
}

#[tokio::test]
async fn no_engine_writes_its_messages_into_a_dump() {
    for engine in DatabaseEngine::ALL {
        let [dump, _] = dumps_and_restores(engine, DatabaseRuntime::Container);
        let fixture = ready();

        assert_eq!(fixture.ask(dump).await, HelperResponse::Done, "{engine:?}");

        let line = fixture
            .ran()
            .into_iter()
            .find(|line| line.contains("StandardOutput=file:"))
            .unwrap();
        assert!(line.contains("--property=StandardError=journal"), "{line}");
    }
}

#[tokio::test]
async fn a_dump_that_fails_leaves_no_file_and_one_is_removed_on_request() {
    let [dump, _] = dumps_and_restores(DatabaseEngine::Postgres, DatabaseRuntime::Container);
    let fixture = ready();
    let path = fixture.system.paths.dumps.join("main.dump");
    fixture.runner().fail_next("pg_dump", Some(1));

    let answer = fixture.ask(dump.clone()).await;

    assert!(matches!(answer, HelperResponse::Failed { .. }));
    assert!(!path.exists());
    // The version of systemd is printed once per queued answer.
    fixture
        .runner()
        .print_next("--version", "systemd 255 (255.4-1ubuntu8)\n+PAM\n");
    assert_eq!(fixture.ask(dump).await, HelperResponse::Done);
    assert!(path.exists());
    let removed = fixture
        .ask(HelperRequest::RemoveDatabaseDump { name: name() })
        .await;
    assert_eq!(removed, HelperResponse::Done);
    assert!(!path.exists());
}

#[tokio::test]
async fn without_systemd_podman_or_postgresql_nothing_runs() {
    let unit = HelperRequest::WriteDatabaseUnit {
        spec: spec(DatabaseEngine::Postgres),
    };
    let [dump, restore] = dumps_and_restores(DatabaseEngine::Postgres, DatabaseRuntime::Container);
    let create = HelperRequest::CreateNativeDatabase { name: name() };
    let [native_dump, native_restore] =
        dumps_and_restores(DatabaseEngine::Postgres, DatabaseRuntime::Native);
    let every = [
        &unit,
        &dump,
        &restore,
        &create,
        &native_dump,
        &native_restore,
        &HelperRequest::DatabaseService {
            name: name(),
            action: ServiceAction::Start,
        },
        &HelperRequest::RemoveDatabaseUnit { name: name() },
        &HelperRequest::DropNativeDatabase { name: name() },
    ];
    for request in every {
        let mut fixture = ready();
        fixture.system.init = Init::OpenRc;

        let answer = fixture.ask(request.clone()).await;

        assert_eq!(answer, failed(HelperFailure::NotInstalled), "{request:?}");
        assert_eq!(fixture.ran(), Vec::<String>::new());
    }
    for (request, missing_psql) in [
        (&unit, false),
        (&dump, false),
        (&restore, false),
        (&create, true),
        (&native_dump, true),
        (&native_restore, true),
    ] {
        let fixture = ready();
        let paths = &fixture.system.paths;
        std::fs::remove_file(if missing_psql {
            &paths.psql
        } else {
            &paths.podman
        })
        .unwrap();

        let answer = fixture.ask(request.clone()).await;

        assert_eq!(answer, failed(HelperFailure::NotInstalled), "{request:?}");
    }
}

#[tokio::test]
async fn a_foreign_image_user_password_or_dump_is_refused() {
    let [dump, restore] = dumps_and_restores(DatabaseEngine::Postgres, DatabaseRuntime::Container);
    let mut foreign = spec(DatabaseEngine::Postgres);
    foreign.image = spec(DatabaseEngine::Mariadb).image;
    let unit = HelperRequest::WriteDatabaseUnit {
        spec: spec(DatabaseEngine::Postgres),
    };
    let create = HelperRequest::CreateNativeDatabase { name: name() };
    let fixture = ready();

    let answer = fixture
        .ask(HelperRequest::WriteDatabaseUnit { spec: foreign })
        .await;

    assert_eq!(answer, failed(HelperFailure::NotRakitra));
    for request in [&unit, &dump, &restore] {
        let fixture = ready();
        fixture.passwd("");
        assert_eq!(
            fixture.ask(request.clone()).await,
            failed(HelperFailure::NotRakitra),
            "{request:?}"
        );
    }
    let fixture = ready();
    std::fs::write(fixture.system.paths.env.join("db-main.env"), "A=1\n").unwrap();
    assert_eq!(
        fixture.ask(create.clone()).await,
        failed(HelperFailure::StagingRefused)
    );
    std::fs::remove_file(fixture.system.paths.env.join("db-main.env")).unwrap();
    assert!(matches!(
        fixture.ask(create).await,
        HelperResponse::Failed { .. }
    ));
    let spool = fixture
        .system
        .paths
        .env_staging
        .with_file_name("backup-spool");
    let staged = spool.join("main.restore");
    std::fs::remove_file(&staged).unwrap();
    assert!(matches!(
        fixture.ask(restore.clone()).await,
        HelperResponse::Failed { .. }
    ));
    std::fs::create_dir(&staged).unwrap();
    assert_eq!(
        fixture.ask(restore.clone()).await,
        failed(HelperFailure::StagingRefused)
    );
    std::fs::remove_dir(&staged).unwrap();
    // Sparse, so it takes no space.
    std::fs::File::create(&staged)
        .unwrap()
        .set_len((5 << 30) + 1)
        .unwrap();
    assert_eq!(
        fixture.ask(restore.clone()).await,
        failed(HelperFailure::StagingRefused)
    );
    std::fs::write(&staged, "dump").unwrap();
    std::fs::write(&fixture.system.paths.dumps, "not a directory").unwrap();
    for request in [restore, dump] {
        assert!(matches!(
            fixture.ask(request).await,
            HelperResponse::Failed { .. }
        ));
    }
}

#[tokio::test]
async fn a_valkey_restore_takes_only_a_whole_dump_and_keeps_save_points() {
    let [_, restore] = dumps_and_restores(DatabaseEngine::Valkey, DatabaseRuntime::Container);
    let fixture = ready();

    assert_eq!(fixture.ask(restore.clone()).await, HelperResponse::Done);

    let ran = fixture.ran().join("\n");
    assert!(
        ran.contains("wc -c < /data/dump.rdb.new)\" -eq 4 ]"),
        "{ran}"
    );
    let checked = ran.find("valkey-check-rdb /data/dump.rdb.new").unwrap();
    assert!(
        checked < ran.find("mv /data/dump.rdb.new /data/dump.rdb").unwrap(),
        "{ran}"
    );

    let fixture = ready();
    fixture.runner().fail_next("restart", Some(1));

    let answer = fixture.ask(restore).await;

    assert!(matches!(answer, HelperResponse::Failed { .. }));
    let last = fixture.ran().pop().unwrap_or_default();
    assert!(last.contains("CONFIG SET save '60 1'"), "{last}");
}
