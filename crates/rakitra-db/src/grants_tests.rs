//! Grants: migration 0032 and the repository (ADR 0058).

use rakitra_core::{EnvironmentId, ProjectId, UserId};

use crate::accounts_tests::hash;
use crate::{Actor, Database, DbError, GrantRole, Role, Scope};

struct Fixture {
    _dir: tempfile::TempDir,
    db: Database,
    owner: UserId,
    member: UserId,
    project: ProjectId,
    prod: EnvironmentId,
    staging: EnvironmentId,
}

fn actor() -> Actor {
    Actor::new("owner", "socket").unwrap()
}

async fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open(&dir.path().join("data")).unwrap();
    let mut users = Vec::new();
    for (name, role) in [("boss", Role::Owner), ("dev", Role::Member)] {
        let user = db
            .create_user(&actor(), &name.parse().unwrap(), role, &hash())
            .await
            .unwrap();
        users.push(user.id);
    }
    let project = db
        .create_project(&actor(), &"shop".parse().unwrap())
        .await
        .unwrap()
        .id;
    let mut environments = Vec::new();
    for name in ["prod", "staging"] {
        let environment = db
            .create_environment(&actor(), project, &name.parse().unwrap())
            .await
            .unwrap();
        environments.push(environment.id);
    }
    Fixture {
        _dir: dir,
        db,
        owner: users[0],
        member: users[1],
        project,
        prod: environments[0],
        staging: environments[1],
    }
}

async fn role_in(f: &Fixture, scope: Scope) -> Option<GrantRole> {
    f.db.granted_role(f.member, scope).await.unwrap()
}

#[tokio::test]
async fn a_member_is_stored_and_read_back_as_one() {
    let f = fixture().await;

    assert_eq!(f.db.user(f.member).await.unwrap().role, Role::Member);
}

#[tokio::test]
async fn a_member_without_a_grant_has_no_role() {
    let f = fixture().await;

    assert_eq!(role_in(&f, Scope::Project(f.project)).await, None);
    assert_eq!(role_in(&f, Scope::Environment(f.prod)).await, None);
    assert_eq!(f.db.grants_of_user(f.member).await.unwrap(), Vec::new());
}

#[tokio::test]
async fn a_project_grant_covers_its_environments_old_and_new() {
    let f = fixture().await;
    let project = Scope::Project(f.project);
    f.db.set_grant(&actor(), f.member, project, GrantRole::Developer)
        .await
        .unwrap();
    let later =
        f.db.create_environment(&actor(), f.project, &"later".parse().unwrap())
            .await
            .unwrap();

    for scope in [
        project,
        Scope::Environment(f.prod),
        Scope::Environment(later.id),
    ] {
        assert_eq!(role_in(&f, scope).await, Some(GrantRole::Developer));
    }
}

#[tokio::test]
async fn an_environment_grant_stays_in_its_environment() {
    let f = fixture().await;
    let prod = Scope::Environment(f.prod);
    f.db.set_grant(&actor(), f.member, prod, GrantRole::Admin)
        .await
        .unwrap();

    assert_eq!(role_in(&f, prod).await, Some(GrantRole::Admin));
    assert_eq!(role_in(&f, Scope::Environment(f.staging)).await, None);
    assert_eq!(role_in(&f, Scope::Project(f.project)).await, None);
}

#[tokio::test]
async fn the_higher_of_the_two_grants_counts_in_an_environment() {
    for (on_project, on_environment) in [
        (GrantRole::Viewer, GrantRole::Admin),
        (GrantRole::Admin, GrantRole::Viewer),
    ] {
        let f = fixture().await;
        f.db.set_grant(&actor(), f.member, Scope::Project(f.project), on_project)
            .await
            .unwrap();
        f.db.set_grant(
            &actor(),
            f.member,
            Scope::Environment(f.prod),
            on_environment,
        )
        .await
        .unwrap();

        let found = role_in(&f, Scope::Environment(f.prod)).await;

        assert_eq!(found, Some(GrantRole::Admin));
    }
}

#[tokio::test]
async fn setting_a_grant_again_replaces_it() {
    let f = fixture().await;
    for scope in [Scope::Project(f.project), Scope::Environment(f.prod)] {
        for role in [GrantRole::Admin, GrantRole::Viewer] {
            f.db.set_grant(&actor(), f.member, scope, role)
                .await
                .unwrap();
        }
    }

    let grants = f.db.grants_of_user(f.member).await.unwrap();

    assert_eq!(grants.len(), 2);
    assert!(grants.iter().all(|grant| grant.role == GrantRole::Viewer));
}

#[tokio::test]
async fn a_scope_lists_its_own_grants() {
    let f = fixture().await;
    f.db.set_grant(
        &actor(),
        f.member,
        Scope::Environment(f.prod),
        GrantRole::Viewer,
    )
    .await
    .unwrap();

    let project = f.db.grants_in(Scope::Project(f.project)).await.unwrap();
    let prod = f.db.grants_in(Scope::Environment(f.prod)).await.unwrap();
    let staging = f.db.grants_in(Scope::Environment(f.staging)).await.unwrap();

    assert_eq!(project, prod);
    assert_eq!(prod.len(), 1);
    assert_eq!(prod[0].username.as_str(), "dev");
    assert_eq!(prod[0].environment, Some(f.prod));
    assert_eq!(staging, Vec::new());
}

#[tokio::test]
async fn an_owner_is_given_no_grant() {
    let f = fixture().await;

    let error =
        f.db.set_grant(
            &actor(),
            f.owner,
            Scope::Project(f.project),
            GrantRole::Viewer,
        )
        .await
        .unwrap_err();

    assert!(matches!(error, DbError::Invalid { what: "grant", .. }));
}

#[tokio::test]
async fn unknown_users_scopes_and_grants_are_not_found() {
    let f = fixture().await;
    let nobody = Scope::Project(ProjectId::generate());
    let nowhere = Scope::Environment(EnvironmentId::generate());
    let project = Scope::Project(f.project);

    let cases = [
        f.db.set_grant(&actor(), UserId::generate(), project, GrantRole::Viewer)
            .await,
        f.db.set_grant(&actor(), f.member, nobody, GrantRole::Viewer)
            .await,
        f.db.set_grant(&actor(), f.member, nowhere, GrantRole::Viewer)
            .await,
        f.db.remove_grant(&actor(), f.member, project).await,
        f.db.grants_in(nobody).await.map(drop),
        f.db.grants_in(nowhere).await.map(drop),
    ];

    for case in cases {
        assert!(matches!(case, Err(DbError::NotFound { .. })), "{case:?}");
    }
}

#[tokio::test]
async fn a_removed_grant_gives_nothing() {
    let f = fixture().await;
    let project = Scope::Project(f.project);
    f.db.set_grant(&actor(), f.member, project, GrantRole::Admin)
        .await
        .unwrap();

    f.db.remove_grant(&actor(), f.member, project)
        .await
        .unwrap();

    assert_eq!(role_in(&f, project).await, None);
}

#[tokio::test]
async fn a_grant_goes_with_its_user_environment_and_project() {
    let f = fixture().await;
    let project = Scope::Project(f.project);
    f.db.set_grant(&actor(), f.member, project, GrantRole::Viewer)
        .await
        .unwrap();
    f.db.set_grant(
        &actor(),
        f.member,
        Scope::Environment(f.prod),
        GrantRole::Admin,
    )
    .await
    .unwrap();

    f.db.delete_environment(&actor(), f.prod).await.unwrap();
    assert_eq!(f.db.grants_of_user(f.member).await.unwrap().len(), 1);

    f.db.delete_environment(&actor(), f.staging).await.unwrap();
    f.db.delete_project(&actor(), f.project).await.unwrap();
    assert_eq!(f.db.grants_of_user(f.member).await.unwrap(), Vec::new());

    f.db.delete_user(&actor(), f.member).await.unwrap();
}
