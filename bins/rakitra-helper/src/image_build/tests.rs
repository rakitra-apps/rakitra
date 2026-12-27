use rakitra_core::ContainerEngine;
use rakitra_ipc::helper::{HelperRequest, HelperResponse, ImageBuild};

use super::*;
use crate::system::tests::{Fixture, app, tolerated, user_line};

const DIGEST: &str = "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// The deployment of the walk, the same in every fixture.
const ID: &str = "0193e4c0-8f3a-7c3e-9b1a-2f4d5e6a7b8d";

/// A server with Podman `version`, the app's user and a source.

fn ready(version: &str) -> (Fixture, DeploymentId) {
    let fixture = Fixture::new();
    std::fs::write(&fixture.system.paths.podman, "").unwrap();
    fixture.passwd(&user_line("rakitra app web"));
    for ids in [&fixture.system.paths.subuid, &fixture.system.paths.subgid] {
        std::fs::write(ids, "rk-web:100000:65536\n").unwrap();
    }
    let deployment = DeploymentId::generate();
    std::fs::create_dir_all(
        fixture
            .system
            .paths
            .apps
            .join("web/sources")
            .join(deployment.to_string()),
    )
    .unwrap();
    let runner = fixture.runner();
    runner.print_next("systemctl --version", "systemd 255 (255.4)\n");
    runner.print_next("podman --version", format!("podman version {version}\n"));
    runner.print_next("image inspect", format!("{DIGEST}\n"));
    (fixture, deployment)
}

fn request(deployment: DeploymentId) -> HelperRequest {
    HelperRequest::BuildImage {
        app: app(),
        engine: ContainerEngine::Podman,
        deployment,
        build: ImageBuild {
            dockerfile: "docker/Dockerfile".parse().unwrap(),
            context: None,
            service: None,
        },
    }
}

fn plain() -> ImageBuild {
    ImageBuild {
        dockerfile: "Dockerfile".parse().unwrap(),
        context: None,
        service: None,
    }
}

fn failed(reason: HelperFailure) -> HelperResponse {
    HelperResponse::Failed { reason }
}

fn build_line(fixture: &Fixture) -> String {
    fixture
        .ran()
        .into_iter()
        .find(|line| line.contains(" build --layers=false "))
        .unwrap()
}

#[tokio::test]
async fn a_service_is_built_from_its_context_under_its_own_name() {
    let (fixture, deployment) = ready("5.4.2");

    fixture
        .ask(HelperRequest::BuildImage {
            app: app(),
            engine: ContainerEngine::Podman,
            deployment,
            build: ImageBuild {
                dockerfile: "api/Dockerfile".parse().unwrap(),
                context: Some("api".parse().unwrap()),
                service: Some("api".parse().unwrap()),
            },
        })
        .await;

    let line = build_line(&fixture);
    let tag = format!("--tag localhost/rakitra/web/api:{deployment} ");
    assert!(line.contains(&tag), "{line}");
    assert!(
        line.ends_with(&format!("/sources/{deployment}/api")),
        "{line}"
    );
}

#[tokio::test]
async fn a_docker_apps_build_is_copied_into_docker_and_leaves_podman() {
    let (fixture, deployment) = ready("5.4.2");
    std::fs::write(&fixture.system.paths.docker, "").unwrap();
    std::fs::create_dir_all(&fixture.system.paths.env).unwrap();
    let mut wanted = request(deployment);
    let HelperRequest::BuildImage { engine, .. } = &mut wanted else {
        unreachable!();
    };
    *engine = ContainerEngine::Docker;

    let answer = fixture.ask(wanted).await;

    assert_eq!(
        answer,
        HelperResponse::Image {
            digest: DIGEST.parse().unwrap()
        }
    );
    let ran = fixture.ran();
    let at = |part: &str| ran.iter().position(|line| line.contains(part)).unwrap();
    let save = at("save --quiet --format=docker-archive localhost/rakitra/web:");
    assert!(at(" load --quiet") > save, "{ran:?}");
    assert!(
        at("rmi localhost/rakitra/web:") > at(" load --quiet"),
        "{ran:?}"
    );
}

#[tokio::test]
async fn an_image_is_built_as_the_app_with_the_limits_of_a_build() {
    let (fixture, deployment) = ready("5.4.2");

    let answer = fixture.ask(request(deployment)).await;

    assert_eq!(
        answer,
        HelperResponse::Image {
            digest: DIGEST.parse().unwrap()
        }
    );
    let line = build_line(&fixture);
    for part in [
        "--unit=rakitra--build-web",
        "--property=User=rk-web",
        "--property=MemoryMax=1G",
        "--property=MemorySwapMax=0",
        "--property=TasksMax=1024",
        "--property=RuntimeMaxSec=1800",
        "--network=slirp4netns:allow_host_loopback=false",
        "--force-rm",
        "docker/Dockerfile",
    ] {
        assert!(line.contains(part), "{part}: {line}");
    }
    assert!(!line.contains("unshare"), "{line}");
    assert!(!line.contains("--pipe"), "{line}");
}

#[tokio::test]
async fn an_older_podman_builds_inside_its_rootless_network() {
    for (version, netns) in [("3.4.4", "--rootless-cni"), ("4.9.3", "--rootless-netns")] {
        let (fixture, deployment) = ready(version);

        fixture.ask(request(deployment)).await;

        let line = build_line(&fixture);
        assert!(line.contains(&format!(" unshare {netns} ")), "{line}");
        assert!(line.contains("--network=host"), "{line}");
        assert!(!line.contains("slirp4netns"), "{line}");
    }
}

#[tokio::test]
async fn a_build_that_fails_removes_its_containers_only() {
    let (fixture, deployment) = ready("5.4.2");
    fixture.runner().print_next("ps --all", "");
    fixture.runner().print_next(
        "ps --all",
        "aaaa rakitra-web-20000\nbbbb busybox-working-container\n",
    );
    fixture
        .runner()
        .fail_next(" build --layers=false ", Some(1));

    let answer = fixture.ask(request(deployment)).await;

    assert_eq!(answer, failed(HelperFailure::BuildFailed));
    let ran = fixture.ran();
    assert!(ran.iter().any(|line| line.ends_with(" rm --force bbbb")));
    assert!(!ran.iter().any(|line| line.ends_with(" rm --force aaaa")));
}

#[tokio::test]
async fn a_build_needs_a_source() {
    let (fixture, _) = ready("5.4.2");

    let answer = fixture.ask(request(DeploymentId::generate())).await;

    assert_eq!(answer, failed(HelperFailure::Io));
    assert!(!fixture.ran().iter().any(|line| line.contains(" build ")));
}

#[tokio::test]
async fn an_unreadable_podman_version_builds_nothing() {
    let (fixture, deployment) = ready("new");

    let answer = fixture.ask(request(deployment)).await;

    assert_eq!(answer, failed(HelperFailure::CommandFailed));
    assert!(!fixture.ran().iter().any(|line| line.contains(" build ")));
}

#[tokio::test]
async fn a_full_disk_builds_nothing() {
    let (fixture, deployment) = ready("5.4.2");
    let limits = DiskLimits {
        free: u64::MAX,
        ..DISK_LIMITS
    };

    let failure = run_within(
        &fixture.system,
        &app(),
        ContainerEngine::Podman,
        deployment,
        &plain(),
        limits,
    )
    .await
    .unwrap_err();

    assert_eq!(failure.reason, HelperFailure::DiskFull);
    assert!(!fixture.ran().iter().any(|line| line.contains(" build ")));
}

#[tokio::test(start_paused = true)]
async fn a_build_is_stopped_once_the_storage_is_too_big() {
    let (fixture, deployment) = ready("5.4.2");
    fixture.runner().hold_next(" build --layers=false ");
    let storage = containers::Places::of(&fixture.system, &app())
        .base
        .join("big");
    let limits = DiskLimits {
        storage: 1 << 20,
        free: 0,
        ..DISK_LIMITS
    };
    let request = plain();

    let app = app();
    let build = run_within(
        &fixture.system,
        &app,
        ContainerEngine::Podman,
        deployment,
        &request,
        limits,
    );
    let fill = async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        std::fs::write(&storage, vec![1_u8; 2 << 20]).unwrap();
    };
    let (outcome, ()) = tokio::join!(build, fill);

    assert_eq!(outcome.unwrap_err().reason, HelperFailure::DiskFull);
    assert!(
        fixture
            .ran()
            .iter()
            .any(|line| line.ends_with("stop --no-ask-password -- rakitra--build-*.service"))
    );
}

#[test]
fn only_containers_of_no_instance_are_leftovers() {
    let lines = [
        "aa [rakitra-web-20000]",
        "bb working-container",
        "cc",
        "not-an-id name",
        "",
    ]
    .map(str::to_owned);

    assert_eq!(leftovers(&lines), ["bb", "cc"]);
}

#[test]
fn the_size_of_a_tree_follows_no_link() {
    let dir = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    std::fs::write(elsewhere.path().join("big"), vec![1_u8; 1 << 20]).unwrap();
    std::os::unix::fs::symlink(elsewhere.path(), dir.path().join("link")).unwrap();

    assert!(used(dir.path(), u64::MAX) < 1 << 20);
    assert_eq!(used(elsewhere.path(), 1), u64::MAX);
    assert_eq!(used(&dir.path().join("missing"), 1), 0);
}

#[tokio::test]
async fn a_build_survives_only_the_failures_that_answer_a_question() {
    let built = |engine, init| {
        move || {
            let (mut fixture, _) = ready("5.4.2");
            std::fs::write(&fixture.system.paths.docker, "").unwrap();
            std::fs::create_dir_all(&fixture.system.paths.env).unwrap();
            std::fs::create_dir_all(&fixture.system.paths.init_d).unwrap();
            std::fs::create_dir_all(&fixture.system.paths.runlevel).unwrap();
            std::fs::create_dir_all(fixture.system.paths.apps.join("web/sources").join(ID))
                .unwrap();
            fixture.system.init = init;
            (fixture, engine)
        }
    };
    // Docker apps need systemd.
    for (engine, init) in [
        (ContainerEngine::Podman, Init::Systemd),
        (ContainerEngine::Podman, Init::OpenRc),
        (ContainerEngine::Docker, Init::Systemd),
    ] {
        let prepare = built(engine, init);
        let survived = tolerated(
            || prepare().0,
            || HelperRequest::BuildImage {
                app: app(),
                engine,
                deployment: ID.parse().unwrap(),
                build: plain(),
            },
        )
        .await;
        // Podman keeping its copy of an image Docker has only warns.
        let expected = usize::from(engine == ContainerEngine::Docker);
        assert_eq!(survived.len(), expected, "{engine:?} {init:?} {survived:?}");
    }
}

#[tokio::test]
async fn a_build_that_cannot_start_is_refused() {
    for case in ["no podman", "no docker", "no source", "busy"] {
        let (fixture, deployment) = ready("5.4.2");
        let mut wanted = request(deployment);
        match case {
            "no podman" => std::fs::remove_file(&fixture.system.paths.podman).unwrap(),
            "no docker" => {
                let HelperRequest::BuildImage { engine, .. } = &mut wanted else {
                    unreachable!();
                };
                *engine = ContainerEngine::Docker;
            }
            "no source" => wanted = request(DeploymentId::generate()),
            _ => fixture
                .system
                .building
                .store(true, std::sync::atomic::Ordering::SeqCst),
        }

        let answer = fixture.ask(wanted).await;

        assert!(
            matches!(answer, HelperResponse::Failed { .. }),
            "{case}: {answer:?}"
        );
    }
}
