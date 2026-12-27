//! The workload repository: what each operation stores, what it refuses
//! and with which error, that a refused or failed change leaves neither a
//! row nor an audit event, and that a row changed outside Rakitra is
//! reported instead of passed on.

use std::path::PathBuf;

use rakitra_core::{
    AppId, AppName, AppRuntime, Capability, Container, ContainerEngine, ContainerOptions, CpuQuota,
    DomainHost, DomainId, EnvironmentId, EnvironmentName, Hostname, MemorySize, ProjectId,
    ProjectName, ServerId, ServerName,
};

use crate::{
    Actor, App, AppListing, AuditEvent, Database, DbError, DeploymentKind, Domain, Environment,
    MAX_DOMAINS, NewApp, Project, Server, ServerRole,
};

struct Fixture {
    _parent: tempfile::TempDir,
    db: Database,
}

fn fixture() -> Fixture {
    let parent = tempfile::tempdir().unwrap();
    let dir: PathBuf = parent.path().join("data");
    let db = Database::open(&dir).unwrap();
    Fixture {
        _parent: parent,
        db,
    }
}

fn owner() -> Actor {
    Actor::new("owner", "socket").unwrap()
}

fn podman_nginx() -> AppRuntime {
    AppRuntime::Container(Container {
        engine: ContainerEngine::Podman,
        image: Some("docker.io/library/nginx:1.27".parse().unwrap()),
        compose: false,
        port: 80_u16.try_into().unwrap(),
        options: ContainerOptions::default(),
    })
}

fn server_name(text: &str) -> ServerName {
    text.parse().unwrap()
}

fn project_name(text: &str) -> ProjectName {
    text.parse().unwrap()
}

fn environment_name(text: &str) -> EnvironmentName {
    text.parse().unwrap()
}

fn app_name(text: &str) -> AppName {
    text.parse().unwrap()
}

fn host(text: &str) -> DomainHost {
    text.parse().unwrap()
}

/// A main server, a project with one environment, and an app in it.
struct Tree {
    server: Server,
    project: Project,
    environment: Environment,
    app: App,
}

async fn tree(db: &Database) -> Tree {
    let actor = owner();
    let server = db
        .add_server(&actor, &server_name("main"), ServerRole::Main)
        .await
        .unwrap();
    let project = db
        .create_project(&actor, &project_name("shop"))
        .await
        .unwrap();
    let environment = db
        .create_environment(&actor, project.id, &environment_name("production"))
        .await
        .unwrap();
    let app = db
        .create_app(&actor, &new_app(&environment, &server, "web"))
        .await
        .unwrap();
    Tree {
        server,
        project,
        environment,
        app,
    }
}

fn new_app(environment: &Environment, server: &Server, name: &str) -> NewApp {
    NewApp {
        environment_id: environment.id,
        server_id: server.id,
        name: app_name(name),
        memory: None,
        cpu: None,
        runtime: rakitra_core::AppRuntime::Native,
    }
}

async fn audit(db: &Database) -> Vec<AuditEvent> {
    db.audit_events(0, 1000).await.unwrap()
}

/// Runs `sql` on the writer with CHECKs and foreign keys off, as an editor
/// outside Rakitra could.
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

/// The `what` of a [`DbError::Corrupt`].
fn corrupt<T: std::fmt::Debug>(result: Result<T, DbError>) -> &'static str {
    match result {
        Err(DbError::Corrupt { what }) => what,
        other => panic!("not corrupt: {other:?}"),
    }
}

/// Asserts that `event` records `action` on `target` by [`owner`].
fn assert_event(event: &AuditEvent, action: &str, target: &str) {
    assert_eq!(event.actor, "owner");
    assert_eq!(event.source, "socket");
    assert_eq!(event.action, action);
    assert_eq!(event.target.as_deref(), Some(target));
}

fn named(name: &str, id: &impl std::fmt::Display) -> String {
    format!("{name} ({id})")
}

#[test]
fn actors_follow_the_audit_text_rules() {
    let actor = Actor::new("owner", "203.0.113.7").unwrap();
    assert_eq!(actor.name, "owner");
    assert_eq!(actor.source, "203.0.113.7");
    let longest = "a".repeat(crate::MAX_AUDIT_TEXT_LEN);
    assert!(Actor::new(&longest, &longest).is_ok());
    // Emoji and scripts that need the zero-width joiners are fine.
    assert!(Actor::new("👩\u{200d}💻 ani", "socket").is_ok());
    let too_long = "a".repeat(crate::MAX_AUDIT_TEXT_LEN.checked_add(1).unwrap());
    let cases = [
        ("", "socket", "audit actor"),
        (too_long.as_str(), "socket", "audit actor"),
        ("own\u{200b}er", "socket", "audit actor"),
        ("owner\nroot", "socket", "audit actor"),
        ("\u{202e}renwo", "socket", "audit actor"),
        ("owner", "", "audit source"),
        ("owner", too_long.as_str(), "audit source"),
        ("owner", "sock\0et", "audit source"),
        ("owner", "socket\u{2028}", "audit source"),
    ];
    for (name, source, field) in cases {
        match Actor::new(name, source) {
            Err(DbError::Invalid { what, .. }) => assert_eq!(what, field, "{name:?} {source:?}"),
            other => panic!("{name:?} {source:?}: {other:?}"),
        }
    }
    for sample in rakitra_testkit::strategy::WEIRD {
        if let Ok(actor) = Actor::new(sample, "socket") {
            assert_eq!(actor.name, *sample);
        }
    }
}

#[test]
fn new_errors_name_what_and_never_a_value() {
    assert_eq!(
        DbError::NotFound { what: "project" }.to_string(),
        "project not found"
    );
    assert_eq!(
        DbError::Duplicate {
            what: "project name"
        }
        .to_string(),
        "project name already exists"
    );
    assert_eq!(
        DbError::InUse {
            what: "project",
            by: "environments"
        }
        .to_string(),
        "project still has environments"
    );
}

#[tokio::test]
async fn servers_are_added_read_listed_and_removed() {
    let f = fixture();
    let before = crate::database::now_unix_ms();
    let main =
        f.db.add_server(&owner(), &server_name("main"), ServerRole::Main)
            .await
            .unwrap();
    let worker =
        f.db.add_server(&owner(), &server_name("b-worker"), ServerRole::Worker)
            .await
            .unwrap();
    let after = crate::database::now_unix_ms();
    assert_eq!(main.name.as_str(), "main");
    assert_eq!(main.role, ServerRole::Main);
    assert_eq!(worker.role, ServerRole::Worker);
    assert!((before..=after).contains(&main.created_at_unix_ms));

    assert_eq!(f.db.server(main.id).await.unwrap(), Some(main.clone()));
    assert_eq!(f.db.server(ServerId::generate()).await.unwrap(), None);
    assert_eq!(
        f.db.servers().await.unwrap(),
        [worker.clone(), main.clone()]
    );

    f.db.remove_server(&owner(), worker.id).await.unwrap();
    assert_eq!(f.db.server(worker.id).await.unwrap(), None);
    assert_eq!(f.db.servers().await.unwrap(), std::slice::from_ref(&main));

    let events = audit(&f.db).await;
    assert_eq!(events.len(), 3);
    assert_event(&events[0], "server.add", &named("main", &main.id));
    assert_eq!(events[0].at_unix_ms, main.created_at_unix_ms);
    assert_event(&events[1], "server.add", &named("b-worker", &worker.id));
    assert_event(&events[2], "server.remove", &named("b-worker", &worker.id));
}

#[tokio::test]
async fn server_names_and_the_main_role_are_unique() {
    let f = fixture();
    f.db.add_server(&owner(), &server_name("main"), ServerRole::Main)
        .await
        .unwrap();
    let cases = [
        ("main", ServerRole::Worker, "server name"),
        ("main", ServerRole::Main, "server name"),
        ("other", ServerRole::Main, "main server"),
    ];
    for (name, role, what) in cases {
        match f.db.add_server(&owner(), &server_name(name), role).await {
            Err(DbError::Duplicate { what: found }) => assert_eq!(found, what, "{name}"),
            other => panic!("{name}: {other:?}"),
        }
    }
    // A worker of another name is fine.
    f.db.add_server(&owner(), &server_name("other"), ServerRole::Worker)
        .await
        .unwrap();
    assert_eq!(f.db.servers().await.unwrap().len(), 2);
    assert_eq!(audit(&f.db).await.len(), 2);
}

#[tokio::test]
async fn a_server_is_removed_only_when_it_is_a_worker_without_apps() {
    let f = fixture();
    let t = tree(&f.db).await;
    let worker =
        f.db.add_server(&owner(), &server_name("worker"), ServerRole::Worker)
            .await
            .unwrap();
    f.db.create_app(&owner(), &new_app(&t.environment, &worker, "api"))
        .await
        .unwrap();
    let events = audit(&f.db).await.len();

    assert!(matches!(
        f.db.remove_server(&owner(), t.server.id).await,
        Err(DbError::Invalid {
            what: "server",
            rule: "the main server cannot be removed"
        })
    ));
    assert!(matches!(
        f.db.remove_server(&owner(), worker.id).await,
        Err(DbError::InUse {
            what: "server",
            by: "apps"
        })
    ));
    assert!(matches!(
        f.db.remove_server(&owner(), ServerId::generate()).await,
        Err(DbError::NotFound { what: "server" })
    ));
    assert_eq!(f.db.servers().await.unwrap().len(), 2);
    assert_eq!(audit(&f.db).await.len(), events);
}

#[tokio::test]
async fn projects_are_created_read_listed_and_deleted() {
    let f = fixture();
    let before = crate::database::now_unix_ms();
    let shop =
        f.db.create_project(&owner(), &project_name("shop"))
            .await
            .unwrap();
    let blog =
        f.db.create_project(&owner(), &project_name("blog"))
            .await
            .unwrap();
    assert_eq!(shop.name.as_str(), "shop");
    assert!(shop.created_at_unix_ms >= before);

    assert_eq!(f.db.project(shop.id).await.unwrap(), Some(shop.clone()));
    assert_eq!(f.db.project(ProjectId::generate()).await.unwrap(), None);
    assert_eq!(f.db.projects().await.unwrap(), [blog.clone(), shop.clone()]);

    f.db.delete_project(&owner(), blog.id).await.unwrap();
    assert_eq!(f.db.project(blog.id).await.unwrap(), None);
    assert_eq!(f.db.projects().await.unwrap(), std::slice::from_ref(&shop));

    let events = audit(&f.db).await;
    assert_eq!(events.len(), 3);
    assert_event(&events[0], "project.create", &named("shop", &shop.id));
    assert_event(&events[1], "project.create", &named("blog", &blog.id));
    assert_event(&events[2], "project.delete", &named("blog", &blog.id));
}

#[tokio::test]
async fn project_names_are_unique_and_a_project_with_environments_stays() {
    let f = fixture();
    let t = tree(&f.db).await;
    let events = audit(&f.db).await.len();
    assert!(matches!(
        f.db.create_project(&owner(), &project_name("shop")).await,
        Err(DbError::Duplicate {
            what: "project name"
        })
    ));
    assert!(matches!(
        f.db.delete_project(&owner(), t.project.id).await,
        Err(DbError::InUse {
            what: "project",
            by: "environments"
        })
    ));
    assert!(matches!(
        f.db.delete_project(&owner(), ProjectId::generate()).await,
        Err(DbError::NotFound { what: "project" })
    ));
    assert_eq!(f.db.projects().await.unwrap(), [t.project]);
    assert_eq!(audit(&f.db).await.len(), events);
}

#[tokio::test]
async fn environments_are_created_read_listed_and_deleted() {
    let f = fixture();
    let shop =
        f.db.create_project(&owner(), &project_name("shop"))
            .await
            .unwrap();
    let blog =
        f.db.create_project(&owner(), &project_name("blog"))
            .await
            .unwrap();
    let production =
        f.db.create_environment(&owner(), shop.id, &environment_name("production"))
            .await
            .unwrap();
    let staging =
        f.db.create_environment(&owner(), shop.id, &environment_name("staging"))
            .await
            .unwrap();
    // The same name in another project is another environment.
    let blog_production =
        f.db.create_environment(&owner(), blog.id, &environment_name("production"))
            .await
            .unwrap();
    assert_eq!(production.project_id, shop.id);
    assert_eq!(production.name.as_str(), "production");

    assert_eq!(
        f.db.environment(staging.id).await.unwrap(),
        Some(staging.clone())
    );
    assert_eq!(
        f.db.environment(EnvironmentId::generate()).await.unwrap(),
        None
    );
    assert_eq!(
        f.db.environments(shop.id).await.unwrap(),
        [production.clone(), staging.clone()]
    );
    assert_eq!(
        f.db.environments(blog.id).await.unwrap(),
        std::slice::from_ref(&blog_production)
    );

    f.db.delete_environment(&owner(), staging.id).await.unwrap();
    assert_eq!(f.db.environment(staging.id).await.unwrap(), None);
    assert_eq!(
        f.db.environments(shop.id).await.unwrap(),
        std::slice::from_ref(&production)
    );

    let events = audit(&f.db).await;
    assert_eq!(events.len(), 6);
    assert_event(
        &events[2],
        "environment.create",
        &named("production", &production.id),
    );
    assert_event(
        &events[5],
        "environment.delete",
        &named("staging", &staging.id),
    );
}

#[tokio::test]
async fn environments_need_their_project_and_a_free_name() {
    let f = fixture();
    let t = tree(&f.db).await;
    let events = audit(&f.db).await.len();
    let missing = ProjectId::generate();
    assert!(matches!(
        f.db.create_environment(&owner(), missing, &environment_name("production"))
            .await,
        Err(DbError::NotFound { what: "project" })
    ));
    assert!(matches!(
        f.db.environments(missing).await,
        Err(DbError::NotFound { what: "project" })
    ));
    assert!(matches!(
        f.db.create_environment(&owner(), t.project.id, &environment_name("production"))
            .await,
        Err(DbError::Duplicate {
            what: "environment name"
        })
    ));
    assert!(matches!(
        f.db.delete_environment(&owner(), t.environment.id).await,
        Err(DbError::InUse {
            what: "environment",
            by: "apps"
        })
    ));
    assert!(matches!(
        f.db.delete_environment(&owner(), EnvironmentId::generate())
            .await,
        Err(DbError::NotFound {
            what: "environment"
        })
    ));
    assert_eq!(
        f.db.environments(t.project.id).await.unwrap(),
        [t.environment]
    );
    assert_eq!(audit(&f.db).await.len(), events);
}

#[tokio::test]
async fn a_container_app_keeps_its_image_and_port() {
    let f = fixture();
    let t = tree(&f.db).await;
    for (name, engine, port) in [
        ("podman", ContainerEngine::Podman, 1_u16),
        ("docker", ContainerEngine::Docker, u16::MAX),
    ] {
        let runtime = AppRuntime::Container(Container {
            engine,
            image: Some("docker.io/library/nginx:1.27".parse().unwrap()),
            compose: false,
            port: port.try_into().unwrap(),
            options: ContainerOptions {
                writable_root: true,
                capabilities: Capability::ALL.into_iter().collect(),
            },
        });
        let new = NewApp {
            runtime: runtime.clone(),
            ..new_app(&t.environment, &t.server, name)
        };

        let app = f.db.create_app(&owner(), &new).await.unwrap();

        assert_eq!(app.runtime, runtime);
        assert_eq!(f.db.app(app.id).await.unwrap(), Some(app.clone()));
        let listed = f.db.app_listings(Some(&app.name)).await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].app, app);
    }
    assert_eq!(t.app.runtime, AppRuntime::Native);
}

#[tokio::test]
async fn container_options_are_replaced_and_audited() {
    let f = fixture();
    let t = tree(&f.db).await;
    let new = NewApp {
        runtime: podman_nginx(),
        ..new_app(&t.environment, &t.server, "edge")
    };
    let app = f.db.create_app(&owner(), &new).await.unwrap();
    let relaxed = ContainerOptions {
        writable_root: true,
        capabilities: Capability::ALL.into_iter().collect(),
    };

    for options in [relaxed, ContainerOptions::default()] {
        let changed =
            f.db.set_container_options(&owner(), app.id, &options)
                .await
                .unwrap();

        let AppRuntime::Container(container) = &changed.runtime else {
            panic!("{changed:?}");
        };
        assert_eq!(container.options, options);
        assert_eq!(f.db.app(app.id).await.unwrap(), Some(changed));
    }
    let audit = f.db.audit_events(0, 100).await.unwrap();
    let written: Vec<Option<&str>> = audit
        .iter()
        .filter(|entry| entry.action == "app.container_options")
        .map(|entry| entry.target.as_deref())
        .collect();
    assert_eq!(
        written,
        [
            Some(
                "edge writable_root=true \
                 capabilities=CHOWN,SETGID,SETUID,NET_BIND_SERVICE"
            ),
            Some("edge writable_root=false capabilities=none"),
        ]
    );
}

#[tokio::test]
async fn container_options_need_a_container_app() {
    let f = fixture();
    let t = tree(&f.db).await;
    let options = ContainerOptions::default();

    let actor = owner();
    let native = f.db.set_container_options(&actor, t.app.id, &options);
    assert!(matches!(native.await, Err(DbError::NotContainerApp)));
    let unknown =
        f.db.set_container_options(&actor, AppId::generate(), &options);
    assert!(matches!(unknown.await, Err(DbError::NotFound { .. })));
}

#[tokio::test]
async fn a_container_app_is_put_on_a_worker() {
    let f = fixture();
    let t = tree(&f.db).await;
    let worker =
        f.db.add_server(&owner(), &server_name("worker"), ServerRole::Worker)
            .await
            .unwrap();
    let new = NewApp {
        runtime: podman_nginx(),
        ..new_app(&t.environment, &worker, "api")
    };

    f.db.create_app(&owner(), &new).await.unwrap();

    let listed = f.db.app_listings(Some(&new.name)).await.unwrap();
    assert_eq!(listed.len(), 1);
}

#[tokio::test]
async fn a_container_app_takes_no_deployment_and_no_git_source() {
    let f = fixture();
    let t = tree(&f.db).await;
    let new = NewApp {
        runtime: podman_nginx(),
        ..new_app(&t.environment, &t.server, "web-container")
    };
    let app = f.db.create_app(&owner(), &new).await.unwrap();
    let events = audit(&f.db).await.len();

    for kind in [DeploymentKind::Upload, DeploymentKind::Git] {
        assert!(matches!(
            f.db.queue_deployment(&owner(), app.id, kind, None).await,
            Err(DbError::ContainerApp)
        ));
    }
    let url = "https://github.com/me/web".parse().unwrap();
    let branch = "main".parse().unwrap();
    assert!(matches!(
        f.db.set_git_source(&owner(), app.id, &url, &branch).await,
        Err(DbError::ContainerApp)
    ));
    assert_eq!(audit(&f.db).await.len(), events);
}

#[tokio::test]
async fn apps_are_created_read_listed_and_deleted() {
    let f = fixture();
    let t = tree(&f.db).await;
    let staging =
        f.db.create_environment(&owner(), t.project.id, &environment_name("staging"))
            .await
            .unwrap();
    let limited = NewApp {
        memory: Some(MemorySize::MIN),
        cpu: Some(CpuQuota::MAX),
        ..new_app(&t.environment, &t.server, "api")
    };
    let api = f.db.create_app(&owner(), &limited).await.unwrap();
    let largest = NewApp {
        memory: Some(MemorySize::MAX),
        cpu: Some(CpuQuota::MIN),
        ..new_app(&staging, &t.server, "a-staging")
    };
    let other = f.db.create_app(&owner(), &largest).await.unwrap();
    assert_eq!(api.environment_id, t.environment.id);
    assert_eq!(api.server_id, t.server.id);
    assert_eq!(api.memory, Some(MemorySize::MIN));
    assert_eq!(api.cpu, Some(CpuQuota::MAX));
    assert_eq!(t.app.memory, None);
    assert_eq!(t.app.cpu, None);

    assert_eq!(f.db.app(api.id).await.unwrap(), Some(api.clone()));
    assert_eq!(f.db.app(other.id).await.unwrap(), Some(other.clone()));
    assert_eq!(f.db.app(t.app.id).await.unwrap(), Some(t.app.clone()));
    assert_eq!(f.db.app(AppId::generate()).await.unwrap(), None);
    assert_eq!(
        f.db.app_by_name(&app_name("api")).await.unwrap(),
        Some(api.clone())
    );
    assert_eq!(f.db.app_by_name(&app_name("none")).await.unwrap(), None);
    assert_eq!(
        f.db.apps(t.environment.id).await.unwrap(),
        [api.clone(), t.app.clone()]
    );
    assert_eq!(
        f.db.apps(staging.id).await.unwrap(),
        std::slice::from_ref(&other)
    );

    let listing = |app: &App, environment: &Environment| AppListing {
        app: app.clone(),
        project_id: t.project.id,
        project_name: t.project.name.clone(),
        environment_name: environment.name.clone(),
    };
    assert_eq!(
        f.db.app_listings(None).await.unwrap(),
        [
            listing(&other, &staging),
            listing(&api, &t.environment),
            listing(&t.app, &t.environment)
        ]
    );
    assert_eq!(
        f.db.app_listings(Some(&app_name("api"))).await.unwrap(),
        [listing(&api, &t.environment)]
    );
    assert_eq!(
        f.db.app_listings(Some(&app_name("none"))).await.unwrap(),
        []
    );

    f.db.delete_app(&owner(), api.id).await.unwrap();
    assert_eq!(f.db.app(api.id).await.unwrap(), None);
    assert_eq!(
        f.db.apps(t.environment.id).await.unwrap(),
        std::slice::from_ref(&t.app)
    );

    let events = audit(&f.db).await;
    assert_event(&events[3], "app.create", &named("web", &t.app.id));
    assert_event(events.last().unwrap(), "app.delete", &named("api", &api.id));
}

#[tokio::test]
async fn apps_need_their_environment_and_server_and_a_free_name() {
    let f = fixture();
    let t = tree(&f.db).await;
    let staging =
        f.db.create_environment(&owner(), t.project.id, &environment_name("staging"))
            .await
            .unwrap();
    f.db.add_domain(&owner(), t.app.id, &host("example.com"))
        .await
        .unwrap();
    let events = audit(&f.db).await.len();
    let cases = [
        (
            NewApp {
                environment_id: EnvironmentId::generate(),
                ..new_app(&t.environment, &t.server, "api")
            },
            "environment",
        ),
        (
            NewApp {
                server_id: ServerId::generate(),
                ..new_app(&t.environment, &t.server, "api")
            },
            "server",
        ),
    ];
    for (new, what) in cases {
        match f.db.create_app(&owner(), &new).await {
            Err(DbError::NotFound { what: found }) => assert_eq!(found, what),
            other => panic!("{what}: {other:?}"),
        }
    }
    // App names are unique across environments: they name a Linux user.
    assert!(matches!(
        f.db.create_app(&owner(), &new_app(&staging, &t.server, "web"))
            .await,
        Err(DbError::Duplicate { what: "app name" })
    ));
    assert!(matches!(
        f.db.apps(EnvironmentId::generate()).await,
        Err(DbError::NotFound {
            what: "environment"
        })
    ));
    assert!(matches!(
        f.db.delete_app(&owner(), t.app.id).await,
        Err(DbError::InUse {
            what: "app",
            by: "domains"
        })
    ));
    assert!(matches!(
        f.db.delete_app(&owner(), AppId::generate()).await,
        Err(DbError::NotFound { what: "app" })
    ));
    assert_eq!(f.db.apps(t.environment.id).await.unwrap(), [t.app]);
    assert_eq!(audit(&f.db).await.len(), events);
}

#[tokio::test]
async fn domains_are_added_read_listed_and_removed() {
    let f = fixture();
    let t = tree(&f.db).await;
    let wildcard =
        f.db.add_domain(&owner(), t.app.id, &host("*.example.com"))
            .await
            .unwrap();
    let exact =
        f.db.add_domain(&owner(), t.app.id, &host("example.com"))
            .await
            .unwrap();
    // The longest hostname, and the longest wildcard: 253 characters each.
    let labels = format!("{}.{}.{}", "a".repeat(63), "b".repeat(63), "c".repeat(63));
    let long =
        f.db.add_domain(
            &owner(),
            t.app.id,
            &host(&format!("{labels}.{}", "d".repeat(61))),
        )
        .await
        .unwrap();
    let long_wildcard =
        f.db.add_domain(
            &owner(),
            t.app.id,
            &host(&format!("*.{labels}.{}", "d".repeat(59))),
        )
        .await
        .unwrap();
    assert_eq!(long.host.to_string().len(), 253);
    assert_eq!(long_wildcard.host.to_string().len(), 253);
    assert_eq!(exact.app_id, Some(t.app.id));
    assert_eq!(exact.host, host("example.com"));
    assert_eq!(wildcard.host, host("*.example.com"));

    assert_eq!(
        f.db.domain(wildcard.id).await.unwrap(),
        Some(wildcard.clone())
    );
    assert_eq!(f.db.domain(long.id).await.unwrap(), Some(long.clone()));
    assert_eq!(
        f.db.domain(long_wildcard.id).await.unwrap(),
        Some(long_wildcard.clone())
    );
    assert_eq!(f.db.domain(DomainId::generate()).await.unwrap(), None);
    // By hostname, the exact one before the wildcard over it.
    assert_eq!(
        f.db.domains(t.app.id).await.unwrap(),
        [
            long_wildcard.clone(),
            long.clone(),
            exact.clone(),
            wildcard.clone()
        ]
    );

    f.db.remove_domain(&owner(), wildcard.id).await.unwrap();
    assert_eq!(f.db.domain(wildcard.id).await.unwrap(), None);
    assert_eq!(
        f.db.domains(t.app.id).await.unwrap(),
        [long_wildcard, long, exact]
    );

    let events = audit(&f.db).await;
    assert_event(&events[4], "domain.add", "*.example.com (web)");
    assert_event(&events[5], "domain.add", "example.com (web)");
    assert_event(
        events.last().unwrap(),
        "domain.remove",
        "*.example.com (web)",
    );
}

#[tokio::test]
async fn domains_redirect_to_a_hostname_of_their_app_until_removed() {
    let f = fixture();
    let t = tree(&f.db).await;
    let target: Hostname = "example.com".parse().unwrap();
    let exact =
        f.db.add_domain(&owner(), t.app.id, &host("example.com"))
            .await
            .unwrap();

    let www =
        f.db.add_redirect(&owner(), t.app.id, &host("www.example.com"), &target)
            .await
            .unwrap();
    let old =
        f.db.add_redirect(&owner(), t.app.id, &host("*.example.org"), &target)
            .await
            .unwrap();

    assert_eq!(exact.redirect_to, None);
    assert_eq!(www.redirect_to, Some(target.clone()));
    assert_eq!(old.redirect_to, Some(target));
    assert_eq!(f.db.domain(www.id).await.unwrap(), Some(www.clone()));
    assert_eq!(
        f.db.domains(t.app.id).await.unwrap(),
        [exact.clone(), old.clone(), www.clone()]
    );
    let events = audit(&f.db).await;
    assert_event(
        &events[events.len() - 2],
        "domain.add",
        "www.example.com (web)",
    );

    for redirect in [www.id, old.id] {
        assert!(matches!(
            f.db.remove_domain(&owner(), exact.id).await,
            Err(DbError::InUse {
                what: "domain",
                by: "redirects"
            })
        ));
        f.db.remove_domain(&owner(), redirect).await.unwrap();
    }
    f.db.remove_domain(&owner(), exact.id).await.unwrap();
    assert_eq!(f.db.domains(t.app.id).await.unwrap(), []);
    // The refused removals left no event: three added, three removed.
    assert_eq!(audit(&f.db).await.len(), events.len() + 3);
}

#[tokio::test]
async fn a_domain_redirects_nowhere_else() {
    let f = fixture();
    let t = tree(&f.db).await;
    let api =
        f.db.create_app(&owner(), &new_app(&t.environment, &t.server, "api"))
            .await
            .unwrap();
    for (app, name) in [
        (t.app.id, "example.com"),
        (t.app.id, "*.example.org"),
        (api.id, "api.test"),
    ] {
        f.db.add_domain(&owner(), app, &host(name)).await.unwrap();
    }
    f.db.add_redirect(
        &owner(),
        t.app.id,
        &host("www.example.com"),
        &"example.com".parse().unwrap(),
    )
    .await
    .unwrap();
    let before = (
        f.db.domains(t.app.id).await.unwrap(),
        audit(&f.db).await.len(),
    );

    for (case, target) in [
        ("unknown", "unknown.test"),
        ("under a wildcard", "a.example.org"),
        ("the host under a wildcard", "example.org"),
        ("of another app", "api.test"),
        ("another redirect", "www.example.com"),
        ("itself", "new.test"),
    ] {
        let refused =
            f.db.add_redirect(
                &owner(),
                t.app.id,
                &host("new.test"),
                &target.parse().unwrap(),
            )
            .await;

        assert!(
            matches!(
                refused,
                Err(DbError::Invalid {
                    what: "redirect target",
                    ..
                })
            ),
            "{case}: {refused:?}"
        );
    }
    assert_eq!(
        (
            f.db.domains(t.app.id).await.unwrap(),
            audit(&f.db).await.len()
        ),
        before
    );
}

#[tokio::test]
async fn domains_need_their_app_and_belong_to_one_app() {
    let f = fixture();
    let t = tree(&f.db).await;
    let api =
        f.db.create_app(&owner(), &new_app(&t.environment, &t.server, "api"))
            .await
            .unwrap();
    f.db.add_domain(&owner(), t.app.id, &host("example.com"))
        .await
        .unwrap();
    f.db.add_domain(&owner(), t.app.id, &host("*.example.com"))
        .await
        .unwrap();
    let events = audit(&f.db).await.len();
    for taken in [
        "example.com",
        "Example.COM.",
        "*.example.com",
        "*.EXAMPLE.com",
    ] {
        for app in [t.app.id, api.id] {
            assert!(
                matches!(
                    f.db.add_domain(&owner(), app, &host(taken)).await,
                    Err(DbError::Duplicate { what: "domain" })
                ),
                "{taken}"
            );
        }
    }
    assert!(matches!(
        f.db.add_domain(&owner(), AppId::generate(), &host("free.example.com"))
            .await,
        Err(DbError::NotFound { what: "app" })
    ));
    assert!(matches!(
        f.db.domains(AppId::generate()).await,
        Err(DbError::NotFound { what: "app" })
    ));
    assert!(matches!(
        f.db.remove_domain(&owner(), DomainId::generate()).await,
        Err(DbError::NotFound { what: "domain" })
    ));
    assert_eq!(f.db.domains(api.id).await.unwrap(), Vec::<Domain>::new());
    assert_eq!(audit(&f.db).await.len(), events);
}

#[tokio::test]
async fn a_server_holds_at_most_max_domains() {
    let f = fixture();
    let t = tree(&f.db).await;
    let app = t.app.id;
    // All but one, straight in the table: adding them one by one is slow.
    tamper(
        &f.db,
        format!(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {}) \
             INSERT INTO domains (id, app_id, host, wildcard, created_at) \
             SELECT 'filler-' || i, '{app}', 'h' || i || '.test', 0, 0 FROM n",
            MAX_DOMAINS - 1
        ),
    )
    .await;

    let last = f.db.add_domain(&owner(), app, &host("last.test")).await;
    let events = audit(&f.db).await.len();
    let over = f.db.add_domain(&owner(), app, &host("over.test")).await;
    let after_over = audit(&f.db).await.len();
    f.db.remove_domain(&owner(), last.as_ref().unwrap().id)
        .await
        .unwrap();
    let again = f.db.add_domain(&owner(), app, &host("again.test")).await;

    assert_eq!(MAX_DOMAINS, 2000);
    assert!(last.is_ok(), "{last:?}");
    assert!(
        matches!(
            over,
            Err(DbError::Full {
                what: "server",
                of: "domains",
                max: MAX_DOMAINS
            })
        ),
        "{over:?}"
    );
    assert_eq!(after_over, events);
    assert!(again.is_ok(), "{again:?}");
}

/// Makes every change fail at the statements `refusals` creates, and
/// asserts that each one reports SQLite's error and leaves no row and no
/// audit event behind.
async fn assert_every_change_is_undone(refusals: Vec<String>) {
    let f = fixture();
    let t = tree(&f.db).await;
    let a = owner();
    let worker =
        f.db.add_server(&a, &server_name("worker"), ServerRole::Worker)
            .await
            .unwrap();
    let empty =
        f.db.create_environment(&a, t.project.id, &environment_name("empty"))
            .await
            .unwrap();
    let bare =
        f.db.create_project(&a, &project_name("bare"))
            .await
            .unwrap();
    let domain =
        f.db.add_domain(&a, t.app.id, &host("example.com"))
            .await
            .unwrap();
    let lone =
        f.db.create_app(&a, &new_app(&t.environment, &t.server, "lone"))
            .await
            .unwrap();
    f.db.write(move |conn| {
        for refusal in refusals {
            conn.execute_batch(&refusal)?;
        }
        Ok(())
    })
    .await
    .unwrap();
    let events = audit(&f.db).await;

    let refused = [
        f.db.add_server(&a, &server_name("new"), ServerRole::Worker)
            .await
            .map(drop),
        f.db.remove_server(&a, worker.id).await,
        f.db.create_project(&a, &project_name("new"))
            .await
            .map(drop),
        f.db.delete_project(&a, bare.id).await,
        f.db.create_environment(&a, t.project.id, &environment_name("new"))
            .await
            .map(drop),
        f.db.delete_environment(&a, empty.id).await,
        f.db.create_app(&a, &new_app(&t.environment, &t.server, "new"))
            .await
            .map(drop),
        f.db.delete_app(&a, lone.id).await,
        f.db.add_domain(&a, t.app.id, &host("new.example.com"))
            .await
            .map(drop),
        f.db.remove_domain(&a, domain.id).await,
    ];
    for (index, result) in refused.into_iter().enumerate() {
        assert!(matches!(result, Err(DbError::Sqlite(_))), "{index}");
    }

    assert_eq!(f.db.servers().await.unwrap().len(), 2);
    assert_eq!(f.db.projects().await.unwrap().len(), 2);
    assert_eq!(f.db.environments(t.project.id).await.unwrap().len(), 2);
    assert_eq!(f.db.apps(t.environment.id).await.unwrap().len(), 2);
    assert_eq!(f.db.domains(t.app.id).await.unwrap(), [domain]);
    assert_eq!(audit(&f.db).await, events);
}

#[tokio::test]
async fn a_change_whose_audit_event_fails_is_not_stored() {
    assert_every_change_is_undone(vec![
        "CREATE TEMP TRIGGER refuse_audit BEFORE INSERT ON main.audit_log \
         BEGIN SELECT RAISE(ABORT, 'refused'); END"
            .to_owned(),
    ])
    .await;
}

#[tokio::test]
async fn a_change_the_database_refuses_leaves_no_row_and_no_event() {
    // Stands in for any failure of the write itself: a full disk, an I/O
    // error, a constraint added later.
    let mut refusals = Vec::new();
    for table in ["servers", "projects", "environments", "apps", "domains"] {
        for event in ["INSERT", "DELETE"] {
            refusals.push(format!(
                "CREATE TEMP TRIGGER refuse_{table}_{event} BEFORE {event} ON main.{table} \
                 BEGIN SELECT RAISE(ABORT, 'refused'); END"
            ));
        }
    }
    assert_every_change_is_undone(refusals).await;
}

#[tokio::test]
async fn of_many_racing_creates_of_one_name_exactly_one_wins() {
    let f = fixture();
    let mut tasks = tokio::task::JoinSet::new();
    for _ in 0..16 {
        let db = f.db.clone();
        tasks.spawn(async move { db.create_project(&owner(), &project_name("same")).await });
    }
    let (mut created, mut duplicate) = (0_u32, 0_u32);
    while let Some(result) = tasks.join_next().await {
        match result.unwrap() {
            Ok(_) => created = created.checked_add(1).unwrap(),
            Err(DbError::Duplicate {
                what: "project name",
            }) => duplicate = duplicate.checked_add(1).unwrap(),
            Err(other) => panic!("{other:?}"),
        }
    }
    assert_eq!((created, duplicate), (1, 15));
    assert_eq!(f.db.projects().await.unwrap().len(), 1);
    assert_eq!(audit(&f.db).await.len(), 1);
}

/// What a read found after a row was changed.
#[derive(Debug, PartialEq, Eq)]
enum Found {
    /// The row, decoded.
    Row,
    /// Nothing: the changed column is the one the read looks up by.
    Nothing,
    /// The row, reported as not decoding.
    Corrupt(&'static str),
}

fn found<T>(result: Result<Option<T>, DbError>) -> Found {
    match result {
        Ok(Some(_)) => Found::Row,
        Ok(None) => Found::Nothing,
        Err(error) => Found::Corrupt(corrupt::<()>(Err(error))),
    }
}

fn found_all<T>(result: Result<Vec<T>, DbError>) -> Found {
    found(result.map(|rows| rows.into_iter().next()))
}

/// Changes that no row Rakitra writes can hold: the table, the `SET`
/// clause, and the `what` of the [`DbError::Corrupt`] they cause.
fn corruptions() -> Vec<(&'static str, String, &'static str)> {
    // A valid hostname of 252 characters: too long for a wildcard's base.
    let long_base = format!(
        "{}.{}.{}.{}.examples",
        "a".repeat(60),
        "b".repeat(60),
        "c".repeat(60),
        "d".repeat(60)
    );
    assert_eq!(long_base.len(), 252);
    let mut all = vec![
        ("servers", "id = 'not-a-uuid'".to_owned(), "server id"),
        ("servers", "name = 'Main'".to_owned(), "server name"),
        ("servers", "role = 'boss'".to_owned(), "server role"),
        ("projects", "id = 'not-a-uuid'".to_owned(), "project id"),
        ("projects", "name = '-shop'".to_owned(), "project name"),
        (
            "environments",
            "id = 'not-a-uuid'".to_owned(),
            "environment id",
        ),
        (
            "environments",
            "project_id = upper(project_id)".to_owned(),
            "environment project id",
        ),
        ("environments", "name = ''".to_owned(), "environment name"),
        ("domains", "id = 'not-a-uuid'".to_owned(), "domain id"),
        (
            "domains",
            "app_id = 'not-a-uuid'".to_owned(),
            "domain app id",
        ),
        ("domains", "host = 'Example.com'".to_owned(), "domain host"),
        ("domains", "host = 'example.com.'".to_owned(), "domain host"),
        ("domains", "host = 'localhost'".to_owned(), "domain host"),
        ("domains", "wildcard = 2".to_owned(), "domain host"),
        ("domains", "wildcard = -1".to_owned(), "domain host"),
        (
            "domains",
            format!("wildcard = 1, host = '{long_base}'"),
            "domain host",
        ),
    ];
    all.extend(app_corruptions());
    all
}

fn app_corruptions() -> Vec<(&'static str, String, &'static str)> {
    vec![
        ("apps", "id = 'not-a-uuid'".to_owned(), "app id"),
        (
            "apps",
            "environment_id = 'not-a-uuid'".to_owned(),
            "app environment id",
        ),
        (
            "apps",
            "server_id = 'not-a-uuid'".to_owned(),
            "app server id",
        ),
        (
            "apps",
            "name = 'a-name-that-is-longer-than-29-bytes'".to_owned(),
            "app name",
        ),
        ("apps", "memory_bytes = 16777217".to_owned(), "app memory"),
        ("apps", "memory_bytes = 1024".to_owned(), "app memory"),
        ("apps", "memory_bytes = -16777216".to_owned(), "app memory"),
        ("apps", "cpu_percent = 0".to_owned(), "app cpu"),
        ("apps", "cpu_percent = 10001".to_owned(), "app cpu"),
        ("apps", "cpu_percent = 65537".to_owned(), "app cpu"),
        ("apps", "cpu_percent = -1".to_owned(), "app cpu"),
        ("apps", "runtime = 'lxc'".to_owned(), "app runtime"),
        ("apps", "runtime = 'podman'".to_owned(), "app runtime"),
        ("apps", "image = 'a.io/app'".to_owned(), "app runtime"),
        ("apps", "container_port = 80".to_owned(), "app runtime"),
        (
            "apps",
            "runtime = 'lxc', image = 'a.io/app', container_port = 80".to_owned(),
            "app runtime",
        ),
        (
            "apps",
            "runtime = 'podman', image = 'nginx', container_port = 80".to_owned(),
            "app image",
        ),
        (
            "apps",
            "runtime = 'podman', image = 'a.io/app', container_port = 0".to_owned(),
            "app container port",
        ),
        (
            "apps",
            "runtime = 'docker', image = 'a.io/app', container_port = 65536".to_owned(),
            "app container port",
        ),
        (
            "apps",
            "runtime = 'podman', image = 'a.io/app', container_port = 80, \
             capabilities = 'ALL'"
                .to_owned(),
            "app capabilities",
        ),
        (
            "apps",
            "runtime = 'podman', image = 'a.io/app', container_port = 80, \
             capabilities = 'SETUID,CHOWN'"
                .to_owned(),
            "app capabilities",
        ),
        (
            "apps",
            "runtime = 'podman', image = 'a.io/app', container_port = 80, \
             capabilities = 'CHOWN,CHOWN'"
                .to_owned(),
            "app capabilities",
        ),
        ("apps", "capabilities = 'CHOWN'".to_owned(), "app runtime"),
        ("apps", "writable_root = 1".to_owned(), "app runtime"),
    ]
}

#[tokio::test]
async fn rows_changed_outside_rakitra_are_reported_not_returned() {
    for (table, set, what) in corruptions() {
        let f = fixture();
        let t = tree(&f.db).await;
        let domain =
            f.db.add_domain(&owner(), t.app.id, &host("example.com"))
                .await
                .unwrap();
        tamper(&f.db, format!("UPDATE {table} SET {set}")).await;
        let db = &f.db;
        let reads = match table {
            "servers" => vec![
                found_all(db.servers().await),
                found(db.server(t.server.id).await),
            ],
            "projects" => vec![
                found_all(db.projects().await),
                found(db.project(t.project.id).await),
                found_all(db.app_listings(None).await),
            ],
            "environments" => vec![
                found_all(db.environments(t.project.id).await),
                found(db.environment(t.environment.id).await),
                found_all(db.app_listings(None).await),
            ],
            "apps" => vec![
                found_all(db.apps(t.environment.id).await),
                found_all(db.app_listings(None).await),
                found_all(db.app_listings(Some(&t.app.name)).await),
                found(db.app(t.app.id).await),
                found(db.app_by_name(&t.app.name).await),
            ],
            _ => vec![
                found_all(db.domains(t.app.id).await),
                found(db.domain(domain.id).await),
            ],
        };
        assert!(
            reads.contains(&Found::Corrupt(what)),
            "{table} {set}: {reads:?}"
        );
        for read in reads {
            assert!(
                read == Found::Corrupt(what) || read == Found::Nothing,
                "{table} {set}: {read:?}"
            );
        }
    }
}

#[tokio::test]
async fn the_panel_domain_is_one_exact_host_that_no_app_has() {
    let f = fixture();
    let t = tree(&f.db).await;
    let hostname = |text: &str| text.parse::<Hostname>().unwrap();
    f.db.add_domain(&owner(), t.app.id, &host("shop.example.com"))
        .await
        .unwrap();
    assert_eq!(f.db.panel_domain().await.unwrap(), None);

    let panel =
        f.db.set_panel_domain(&owner(), &hostname("panel.example.com"))
            .await
            .unwrap();

    assert_eq!(panel.app_id, None);
    assert_eq!(panel.host, host("panel.example.com"));
    assert_eq!(panel.redirect_to, None);
    assert_eq!(f.db.panel_domain().await.unwrap(), Some(panel.clone()));
    assert_eq!(f.db.domain(panel.id).await.unwrap(), Some(panel.clone()));
    // It is no app's domain, in either direction.
    assert_eq!(f.db.domains(t.app.id).await.unwrap().len(), 1);
    let taken = DbError::Duplicate { what: "domain" };
    for host_of_panel in ["panel.example.com", "*.panel.example.com"] {
        let added =
            f.db.add_domain(&owner(), t.app.id, &host(host_of_panel))
                .await;
        match host_of_panel {
            "panel.example.com" => assert_eq!(added.unwrap_err().to_string(), taken.to_string()),
            _ => assert!(added.is_ok(), "a wildcard over it is another host"),
        }
    }
    let used =
        f.db.set_panel_domain(&owner(), &hostname("shop.example.com"))
            .await;
    assert_eq!(used.unwrap_err().to_string(), taken.to_string());
    assert_eq!(f.db.panel_domain().await.unwrap(), Some(panel.clone()));
    let last = audit(&f.db).await;
    let event = last
        .iter()
        .rev()
        .find(|e| e.action == "panel.domain")
        .unwrap();
    assert_event(event, "panel.domain", "panel.example.com (panel)");
}

#[tokio::test]
async fn setting_the_panel_domain_again_changes_nothing_and_a_new_one_replaces_it() {
    let f = fixture();
    let hostname = |text: &str| text.parse::<Hostname>().unwrap();
    let first =
        f.db.set_panel_domain(&owner(), &hostname("panel.example.com"))
            .await
            .unwrap();

    let again =
        f.db.set_panel_domain(&owner(), &hostname("panel.example.com"))
            .await
            .unwrap();
    assert_eq!(again, first);

    let second =
        f.db.set_panel_domain(&owner(), &hostname("admin.example.com"))
            .await
            .unwrap();
    assert_ne!(second.id, first.id);
    assert_eq!(f.db.panel_domain().await.unwrap(), Some(second));
    assert_eq!(f.db.domain(first.id).await.unwrap(), None);
}

#[tokio::test]
async fn the_panel_domain_counts_against_the_domain_limit() {
    let f = fixture();
    let t = tree(&f.db).await;
    for n in 0..MAX_DOMAINS {
        f.db.add_domain(&owner(), t.app.id, &host(&format!("d{n}.example.com")))
            .await
            .unwrap();
    }

    let full =
        f.db.set_panel_domain(&owner(), &"panel.example.com".parse().unwrap())
            .await;

    assert!(
        matches!(full, Err(DbError::Full { of: "domains", .. })),
        "{full:?}"
    );
}

#[tokio::test]
async fn removing_a_worker_drops_what_it_still_had_to_clean_up() {
    let f = fixture();
    let t = tree(&f.db).await;
    let worker =
        f.db.add_server(&owner(), &server_name("worker"), ServerRole::Worker)
            .await
            .unwrap();
    let app =
        f.db.create_app(&owner(), &new_app(&t.environment, &worker, "api"))
            .await
            .unwrap();
    f.db.delete_app(&owner(), app.id).await.unwrap();
    let waiting = f.db.app_cleanups().await.unwrap();
    assert_eq!(waiting.len(), 1);
    assert_eq!(waiting[0].server_id, Some(worker.id));

    f.db.remove_server(&owner(), worker.id).await.unwrap();

    assert_eq!(f.db.app_cleanups().await.unwrap(), []);
}

#[tokio::test]
async fn an_app_is_not_deleted_when_any_of_its_tables_is_gone() {
    let actor = owner();
    for table in [
        "app_cleanups",
        "cleanup_ports",
        "connections",
        "instances",
        "sites",
        "deployments",
        "release_args",
        "releases",
        "webhook_deliveries",
        "git_webhooks",
        "git_tokens",
        "git_sources",
    ] {
        let f = fixture();
        let t = tree(&f.db).await;
        tamper(&f.db, format!("DROP TABLE {table}")).await;
        assert!(f.db.delete_app(&actor, t.app.id).await.is_err(), "{table}");
        // The whole removal is one transaction.
        assert!(f.db.app(t.app.id).await.unwrap().is_some(), "{table}");
    }
}

#[tokio::test]
async fn a_worker_is_not_removed_when_any_of_its_tables_is_gone() {
    let actor = owner();
    for table in [
        "join_tokens",
        "worker_certificates",
        "worker_keys",
        "cleanup_ports",
        "app_cleanups",
    ] {
        let f = fixture();
        let worker =
            f.db.add_server(&actor, &server_name("edge"), ServerRole::Worker)
                .await
                .unwrap();
        tamper(&f.db, format!("DROP TABLE {table}")).await;
        assert!(
            f.db.remove_server(&actor, worker.id).await.is_err(),
            "{table}"
        );
    }
}
