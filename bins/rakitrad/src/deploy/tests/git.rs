//! Deploying from Git (ADR 0011, amendment 3.5c): the helper fetches the
//! app's source as it is now, the fetch becomes the deployment's source,
//! and the deployment goes on as an upload does.

use rakitra_core::GitUsername;

use super::*;

const URL: &str = "https://git.example.com/shop/web.git";

impl Fixture {
    /// Gives the app its Git source.
    async fn git_source(&self, branch: &str) {
        self.db()
            .set_git_source(
                &owner(),
                self.app.id,
                &URL.parse().unwrap(),
                &branch.parse().unwrap(),
            )
            .await
            .unwrap();
    }

    /// Gives the app's source a token, sealed with `keyring`.
    async fn git_token(&self, keyring: &Keyring, username: Option<&str>, token: &str) {
        let username = username.map_or_else(GitUsername::default, |u| u.parse().unwrap());
        self.db()
            .set_git_token(
                &owner(),
                keyring,
                self.app.id,
                &URL.parse().unwrap(),
                &username,
                &token.parse().unwrap(),
            )
            .await
            .unwrap();
    }

    /// What the helper's fetch leaves for rakitrad to copy.
    fn fetched(&self, files: &[(&str, &str)]) {
        write_files(&self.dir.path().join("cache/web/fetch"), files);
    }

    /// A Git deployment of a Node app whose fetch and build will succeed.
    async fn node_git(&self) -> Deployment {
        self.git_source("main").await;
        let deployment = self
            .db()
            .queue_deployment(&owner(), self.app.id, DeploymentKind::Git, None)
            .await
            .unwrap();
        self.fetched(NODE_APP);
        self.installed(node());
        self.built(NODE_APP);
        deployment
    }

    fn fetches(&self) -> Vec<String> {
        self.driver()
            .calls()
            .into_iter()
            .filter(|c| c.starts_with("fetch "))
            .collect()
    }
}

#[tokio::test]
async fn a_git_deployment_is_fetched_built_and_goes_live() {
    rakitra_testkit::log::init();
    let f = fixture().await;
    let deployment = f.node_git().await;
    // The source is read when it is fetched, not when it was queued.
    f.git_source("release/2").await;

    f.deployer.drain().await;

    let stored = f.stored(&deployment).await;
    assert_eq!(stored.state, DeploymentState::Live, "{stored:?}");
    let release = stored.release_id.unwrap();
    assert_eq!(f.releases(), [release]);
    assert_eq!(
        fs::read_to_string(f.release_dir(release).join("package.json")).unwrap(),
        NODE_APP[0].1
    );
    let calls = f.driver().calls();
    assert_eq!(calls[0], "prepare web");
    assert_eq!(
        calls[1],
        format!("fetch web {} {URL} release/2", deployment.id)
    );
    assert!(calls[2..].iter().any(|c| c.starts_with("build ")));
    // The fetch was copied into the source, which went with the build;
    // nothing is left aside.
    assert!(!f.source_dir(&deployment).exists());
    assert_eq!(f.deployer.layout.partial_sources(&f.app.name).unwrap(), []);
}

#[tokio::test]
async fn a_failed_fetch_is_the_builds_fault_and_a_failed_request_the_helpers() {
    rakitra_testkit::log::init();
    for (call, failure, fetches) in [
        ("fetch-failed", DeploymentFailure::BuildFailed, 1),
        ("fetch", DeploymentFailure::HelperFailed, 1),
        ("prepare", DeploymentFailure::HelperFailed, 0),
    ] {
        let f = fixture().await;
        let deployment = f.node_git().await;
        f.driver().failing.lock().unwrap().push(call);

        f.deployer.drain().await;

        let stored = f.stored(&deployment).await;
        assert_eq!(stored.failure, Some(failure), "{call}");
        assert_eq!(f.fetches().len(), fetches, "{call}");
        let calls = f.driver().calls();
        assert!(!calls.iter().any(|c| c.starts_with("build ")), "{call}");
        assert!(!f.source_dir(&deployment).exists(), "{call}");
        assert_eq!(f.releases(), [], "{call}");
    }
}

#[tokio::test]
async fn a_git_deployment_whose_source_went_fails_before_the_helper() {
    rakitra_testkit::log::init();
    let f = fixture().await;
    let deployment = f.node_git().await;
    f.db().delete_git_source(&owner(), f.app.id).await.unwrap();

    f.deployer.drain().await;

    let stored = f.stored(&deployment).await;
    assert_eq!(stored.failure, Some(DeploymentFailure::BuildFailed));
    assert_eq!(f.driver().calls(), Vec::<String>::new());
    assert_eq!(f.releases(), []);
}

#[tokio::test]
async fn a_fetch_that_cannot_be_copied_leaves_no_source() {
    rakitra_testkit::log::init();
    // A link out of the repository is not copied.
    let f = fixture().await;
    let deployment = f.node_git().await;
    std::os::unix::fs::symlink("/etc/passwd", f.dir.path().join("cache/web/fetch/passwd")).unwrap();

    f.deployer.drain().await;

    let stored = f.stored(&deployment).await;
    assert_eq!(stored.failure, Some(DeploymentFailure::BuildFailed));
    assert_eq!(f.fetches().len(), 1);
    assert!(!f.driver().calls().iter().any(|c| c.starts_with("build ")));
    assert!(!f.source_dir(&deployment).exists());
    assert_eq!(f.deployer.layout.partial_sources(&f.app.name).unwrap(), []);
    assert_eq!(f.releases(), []);
}

#[tokio::test(start_paused = true)]
async fn a_fetch_waits_while_the_helper_is_busy() {
    rakitra_testkit::log::init();
    let f = fixture().await;
    let deployment = f.node_git().await;
    f.driver()
        .failing
        .lock()
        .unwrap()
        .extend(["fetch-in-use", "fetch-in-use"]);
    let started = tokio::time::Instant::now();

    f.deployer.drain().await;

    let stored = f.stored(&deployment).await;
    assert_eq!(stored.state, DeploymentState::Live, "{stored:?}");
    let waited = started.elapsed();
    assert!(
        waited >= BUILD_SLOT_POLL * 2 && waited < BUILD_SLOT_POLL * 3,
        "{waited:?}"
    );
    assert_eq!(f.fetches().len(), 3);
}

#[tokio::test(start_paused = true)]
async fn a_helper_busy_for_longer_than_any_build_fails_the_fetch() {
    rakitra_testkit::log::init();
    let f = fixture().await;
    let deployment = f.node_git().await;
    f.driver()
        .failing
        .lock()
        .unwrap()
        .extend(std::iter::repeat_n("fetch-in-use", 500));
    let started = tokio::time::Instant::now();

    f.deployer.drain().await;

    let stored = f.stored(&deployment).await;
    assert_eq!(stored.failure, Some(DeploymentFailure::HelperFailed));
    let waited = started.elapsed();
    assert!(waited >= BUILD_ANSWER_TIMEOUT, "{waited:?}");
    assert!(
        waited < BUILD_ANSWER_TIMEOUT + BUILD_SLOT_POLL,
        "{waited:?}"
    );
    assert_eq!(f.releases(), []);
}

#[tokio::test]
async fn a_private_repository_is_fetched_with_its_token() {
    rakitra_testkit::log::init();
    for (username, shown) in [(None, "x-access-token"), (Some("deploy-bot"), "deploy-bot")] {
        let f = fixture().await;
        let deployment = f.node_git().await;
        f.git_token(&f.deployer.keyring, username, "ghp_s3cret")
            .await;

        f.deployer.drain().await;

        let stored = f.stored(&deployment).await;
        assert_eq!(stored.state, DeploymentState::Live, "{stored:?}");
        assert_eq!(
            f.fetches(),
            [format!(
                "fetch web {} {URL} main as {shown}:ghp_s3cret",
                deployment.id
            )]
        );
    }
}

#[tokio::test]
async fn a_token_no_key_here_opens_fails_the_build_before_the_helper() {
    rakitra_testkit::log::init();
    let f = fixture().await;
    let deployment = f.node_git().await;
    // Sealed under a key this server does not hold.
    f.git_token(&test_keyring(2), None, "ghp_s3cret").await;

    // What the log says: how to mend it, never the token.
    let (failure, detail) = f
        .deployer
        .fetch_source(
            &f.deployer.seat_named(&f.app.name).await,
            &f.app,
            deployment.id,
        )
        .await
        .unwrap_err();
    assert_eq!(failure, DeploymentFailure::BuildFailed);
    assert_eq!(
        detail,
        "opening the repository's token: no loaded key opens the stored token; set the token again"
    );
    f.deployer.drain().await;

    let stored = f.stored(&deployment).await;
    assert_eq!(stored.failure, Some(DeploymentFailure::BuildFailed));
    assert_eq!(f.driver().calls(), Vec::<String>::new());
    assert_eq!(f.releases(), []);
}

/// A container app of `compose` or of one image, built from its Git source.
async fn a_git_container(compose: bool, files: &[(&str, &str)]) -> (Fixture, Deployment) {
    let f = fixture().await;
    let new = NewApp {
        environment_id: f.app.environment_id,
        server_id: f.app.server_id,
        name: "box".parse().unwrap(),
        memory: None,
        cpu: None,
        runtime: rakitra_core::AppRuntime::Container(rakitra_core::Container {
            engine: rakitra_core::ContainerEngine::Podman,
            image: None,
            compose,
            port: "80".parse().unwrap(),
            options: rakitra_core::ContainerOptions::default(),
        }),
    };
    let app = f.db().create_app(&owner(), &new).await.unwrap();
    f.db()
        .set_git_source(
            &owner(),
            app.id,
            &URL.parse().unwrap(),
            &"main".parse().unwrap(),
        )
        .await
        .unwrap();
    let deployment = f
        .db()
        .queue_deployment(&owner(), app.id, DeploymentKind::Git, None)
        .await
        .unwrap();
    // The helper makes the app's folder; the fake one does not.
    fs::create_dir_all(f.deployer.layout.apps.join("box")).unwrap();
    write_files(&f.dir.path().join("cache/box/fetch"), files);
    (f, deployment)
}

#[tokio::test]
async fn a_container_app_is_built_from_what_was_fetched() {
    rakitra_testkit::log::init();
    let dockerfile = ("Dockerfile", "FROM docker.io/library/busybox\n");
    let compose = ("compose.yaml", "services:\n  web:\n    build: .\n");
    for (is_compose, files) in [(false, vec![dockerfile]), (true, vec![dockerfile, compose])] {
        let (f, deployment) = a_git_container(is_compose, &files).await;

        f.deployer.drain().await;

        assert_eq!(f.fetches().len(), 1, "{is_compose}");
        let calls = f.driver().calls();
        assert!(
            calls.iter().any(|call| call.starts_with("build")),
            "{is_compose}: {calls:?}"
        );
        assert!(!f.source_dir(&deployment).exists());
    }
}
