use std::collections::BTreeSet;

use rakitra_core::ContainerEngine;
use rakitra_ipc::helper::{HelperRequest, HelperResponse, ImageKeep};

use super::*;
use crate::system::tests::{Fixture, app, tolerated, user_line};

const DIGEST: &str = "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const HEX: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const OTHER: &str = "sha256:abcdefabcdefabcdefabcdefabcdefabcdefabcdefabcdefabcdefabcdefabcd";

/// A server with Docker, systemd and the app's user.
fn ready() -> Fixture {
    let fixture = Fixture::new();
    std::fs::write(&fixture.system.paths.docker, "").unwrap();
    std::fs::create_dir_all(&fixture.system.paths.env).unwrap();
    fixture.passwd(&user_line("rakitra app web"));
    fixture
}

fn image(text: &str) -> PinnedImage {
    text.parse().unwrap()
}

fn unit_spec() -> ContainerUnitSpec {
    ContainerUnitSpec {
        app: app(),
        engine: ContainerEngine::Docker,
        port: crate::system::tests::port(),
        release: "0193e4c0-8f3a-7c3e-9b1a-2f4d5e6a7b8d".parse().unwrap(),
        run: ContainerRun::Image(image(&format!("docker.io/library/nginx@{DIGEST}"))),
        container_port: "80".parse().unwrap(),
        memory: Some("128M".parse().unwrap()),
        cpu: Some("150%".parse().unwrap()),
        env: vec!["DATABASE_URL".parse().unwrap()].try_into().unwrap(),
        writable_root: false,
        capabilities: BTreeSet::new(),
    }
}

fn pull_request(image: &str) -> HelperRequest {
    HelperRequest::PullImage {
        app: app(),
        engine: ContainerEngine::Docker,
        image: image.parse().unwrap(),
        memory: "384M".parse().unwrap(),
    }
}

fn remove_request() -> HelperRequest {
    HelperRequest::RemoveImages {
        app: app(),
        engine: ContainerEngine::Docker,
        keep: ImageKeep::try_from(vec![DIGEST.parse().unwrap()]).unwrap(),
    }
}

fn write_request(spec: ContainerUnitSpec) -> HelperRequest {
    HelperRequest::WriteContainerUnit { spec }
}

fn unit_file(fixture: &Fixture) -> PathBuf {
    fixture
        .system
        .paths
        .units
        .join(unit_name(&app(), crate::system::tests::port()))
}

#[tokio::test]
async fn an_instance_runs_as_the_apps_user_with_nothing_relaxed() {
    let fixture = ready();

    let answer = fixture.ask(write_request(unit_spec())).await;

    assert_eq!(answer, HelperResponse::Done);
    let text = std::fs::read_to_string(unit_file(&fixture)).unwrap();
    let start = text
        .lines()
        .find(|line| line.starts_with("ExecStart="))
        .unwrap();
    for word in [
        r#""--publish=127.0.0.1:20001:80""#,
        r#""--network=rakitra-web""#,
        r#""--cap-drop=all""#,
        r#""--security-opt=no-new-privileges""#,
        r#""--read-only""#,
        r#""--pull=never""#,
        r#""--memory=134217728""#,
        r#""--memory-swap=134217728""#,
        r#""--cpus=1.50""#,
        r#""--env=PORT=80""#,
        r#""--env=DATABASE_URL""#,
    ] {
        assert!(start.contains(word), "{word}: {start}");
    }
    assert!(start.contains("--user="));
    assert!(!start.contains("--user=0:"));
    assert!(!start.contains("--privileged"));
    assert!(!start.contains("--cap-add"));
    assert!(start.ends_with(&format!(r#" "localhost/rakitra/web:pulled-{HEX}""#)));
    assert!(text.contains("\nRequires=docker.service\n"));
    assert!(text.contains("\nRestrictAddressFamilies=AF_UNIX\n"));
    assert!(
        fixture
            .ran()
            .iter()
            .any(|line| line.contains("network create"))
    );
    assert!(is_marked(&fixture.system, &app()));
}

#[test]
fn a_built_image_runs_by_its_id() {
    let built = image(&format!("localhost/rakitra/web@{DIGEST}"));

    assert_eq!(reference(&app(), &built), DIGEST);
}

#[test]
fn a_repository_is_compared_as_docker_writes_it() {
    for (written, short) in [
        ("docker.io/library/nginx:1.27", "nginx"),
        ("docker.io/library/nginx", "nginx"),
        ("docker.io/grafana/grafana@sha256:ab", "grafana/grafana"),
        (
            "registry.example:5000/team/app:v1",
            "registry.example:5000/team/app",
        ),
        ("registry.example:5000/app", "registry.example:5000/app"),
        ("nginx", "nginx"),
    ] {
        assert_eq!(short_repository(written), short, "{written}");
    }
}

#[tokio::test]
async fn relaxed_defaults_and_compose_files_are_refused() {
    let mut writable = unit_spec();
    writable.writable_root = true;
    let mut capable = unit_spec();
    capable.capabilities = BTreeSet::from(["NET_BIND_SERVICE".parse().unwrap()]);
    for spec in [writable, capable] {
        let fixture = ready();

        let answer = fixture.ask(write_request(spec)).await;

        assert_eq!(
            answer,
            HelperResponse::Failed {
                reason: HelperFailure::CommandFailed
            }
        );
        assert!(!unit_file(&fixture).exists());
        assert_eq!(fixture.ran(), Vec::<String>::new());
    }
}

#[tokio::test]
async fn a_server_without_docker_says_so() {
    let fixture = ready();
    std::fs::remove_file(&fixture.system.paths.docker).unwrap();

    let answer = fixture.ask(write_request(unit_spec())).await;

    assert_eq!(
        answer,
        HelperResponse::Failed {
            reason: HelperFailure::NotInstalled
        }
    );
}

#[tokio::test]
async fn a_pulled_image_is_tagged_for_the_app_and_keeps_no_other_name() {
    let fixture = ready();
    fixture
        .runner()
        .fail_next("image inspect --format={{.Id}}", Some(1));
    fixture
        .runner()
        .print_next("RepoDigests", format!("nginx@{DIGEST}\n"));

    let answer = fixture
        .ask(pull_request("docker.io/library/nginx:1.27"))
        .await;

    assert_eq!(
        answer,
        HelperResponse::Image {
            digest: DIGEST.parse().unwrap()
        }
    );
    let ran = fixture.ran();
    assert!(ran.iter().any(|line| line.ends_with(&format!(
        " tag docker.io/library/nginx:1.27 localhost/rakitra/web:pulled-{HEX}"
    ))));
    assert!(
        ran.iter()
            .any(|line| line.ends_with(" rmi docker.io/library/nginx:1.27"))
    );
    assert!(
        ran.iter()
            .all(|line| line.contains("--config=/nonexistent"))
    );
}

#[tokio::test]
async fn an_image_the_owner_already_had_keeps_its_name() {
    let fixture = ready();

    let answer = fixture
        .ask(pull_request(&format!("docker.io/library/nginx@{DIGEST}")))
        .await;

    assert!(matches!(answer, HelperResponse::Image { .. }));
    assert!(!fixture.ran().iter().any(|line| line.contains(" rmi ")));
}

#[tokio::test]
async fn an_apps_own_build_is_never_pulled() {
    let fixture = ready();

    let answer = fixture
        .ask(pull_request("localhost/rakitra/other:latest"))
        .await;

    assert!(matches!(answer, HelperResponse::Failed { .. }));
    assert_eq!(fixture.ran(), Vec::<String>::new());
}

#[tokio::test]
async fn only_the_apps_own_tags_of_old_images_are_removed() {
    let fixture = ready();
    let other_hex = OTHER.trim_start_matches("sha256:");
    fixture.runner().print_next(
        "image ls",
        format!("pulled-{HEX} {OTHER}\npulled-{other_hex} {DIGEST}\nold {OTHER}\nnew {DIGEST}\n"),
    );

    let answer = fixture.ask(remove_request()).await;

    assert_eq!(answer, HelperResponse::Done);
    let removed: Vec<String> = fixture
        .ran()
        .iter()
        .filter_map(|line| line.split_once(" rmi ").map(|(_, tag)| tag.to_owned()))
        .collect();
    assert_eq!(
        removed,
        [
            format!("localhost/rakitra/web:pulled-{other_hex}"),
            "localhost/rakitra/web:old".to_owned(),
        ]
    );
}

#[tokio::test]
async fn a_list_docker_garbles_removes_nothing() {
    for bad in ["onlyone", "a b c"] {
        let fixture = ready();
        fixture.runner().print_next("image ls", format!("{bad}\n"));

        let answer = fixture.ask(remove_request()).await;

        assert!(matches!(answer, HelperResponse::Failed { .. }), "{bad}");
        assert!(!fixture.ran().iter().any(|line| line.contains(" rmi ")));
    }
}

#[tokio::test]
async fn an_app_that_never_used_docker_asks_nothing_of_it() {
    let fixture = ready();

    remove_app(&fixture.system, &app()).await.unwrap();

    assert_eq!(fixture.ran(), Vec::<String>::new());
}

#[tokio::test]
async fn a_removed_app_loses_its_tags_network_and_marker() {
    let fixture = ready();
    mark(&fixture.system, &app()).await.unwrap();
    fixture
        .runner()
        .print_next("image ls", format!("old {OTHER}\n"));
    fixture.runner().print_next("network ls", "4f2a\n");

    remove_app(&fixture.system, &app()).await.unwrap();

    let ran = fixture.ran();
    assert!(
        ran.iter()
            .any(|line| line.ends_with(" rmi localhost/rakitra/web:old"))
    );
    assert!(
        ran.iter()
            .any(|line| line.ends_with(" network rm rakitra-web"))
    );
    assert!(!is_marked(&fixture.system, &app()));
}

#[test]
fn a_bridge_is_named_after_the_networks_id() {
    let line = format!("{HEX} 172.18.0.1/16");

    assert_eq!(
        parse_bridge(&line),
        Some(Bridge {
            interface: "br-0123456789ab".to_owned(),
            gateway: Ipv4Addr::new(172, 18, 0, 1),
        })
    );
}

#[test]
fn a_bridge_needs_a_hexadecimal_id_and_an_ipv4_gateway() {
    for line in [
        "",
        "0123 172.18.0.1",
        "0123456789a\" 172.18.0.1",
        "0123456789ab",
        "0123456789ab fd00::1",
        "0123456789ab accept",
    ] {
        assert_eq!(parse_bridge(line), None, "{line}");
    }
}

#[tokio::test]
async fn a_release_on_docker_survives_only_the_failures_that_answer_a_question() {
    let pull = tolerated(
        || {
            let fixture = ready();
            fixture
                .runner()
                .fail_next("image inspect --format={{.Id}}", Some(1));
            fixture
                .runner()
                .print_next("RepoDigests", format!("nginx@{DIGEST}\n"));
            fixture
        },
        || pull_request("docker.io/library/nginx:1.27"),
    )
    .await;
    let remove = tolerated(
        || {
            let fixture = ready();
            fixture
                .runner()
                .print_next("image ls", format!("old {OTHER}\nnew {OTHER}\n"));
            fixture
        },
        remove_request,
    )
    .await;
    let write = tolerated(
        || {
            let fixture = ready();
            fixture
                .runner()
                .print_next("network inspect", "0123456789abcdef0123 172.18.0.1\n");
            fixture
        },
        || write_request(unit_spec()),
    )
    .await;

    // An image that cannot be inspected is pulled, and a name that cannot be
    // removed afterwards stays behind.
    assert_eq!(pull, ["image inspect", "rmi docker.io/library/nginx:1.27"]);
    assert_eq!(remove, Vec::<String>::new());
    assert_eq!(write, Vec::<String>::new());
}

#[tokio::test]
async fn a_server_without_systemd_runs_no_docker_apps() {
    let mut fixture = ready();
    fixture.system.init = Init::OpenRc;

    let answer = fixture.ask(write_request(unit_spec())).await;

    assert!(matches!(answer, HelperResponse::Failed { .. }));
    assert_eq!(fixture.ran(), Vec::<String>::new());
}

#[tokio::test]
async fn a_network_is_made_once_and_limits_only_when_asked_for() {
    let fixture = ready();
    let mut spec = unit_spec();
    spec.memory = None;
    spec.cpu = None;
    fixture.runner().print_next("network ls", "4f2a\n");

    let answer = fixture.ask(write_request(spec)).await;

    assert_eq!(answer, HelperResponse::Done);
    let ran = fixture.ran();
    assert!(!ran.iter().any(|line| line.contains("network create")));
    let unit = std::fs::read_to_string(unit_file(&fixture)).unwrap();
    assert!(!unit.contains("MemoryMax="), "{unit}");
    assert!(!unit.contains("CPUQuota="), "{unit}");
}

#[tokio::test]
async fn an_app_whose_docker_or_network_is_gone_loses_only_its_marker() {
    for gone in [true, false] {
        let fixture = ready();
        mark(&fixture.system, &app()).await.unwrap();
        if gone {
            std::fs::remove_file(&fixture.system.paths.docker).unwrap();
        }

        remove_app(&fixture.system, &app()).await.unwrap();

        assert!(!is_marked(&fixture.system, &app()));
        assert!(!fixture.ran().iter().any(|line| line.contains("network rm")));
    }
    let fixture = ready();
    std::fs::create_dir(marker(&fixture.system, &app())).unwrap();
    assert!(remove_app(&fixture.system, &app()).await.is_err());
}

#[tokio::test]
async fn a_docker_app_is_refused_where_it_cannot_run() {
    let refused = |reason| HelperResponse::Failed { reason };
    let pod = serde_json::from_value(serde_json::json!([
        {"name": "web", "image": format!("docker.io/library/nginx@{DIGEST}"),
         "command": [], "env": [], "volumes": []}
    ]))
    .unwrap();
    let mut spec = unit_spec();
    spec.run = ContainerRun::Services(pod);
    let fixture = ready();
    assert_eq!(
        fixture.ask(write_request(spec)).await,
        refused(HelperFailure::CommandFailed)
    );

    let bare = ready();
    std::fs::remove_file(&bare.system.paths.docker).unwrap();
    for request in [
        pull_request("docker.io/library/nginx:1.27"),
        remove_request(),
        write_request(unit_spec()),
    ] {
        assert_eq!(
            bare.ask(request).await,
            refused(HelperFailure::NotInstalled)
        );
    }

    let busy = ready();
    busy.system
        .building
        .store(true, std::sync::atomic::Ordering::SeqCst);
    for request in [
        pull_request("docker.io/library/nginx:1.27"),
        remove_request(),
    ] {
        assert!(matches!(
            busy.ask(request).await,
            HelperResponse::Failed { .. }
        ));
    }
}

#[tokio::test]
async fn a_digest_docker_does_not_name_is_refused() {
    for digests in [
        "docker.io/library/other@sha256:00\n".to_owned(),
        "nginx@sha256:short\n".to_owned(),
    ] {
        let fixture = ready();
        fixture.runner().print_next("image inspect", "there\n");
        fixture
            .runner()
            .print_next("image inspect", digests.clone());

        let answer = fixture
            .ask(pull_request("docker.io/library/nginx:1.27"))
            .await;

        assert!(
            matches!(answer, HelperResponse::Failed { .. }),
            "{digests:?}: {answer:?}"
        );
    }
}
