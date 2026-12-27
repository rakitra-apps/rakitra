use std::os::unix::fs::PermissionsExt as _;

use rakitra_core::ManagementState;
use rakitra_ipc::helper::HelperRequest;
use serde_json::json;

use super::*;
use crate::system::tests::Fixture;

fn ready(level: &str) -> Fixture {
    let fixture = Fixture::new();
    let path = &fixture.system.paths.level;
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, level).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644)).unwrap();
    std::fs::write(&fixture.system.paths.docker, "").unwrap();
    std::fs::write(&fixture.system.paths.podman, "").unwrap();
    fixture
}

fn full() -> Fixture {
    ready(&ManagementState::full(now(), 3600).to_line())
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn inspected(name: &str, state: &str, host: &Value, labels: &Value) -> String {
    json!([{
        "Id": "abc123",
        "Name": name,
        "Image": "sha256:0",
        "State": {"Status": state},
        "Config": {
            "Image": "nginx:1",
            "Env": ["TOKEN=hunter2", "EMPTY="],
            "Labels": labels,
        },
        "HostConfig": host,
    }])
    .to_string()
}

fn plain(state: &str) -> String {
    inspected("/web", state, &json!({"NetworkMode": "bridge"}), &json!({}))
}

fn request(action: ContainerAction, ceiling: ManagementLevel) -> HelperRequest {
    HelperRequest::ContainerAction {
        engine: Engine::Docker,
        target: ActionTarget::Container,
        name: "web".parse().unwrap(),
        action,
        ceiling,
    }
}

fn refused(reason: HelperFailure) -> HelperResponse {
    HelperResponse::Failed { reason }
}

/// Answers `action` on a container that `docker` inspects as `output`.
async fn act_on(
    fixture: &Fixture,
    output: String,
    action: ContainerAction,
    ceiling: ManagementLevel,
) -> HelperResponse {
    fixture
        .system
        .runner
        .print_next("container inspect", output);
    fixture.ask(request(action, ceiling)).await
}

fn ran(fixture: &Fixture, words: &str) -> bool {
    fixture
        .system
        .runner
        .lines()
        .iter()
        .any(|line| line.contains(words))
}

#[tokio::test]
async fn actions_start_at_manage_and_act_on_the_inspected_id() {
    for level in ["off\n", "view\n"] {
        let fixture = ready(level);
        assert_eq!(
            fixture
                .ask(request(ContainerAction::Stop, ManagementLevel::Full))
                .await,
            refused(HelperFailure::LevelTooLow)
        );
        assert!(fixture.system.runner.lines().is_empty());
    }
    for (action, verb) in [
        (ContainerAction::Start, "start"),
        (ContainerAction::Stop, "stop"),
        (ContainerAction::Restart, "restart"),
        (ContainerAction::Remove, "rm"),
    ] {
        let fixture = ready("manage\n");
        let answer = act_on(&fixture, plain("exited"), action, ManagementLevel::Full).await;
        assert_eq!(answer, HelperResponse::Done);
        assert!(ran(&fixture, &format!("container {verb} abc123")));
    }
}

#[tokio::test]
async fn what_rakitra_made_is_read_only() {
    for output in [
        inspected("/rakitra-web-1", "exited", &json!({}), &json!({})),
        inspected(
            "/web",
            "exited",
            &json!({}),
            &json!({"io.rakitra.app": "web"}),
        ),
        inspected(
            "/web",
            "exited",
            &json!({}),
            &json!({"io.rakitra.release": "1"}),
        ),
    ] {
        let fixture = full();
        let answer = act_on(
            &fixture,
            output,
            ContainerAction::Stop,
            ManagementLevel::Full,
        )
        .await;
        assert_eq!(answer, refused(HelperFailure::Protected));
        assert!(!ran(&fixture, "container stop"));
    }
}

#[tokio::test]
async fn what_reaches_the_host_starts_only_at_full() {
    for host in [
        json!({"Privileged": true}),
        json!({"CapAdd": ["NET_ADMIN"]}),
        json!({"Devices": [{}]}),
        json!({"DeviceCgroupRules": ["c 1:3 rwm"]}),
        json!({"NetworkMode": "host"}),
        json!({"NetworkMode": "ns:/proc/1/ns/net"}),
        json!({"PidMode": "host"}),
        json!({"IpcMode": "host"}),
        json!({"UTSMode": "host"}),
        json!({"UsernsMode": "host"}),
        json!({"CgroupnsMode": "host"}),
        json!({"SecurityOpt": ["seccomp=unconfined"]}),
        json!({"SecurityOpt": ["label=disable"]}),
        json!({"VolumesFrom": ["other"]}),
        json!({"PublishAllPorts": true}),
        json!({"PortBindings": {"80/tcp": [{"HostIp": "", "HostPort": "80"}]}}),
        json!({"PortBindings": {"80/tcp": [{"HostIp": "0.0.0.0", "HostPort": "80"}]}}),
    ] {
        let output = inspected("/web", "exited", &host, &json!({}));
        for action in [ContainerAction::Start, ContainerAction::Restart] {
            let fixture = ready("manage\n");
            let answer = act_on(&fixture, output.clone(), action, ManagementLevel::Full).await;
            assert_eq!(answer, refused(HelperFailure::ReachesHost), "{host}");
        }
        // The public panel never acts at full.
        let fixture = full();
        let answer = act_on(
            &fixture,
            output.clone(),
            ContainerAction::Start,
            ManagementLevel::Manage,
        )
        .await;
        assert_eq!(answer, refused(HelperFailure::ReachesHost), "{host}");
        let answer = act_on(
            &fixture,
            output.clone(),
            ContainerAction::Start,
            ManagementLevel::Full,
        )
        .await;
        assert_eq!(answer, HelperResponse::Done, "{host}");
        // Stopping it is always allowed.
        let fixture = ready("manage\n");
        let answer = act_on(
            &fixture,
            output,
            ContainerAction::Stop,
            ManagementLevel::Full,
        )
        .await;
        assert_eq!(answer, HelperResponse::Done, "{host}");
    }
}

#[tokio::test]
async fn a_field_of_another_shape_refuses() {
    let fixture = ready("manage\n");
    let output = inspected("/web", "exited", &json!({"Privileged": "no"}), &json!({}));
    let answer = act_on(
        &fixture,
        output,
        ContainerAction::Start,
        ManagementLevel::Full,
    )
    .await;
    assert_eq!(answer, refused(HelperFailure::CommandFailed));
    assert!(!ran(&fixture, "container start"));
}

#[tokio::test]
async fn a_bind_mount_and_a_volume_with_options_reach_the_host() {
    for (mount, volume) in [
        (json!({"Type": "bind", "Source": "/etc"}), None),
        (
            json!({"Type": "volume", "Name": "data"}),
            Some(json!([{"Driver": "local", "Options": {"o": "bind", "device": "/"}}])),
        ),
        (
            json!({"Type": "volume", "Name": "data"}),
            Some(json!([{"Driver": "sshfs"}])),
        ),
        (json!({"Type": "volume", "Name": "data"}), None),
    ] {
        let fixture = ready("manage\n");
        let output = json!([{
            "Id": "abc123",
            "Name": "/web",
            "State": {"Status": "exited"},
            "Mounts": [mount],
        }]);
        if let Some(volume) = volume {
            fixture
                .system
                .runner
                .print_next("volume inspect", volume.to_string());
        }
        let answer = act_on(
            &fixture,
            output.to_string(),
            ContainerAction::Start,
            ManagementLevel::Full,
        )
        .await;
        assert_eq!(answer, refused(HelperFailure::ReachesHost), "{mount}");
    }
}

#[tokio::test]
async fn a_running_container_is_not_removed() {
    let fixture = ready("manage\n");
    let answer = act_on(
        &fixture,
        plain("running"),
        ContainerAction::Remove,
        ManagementLevel::Full,
    )
    .await;
    assert_eq!(answer, refused(HelperFailure::InUse));
    assert!(!ran(&fixture, "container rm"));
}

#[tokio::test]
async fn a_missing_container_is_not_found() {
    let fixture = ready("manage\n");
    fixture
        .system
        .runner
        .fail_next("container inspect", Some(1));
    assert_eq!(
        fixture
            .ask(request(ContainerAction::Stop, ManagementLevel::Full))
            .await,
        refused(HelperFailure::NotFound)
    );
}

#[tokio::test]
async fn inspect_shows_env_names_and_no_values() {
    let fixture = ready("view\n");
    fixture
        .system
        .runner
        .print_next("container inspect", plain("running"));
    let answer = fixture
        .ask(HelperRequest::InspectContainer {
            engine: Engine::Docker,
            name: "web".parse().unwrap(),
        })
        .await;
    let HelperResponse::Inspected { container } = answer else {
        panic!("not inspected: {answer:?}");
    };
    assert_eq!(container.env_names, ["TOKEN", "EMPTY"]);
    assert_eq!(container.name, "web");
    assert_eq!(container.image, "nginx:1");
    assert!(container.host_access.is_empty());
    assert!(!format!("{container:?}").contains("hunter2"));
}

#[tokio::test]
async fn logs_take_manage_and_keep_the_newest_lines() {
    let ask = HelperRequest::ContainerLogs {
        engine: Engine::Podman,
        name: "web".parse().unwrap(),
        lines: u32::MAX,
    };
    let fixture = ready("view\n");
    assert_eq!(
        fixture.ask(ask.clone()).await,
        refused(HelperFailure::LevelTooLow)
    );
    let fixture = ready("manage\n");
    let message = "x".repeat(4000);
    let output: String = (0..60)
        .map(|second| format!("1970-01-01T00:00:{second:02}Z {message}\n"))
        .collect();
    fixture
        .system
        .runner
        .print_next("container inspect", plain("running"));
    fixture.system.runner.print_next("logs", output);
    let HelperResponse::ContainerLog { lines } = fixture.ask(ask).await else {
        panic!("no log");
    };
    assert!(ran(&fixture, "logs --timestamps --tail=500 abc123"));
    assert_eq!(lines.last().unwrap().time, 59_000_000);
    assert_eq!(lines[0].message.len(), MAX_MESSAGE);
    assert!(lines.len() < 60);
}

#[test]
fn times_are_read_with_their_offset() {
    for (text, micros) in [
        ("1970-01-01T00:00:00Z", Some(0)),
        ("1970-01-01T00:00:00.5Z", Some(500_000)),
        ("2000-03-01T00:00:00.123456789Z", Some(951_868_800_123_456)),
        ("2024-02-29T12:00:00+07:00", Some(1_709_182_800_000_000)),
        ("1970-01-01T00:00:00-01:30", Some(5_400_000_000)),
        ("1969-12-31T23:59:59Z", None),
        ("2024-13-01T00:00:00Z", None),
        ("2024-01-01T00:00:00", None),
        ("2024-01-01T00:00:00+0700", None),
        ("Error: no such container", None),
        ("", None),
    ] {
        assert_eq!(microseconds(text), micros, "{text}");
    }
}
