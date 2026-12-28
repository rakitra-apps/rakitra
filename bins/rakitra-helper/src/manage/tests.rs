use std::io::{Read as _, Write as _};
use std::os::unix::fs::PermissionsExt as _;

use rakitra_core::ManagementState;
use rakitra_ipc::UnitAction;
use rakitra_ipc::helper::HelperRequest;
use rakitra_ipc::{ContainerSpec, TerminalData, TerminalSize};
use serde_json::json;

use super::*;
use crate::system::tests::Fixture;
use crate::system::tests::tolerated;

pub(super) fn ready(level: &str) -> Fixture {
    let fixture = Fixture::new();
    let path = &fixture.system.paths.level;
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, level).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644)).unwrap();
    std::fs::write(&fixture.system.paths.docker, "").unwrap();
    std::fs::write(&fixture.system.paths.podman, "").unwrap();
    fixture
}

pub(super) fn full() -> Fixture {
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

pub(super) fn refused(reason: HelperFailure) -> HelperResponse {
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

pub(super) fn ran(fixture: &Fixture, words: &str) -> bool {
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
        assert_eq!(fixture.system.runner.lines().len(), 0);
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
async fn podman_restarts_by_stopping_and_starting() {
    let request = || HelperRequest::ContainerAction {
        engine: Engine::Podman,
        target: ActionTarget::Container,
        name: "web".parse().unwrap(),
        action: ContainerAction::Restart,
        ceiling: ManagementLevel::Full,
    };
    let fixture = ready("manage\n");
    let runner = &fixture.system.runner;
    runner.print_next("container inspect", plain("running"));
    assert_eq!(fixture.ask(request()).await, HelperResponse::Done);
    let lines = runner.lines();
    let at = |words: &str| lines.iter().position(|line| line.contains(words));
    assert!(at("container stop abc123") < at("container start abc123"));
    assert!(at("container stop abc123").is_some());
    assert!(!ran(&fixture, "container restart"));

    // Nothing is started when the stop fails.
    let fixture = ready("manage\n");
    let runner = &fixture.system.runner;
    runner.print_next("container inspect", plain("running"));
    runner.fail_next("container stop", Some(125));
    assert_eq!(
        fixture.ask(request()).await,
        refused(HelperFailure::CommandFailed)
    );
    assert!(!ran(&fixture, "container start"));
}

#[tokio::test]
async fn a_way_in_that_only_views_changes_nothing() {
    let fixture = full();
    let answer = fixture
        .ask(request(ContainerAction::Stop, ManagementLevel::View))
        .await;
    assert_eq!(answer, refused(HelperFailure::LevelTooLow));
    assert_eq!(fixture.system.runner.lines().len(), 0);
}

#[tokio::test]
async fn an_engine_that_is_not_installed_is_not_acted_on() {
    for engine in [Engine::Docker, Engine::Podman] {
        let fixture = full();
        std::fs::remove_file(&fixture.system.paths.docker).unwrap();
        std::fs::remove_file(&fixture.system.paths.podman).unwrap();
        let answer = fixture
            .ask(HelperRequest::ContainerAction {
                engine,
                target: ActionTarget::Container,
                name: "web".parse().unwrap(),
                action: ContainerAction::Stop,
                ceiling: ManagementLevel::Full,
            })
            .await;
        assert_eq!(answer, refused(HelperFailure::NotInstalled));
        assert_eq!(fixture.system.runner.lines().len(), 0);
    }
}

#[tokio::test]
async fn a_spec_that_asks_for_the_hosts_network_by_name_runs_nothing() {
    let container = create(
        spec(|spec| spec.network = Some("host".parse().unwrap())),
        ManagementLevel::Full,
    );
    let pod = HelperRequest::CreatePod {
        spec: Box::new(serde_json::from_value(json!({"name": "shop", "network": "host"})).unwrap()),
        ceiling: ManagementLevel::Full,
    };
    for request in [container, pod] {
        let fixture = full();
        assert_eq!(
            fixture.ask(request).await,
            refused(HelperFailure::CommandFailed)
        );
        assert_eq!(fixture.system.runner.lines().len(), 0);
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
    assert_eq!(container.host_access.len(), 0);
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
        .map(|second| {
            [
                "1970-01-01T00:00:",
                &format!("{second:02}Z "),
                &message,
                "\n",
            ]
            .concat()
        })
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
        ("2024x01-01T00:00:00Z", None),
        ("2024-01x01T00:00:00Z", None),
        ("2024-01-01 00:00:00Z", None),
        ("2024-01-01T00x00:00Z", None),
        ("2024-01-01T00:00x00Z", None),
        ("20a4-01-01T00:00:00Z", None),
        ("2024-00-01T00:00:00Z", None),
        ("2024-01-00T00:00:00Z", None),
        ("2024-01-32T00:00:00Z", None),
        ("2024-01-01T00:00:0", None),
        ("2024-01-01T00:00:00*07:00", None),
        ("2024-01-01T00:00:00+aa:00", None),
        ("2024-01-01T00:00:00+07:aa", None),
    ] {
        assert_eq!(microseconds(text), micros, "{text}");
    }
}

fn spec(change: impl FnOnce(&mut ContainerSpec)) -> ContainerSpec {
    let mut spec: ContainerSpec = serde_json::from_value(json!({
        "name": "web",
        "image": "docker.io/library/nginx:1.27",
    }))
    .unwrap();
    change(&mut spec);
    spec
}

fn create(spec: ContainerSpec, ceiling: ManagementLevel) -> HelperRequest {
    HelperRequest::CreateContainer {
        engine: Engine::Docker,
        spec: Box::new(spec),
        ceiling,
    }
}

/// Answers the creation of `spec`, where `docker` first knows no container
/// of the name and then inspects the new one as `made`.
async fn make(fixture: &Fixture, spec: ContainerSpec, made: String) -> HelperResponse {
    let runner = &fixture.system.runner;
    runner.fail_next("container inspect", Some(1));
    runner.print_next("container inspect", "");
    runner.print_next("container inspect", made);
    fixture.ask(create(spec, ManagementLevel::Full)).await
}

fn created() -> HelperResponse {
    HelperResponse::Created {
        id: "abc123".to_owned(),
    }
}

#[tokio::test]
async fn a_service_of_a_stack_is_known_by_its_name() {
    let fixture = ready("manage\n");
    let spec = spec(|spec| {
        spec.network = Some("shop".parse().unwrap());
        spec.alias = Some("db".parse().unwrap());
    });
    assert_eq!(make(&fixture, spec, plain("created")).await, created());
    assert!(ran(&fixture, "--network=shop --network-alias=db"));
}

#[tokio::test]
async fn a_container_is_created_and_started_without_values_on_argv() {
    let fixture = ready("manage\n");
    let spec = spec(|spec| {
        spec.env = vec![rakitra_ipc::EnvPair {
            name: "TOKEN".parse().unwrap(),
            value: "hunter2".to_owned().into(),
        }];
        spec.ports = serde_json::from_value(json!([{"host": 8080, "container": 80}])).unwrap();
        spec.args = vec!["--debug".to_owned()];
    });
    assert_eq!(make(&fixture, spec, plain("created")).await, created());
    assert!(ran(&fixture, "--publish=127.0.0.1:8080:80/tcp"));
    assert!(ran(&fixture, "--security-opt=no-new-privileges"));
    assert!(ran(
        &fixture,
        "--env=TOKEN docker.io/library/nginx:1.27 --debug"
    ));
    assert!(ran(&fixture, "start abc123"));
    assert!(!ran(&fixture, "hunter2"));
    assert!(!format!("{:?}", fixture.system.runner.lines()).contains("hunter2"));
}

#[tokio::test]
async fn what_reaches_the_host_is_created_only_at_full() {
    let changes: [fn(&mut ContainerSpec); 5] = [
        |spec| spec.privileged = true,
        |spec| spec.host_network = true,
        |spec| spec.capabilities = vec!["NET_ADMIN".to_owned()],
        |spec| {
            spec.volumes =
                serde_json::from_value(json!([{"source": "/etc", "target": "/etc"}])).unwrap();
        },
        |spec| {
            spec.ports = serde_json::from_value(
                json!([{"address": "0.0.0.0", "host": 80, "container": 80}]),
            )
            .unwrap();
        },
    ];
    for change in changes {
        let fixture = ready("manage\n");
        let answer = fixture
            .ask(create(spec(change), ManagementLevel::Full))
            .await;
        assert_eq!(answer, refused(HelperFailure::ReachesHost));
        assert_eq!(fixture.system.runner.lines().len(), 0);
        // The public panel never acts at full.
        let fixture = full();
        let answer = fixture
            .ask(create(spec(change), ManagementLevel::Manage))
            .await;
        assert_eq!(answer, refused(HelperFailure::ReachesHost));
        assert_eq!(
            make(&full(), spec(change), plain("created")).await,
            created()
        );
    }
}

#[tokio::test]
async fn a_name_of_rakitra_is_not_taken_or_joined() {
    let changes: [fn(&mut ContainerSpec); 3] = [
        |spec| spec.name = "rakitra-web".parse().unwrap(),
        |spec| spec.network = Some("rakitra-web".parse().unwrap()),
        |spec| {
            spec.volumes =
                serde_json::from_value(json!([{"source": "rakitra-web", "target": "/data"}]))
                    .unwrap();
        },
    ];
    for change in changes {
        let fixture = full();
        let answer = fixture
            .ask(create(spec(change), ManagementLevel::Full))
            .await;
        assert_eq!(answer, refused(HelperFailure::Protected));
        assert_eq!(fixture.system.runner.lines().len(), 0);
    }
}

#[tokio::test]
async fn what_turns_out_to_reach_the_host_is_removed_again() {
    let fixture = ready("manage\n");
    let made = inspected(
        "/web",
        "created",
        &json!({"NetworkMode": "host"}),
        &json!({}),
    );
    let answer = make(&fixture, spec(|_| {}), made).await;
    assert_eq!(answer, refused(HelperFailure::ReachesHost));
    assert!(ran(&fixture, "rm --force abc123"));
    assert!(!ran(&fixture, "start abc123"));
}

#[tokio::test]
async fn a_taken_name_is_refused() {
    let fixture = ready("manage\n");
    fixture
        .system
        .runner
        .print_next("container inspect", plain("exited"));
    let answer = fixture
        .ask(create(spec(|_| {}), ManagementLevel::Full))
        .await;
    assert_eq!(answer, refused(HelperFailure::InUse));
    assert!(!ran(&fixture, " create --name="));
}

fn open_terminal(ceiling: ManagementLevel) -> HelperRequest {
    HelperRequest::OpenTerminal {
        engine: Engine::Docker,
        name: "web".parse().unwrap(),
        size: TerminalSize::new(24, 80).unwrap(),
        ceiling,
    }
}

async fn terminal(fixture: &Fixture, output: String) -> HelperResponse {
    fixture
        .system
        .runner
        .print_next("container inspect", output);
    fixture.ask(open_terminal(ManagementLevel::Full)).await
}

#[tokio::test]
async fn a_terminal_carries_bytes_both_ways_and_ends_with_the_client() {
    let fixture = ready("manage\n");
    let HelperResponse::Terminal { session } = terminal(&fixture, plain("running")).await else {
        panic!("no terminal");
    };
    assert!(ran(
        &fixture,
        "exec --interactive --tty --env RAKITRA_TERMINAL="
    ));
    let mut program = fixture.system.runner.attached.lock().unwrap().remove(0);

    program.write_all(b"ready").unwrap();
    let answer = fixture.ask(HelperRequest::ReadTerminal { session }).await;
    assert_eq!(
        answer,
        HelperResponse::TerminalOutput {
            data: TerminalData::new(b"ready".to_vec()).unwrap(),
            closed: false
        }
    );

    let typed = HelperRequest::WriteTerminal {
        session,
        data: TerminalData::new(b"ls\n".to_vec()).unwrap(),
        size: Some(TerminalSize::new(30, 100).unwrap()),
    };
    assert_eq!(fixture.ask(typed).await, HelperResponse::Done);
    let mut line = [0; 16];
    let length = program.read(&mut line).unwrap();
    assert_eq!(&line[..length], b"ls\n");

    assert_eq!(
        fixture.ask(HelperRequest::CloseTerminal { session }).await,
        HelperResponse::Done
    );
    assert_eq!(
        *fixture.system.runner.signals.lock().unwrap(),
        ["winch", "kill"]
    );
    assert_eq!(
        fixture.ask(HelperRequest::ReadTerminal { session }).await,
        refused(HelperFailure::NotFound)
    );
}

#[tokio::test]
async fn a_terminal_needs_the_level_and_not_one_of_rakitras() {
    let fixture = ready("view\n");
    assert_eq!(
        fixture.ask(open_terminal(ManagementLevel::Full)).await,
        refused(HelperFailure::LevelTooLow)
    );

    let fixture = ready("manage\n");
    let own = inspected("/rakitra-web-1", "running", &json!({}), &json!({}));
    assert_eq!(
        terminal(&fixture, own).await,
        refused(HelperFailure::Protected)
    );
    let host = inspected("/web", "running", &json!({"Privileged": true}), &json!({}));
    assert_eq!(
        terminal(&fixture, host).await,
        refused(HelperFailure::ReachesHost)
    );
    assert!(fixture.system.runner.attached.lock().unwrap().is_empty());
}

#[tokio::test]
async fn only_so_many_terminals_are_open_and_a_lowered_level_ends_one() {
    let fixture = ready("manage\n");
    let mut first = None;
    for _ in 0..terminal::MAX_TERMINALS {
        let HelperResponse::Terminal { session } = terminal(&fixture, plain("running")).await
        else {
            panic!("no terminal");
        };
        first.get_or_insert(session);
    }
    assert_eq!(
        terminal(&fixture, plain("running")).await,
        refused(HelperFailure::InUse)
    );
    std::fs::write(&fixture.system.paths.level, "view\n").unwrap();
    let session = first.unwrap();
    assert_eq!(
        fixture.ask(HelperRequest::ReadTerminal { session }).await,
        refused(HelperFailure::LevelTooLow)
    );
}

fn control(name: &str, action: UnitAction, ceiling: ManagementLevel) -> HelperRequest {
    HelperRequest::ControlService {
        name: name.parse().unwrap(),
        action,
        ceiling,
    }
}

#[tokio::test]
async fn native_services_need_the_full_level() {
    let fixture = ready("manage\n");
    let request = control("nginx", UnitAction::Stop, ManagementLevel::Full);
    assert_eq!(
        fixture.ask(request).await,
        HelperResponse::Failed {
            reason: HelperFailure::LevelTooLow
        }
    );
    assert!(!ran(&fixture, "systemctl"));
}

#[tokio::test]
async fn a_service_is_judged_by_what_its_name_stands_for() {
    let fixture = full();
    fixture.system.runner.print_next(
        "show",
        "Id=ssh.service\nNames=ssh.service sshd.service\nLoadState=loaded\n",
    );
    let request = control("remote-login", UnitAction::Stop, ManagementLevel::Full);
    assert_eq!(
        fixture.ask(request).await,
        HelperResponse::Failed {
            reason: HelperFailure::Protected
        }
    );
    assert!(!ran(&fixture, "stop"));
}

async fn access_of(fixture: &Fixture, engine: Engine, output: String) -> Vec<String> {
    fixture
        .system
        .runner
        .print_next("container inspect", output);
    let answer = fixture
        .ask(HelperRequest::InspectContainer {
            engine,
            name: "web".parse().unwrap(),
        })
        .await;
    let HelperResponse::Inspected { container } = answer else {
        panic!("not inspected: {answer:?}");
    };
    container.host_access
}

#[tokio::test]
async fn every_way_to_the_host_is_named() {
    let host = json!({
        "Privileged": true,
        "CapAdd": ["SYS_ADMIN"],
        "DeviceRequests": [{}],
        "SecurityOpt": ["no-new-privileges", "seccomp=unconfined"],
        "VolumesFrom": ["other"],
        "PublishAllPorts": true,
        "NetworkMode": "host",
        "PidMode": "container:/bad name",
        "CgroupMode": "host",
        "PortBindings": {
            "80/tcp": [{"HostIp": "0.0.0.0", "HostPort": "80"}],
            "81/tcp": [{"HostIp": "127.0.0.1", "HostPort": "81"}],
            "82/tcp": null,
        },
    });
    let output = json!([{
        "Id": "abc123",
        "Name": "/web",
        "Image": "sha256:0",
        "HostConfig": host,
        "Mounts": [
            {"Type": "tmpfs"},
            {"Type": "npipe"},
            {"Type": "volume", "Name": "bad name", "Destination": "/a"},
        ],
    }])
    .to_string();

    let access = access_of(&full(), Engine::Docker, output).await;

    for way in [
        "privileged",
        "capability SYS_ADMIN",
        "host devices",
        "security option seccomp=unconfined",
        "volumes of another container",
        "every port published",
        "network namespace host",
        "PID namespace of another container",
        "cgroup namespace host",
        "port 80 published beyond 127.0.0.1",
        "mount of type npipe",
        "volume bad name with a driver or options",
    ] {
        assert!(access.iter().any(|found| found == way), "{way}: {access:?}");
    }
    assert_eq!(access.len(), 12, "{access:?}");
}

#[tokio::test]
async fn a_namespace_shared_with_a_private_one_is_no_host_access() {
    let shared = inspected(
        "/web",
        "running",
        &json!({"NetworkMode": "container:infra"}),
        &json!({}),
    );
    let fixture = full();
    fixture
        .system
        .runner
        .print_next("container inspect web", shared);
    fixture
        .system
        .runner
        .print_next("container inspect infra", plain("running"));

    let answer = fixture
        .ask(HelperRequest::InspectContainer {
            engine: Engine::Docker,
            name: "web".parse().unwrap(),
        })
        .await;

    let HelperResponse::Inspected { container } = answer else {
        panic!("not inspected: {answer:?}");
    };
    assert_eq!(container.host_access.len(), 0);
}

#[tokio::test]
async fn an_answer_that_is_not_one_object_with_a_usable_id_is_refused() {
    for output in [
        "not json".to_owned(),
        "[]".to_owned(),
        json!([{"Id": "--all"}]).to_string(),
        json!({"Id": 7}).to_string(),
    ] {
        let fixture = full();
        let answer = act_on(
            &fixture,
            output,
            ContainerAction::Stop,
            ManagementLevel::Full,
        )
        .await;
        assert_eq!(answer, refused(HelperFailure::CommandFailed));
    }
}

fn pod_stop(engine: Engine) -> HelperRequest {
    HelperRequest::ContainerAction {
        engine,
        target: ActionTarget::Pod,
        name: "web".parse().unwrap(),
        action: ContainerAction::Stop,
        ceiling: ManagementLevel::Full,
    }
}

#[tokio::test]
async fn a_pod_is_acted_on_only_when_all_of_it_is_the_owners() {
    let pod = |name: &str, id: &str, members: Vec<Value>| {
        json!({"Name": name, "Id": id, "Containers": members}).to_string()
    };
    let one_member = || vec![json!({"Id": "abc123"})];
    for (output, reason) in [
        (
            pod("rakitra-web", "p1", one_member()),
            HelperFailure::Protected,
        ),
        (
            pod(
                "web",
                "p1",
                (0..=MAX_POD_CONTAINERS)
                    .map(|_| json!({"Id": "abc123"}))
                    .collect(),
            ),
            HelperFailure::TooLarge,
        ),
        (
            pod("web", "p1", vec![json!({"Id": "--all"})]),
            HelperFailure::CommandFailed,
        ),
        (
            pod("web", "--all", one_member()),
            HelperFailure::CommandFailed,
        ),
    ] {
        let fixture = full();
        fixture.system.runner.print_next("pod inspect", output);
        fixture
            .system
            .runner
            .print_next("container inspect", plain("running"));
        assert_eq!(fixture.ask(pod_stop(Engine::Podman)).await, refused(reason));
    }

    let fixture = full();
    fixture
        .system
        .runner
        .print_next("pod inspect", pod("web", "p1", one_member()));
    fixture
        .system
        .runner
        .print_next("container inspect", plain("running"));
    assert_eq!(
        fixture.ask(pod_stop(Engine::Podman)).await,
        HelperResponse::Done
    );
    assert!(ran(&fixture, "pod stop p1"));
    assert_eq!(
        full().ask(pod_stop(Engine::Docker)).await,
        refused(HelperFailure::NotFound)
    );
}

#[tokio::test]
async fn what_a_container_uses_is_read_from_either_engine() {
    for (engine, stats, processes) in [
        (
            Engine::Docker,
            json!({"CPUPerc": "1%", "MemUsage": "2MB", "PIDs": "3"}),
            "3",
        ),
        (
            Engine::Podman,
            json!([{"cpu_percent": "1%", "mem_usage": "2MB", "pids": 4}]),
            "4",
        ),
        (Engine::Podman, json!([{"cpu_percent": "1%"}]), ""),
    ] {
        let fixture = ready("view\n");
        fixture
            .system
            .runner
            .print_next("container inspect", plain("running"));
        fixture.system.runner.print_next("stats", stats.to_string());

        let answer = fixture
            .ask(HelperRequest::ContainerUsage {
                engine,
                name: "web".parse().unwrap(),
            })
            .await;

        let HelperResponse::Usage { usage } = answer else {
            panic!("no usage: {answer:?}");
        };
        assert_eq!(
            (usage.cpu.as_str(), usage.processes.as_str()),
            ("1%", processes)
        );
    }
}

#[test]
fn a_log_line_without_a_time_is_left_out() {
    assert!(log_line(b"no-time message").is_none());
    assert!(log_line(b"").is_none());
    let bare = log_line(b"1970-01-01T00:00:01Z").unwrap();
    assert_eq!((bare.time, bare.message.as_str()), (1_000_000, ""));
    let cleaned = log_line(b"1970-01-01T00:00:00.5+00:00 a\tb\x1b").unwrap();
    assert_eq!((cleaned.time, cleaned.message.as_str()), (500_000, "a\tb"));
}

#[tokio::test]
async fn an_engine_command_that_fails_is_never_reported_as_done() {
    for after in 0..3 {
        let fixture = full();
        fixture
            .system
            .runner
            .print_next("container inspect", plain("exited"));
        fixture.system.runner.fail_after("", after, Some(1));

        let answer = fixture
            .ask(request(ContainerAction::Remove, ManagementLevel::Full))
            .await;

        if after < 2 {
            assert!(
                matches!(answer, HelperResponse::Failed { .. }),
                "{after}: {answer:?}"
            );
        }
    }
}

fn create_pod(spec: &Value, ceiling: ManagementLevel) -> HelperRequest {
    HelperRequest::CreatePod {
        spec: serde_json::from_value(spec.clone()).unwrap(),
        ceiling,
    }
}

#[tokio::test]
async fn nothing_is_created_through_a_way_in_that_only_views() {
    for request in [
        create(spec(|_| {}), ManagementLevel::View),
        create_pod(&json!({"name": "web"}), ManagementLevel::View),
    ] {
        let fixture = full();
        assert_eq!(
            fixture.ask(request).await,
            refused(HelperFailure::LevelTooLow)
        );
        assert_eq!(fixture.system.runner.lines().len(), 0);
    }
}

#[tokio::test]
async fn every_choice_of_a_spec_reaches_the_engine() {
    for (restart, flag) in [
        ("no", "--restart=no"),
        ("on_failure", "--restart=on-failure"),
        ("unless_stopped", "--restart=unless-stopped"),
        ("always", "--restart=always"),
    ] {
        let mut fixture = full();
        fixture.system.init = crate::manager::Init::OpenRc;
        let spec = spec(|spec| {
            spec.restart = serde_json::from_value(json!(restart)).unwrap();
            spec.ports = serde_json::from_value(
                json!([{"address": "::1", "host": 53, "container": 53, "protocol": "udp"}]),
            )
            .unwrap();
            spec.volumes = serde_json::from_value(
                json!([{"source": "data", "target": "/data", "read_only": true}]),
            )
            .unwrap();
            spec.memory_mib = Some(64);
            spec.items =
                serde_json::from_value(json!([{"kind": "secret", "name": "key"}])).unwrap();
        });
        assert_eq!(make(&fixture, spec, plain("created")).await, created());
        assert!(ran(&fixture, flag), "{flag}");
        assert!(ran(&fixture, "--publish=[::1]:53:53/udp"));
        assert!(ran(&fixture, "--volume=data:/data:ro"));
        assert!(ran(&fixture, "--memory=64m"));
        assert!(ran(&fixture, "destination=/run/secrets/key,readonly"));
        // Only systemd takes the logs into its journal.
        assert!(!ran(&fixture, "--log-driver"));
    }
}

#[tokio::test]
async fn an_image_the_server_lacks_is_pulled_first() {
    let fixture = full();
    fixture.system.runner.fail_next("image inspect", Some(1));
    assert_eq!(
        make(&fixture, spec(|_| {}), plain("created")).await,
        created()
    );
    assert!(ran(&fixture, "pull docker.io/library/nginx:1.27"));
}

#[tokio::test]
async fn what_fails_while_creating_leaves_nothing_behind() {
    let fixture = full();
    let items = fixture.system.paths.items.join("web/secrets");
    std::fs::create_dir_all(&items).unwrap();
    fixture.system.runner.fail_next(" create --name=", Some(1));
    let answer = make(&fixture, spec(|_| {}), plain("created")).await;
    assert_eq!(answer, refused(HelperFailure::CommandFailed));
    assert!(!fixture.system.paths.items.join("web").exists());

    let fixture = full();
    fixture.system.runner.fail_next("start abc123", Some(1));
    let answer = make(&fixture, spec(|_| {}), plain("created")).await;
    assert_eq!(answer, refused(HelperFailure::CommandFailed));
    assert!(ran(&fixture, "rm --force abc123"));
}

fn made_pod(members: &[&str]) -> String {
    let members: Vec<Value> = members.iter().map(|id| json!({"Id": id})).collect();
    json!({"Name": "web", "Id": "p1", "Containers": members}).to_string()
}

#[tokio::test]
async fn a_pod_is_made_with_its_ports_and_network() {
    for level in ["manage\n", "full"] {
        let fixture = if level == "full" {
            full()
        } else {
            ready(level)
        };
        let runner = &fixture.system.runner;
        runner.print_next("pod inspect", made_pod(&["abc123"]));
        runner.print_next("container inspect", plain("created"));
        let spec = json!({
            "name": "web",
            "network": "shop",
            "ports": [{"host": 8080, "container": 80}],
        });
        let answer = fixture.ask(create_pod(&spec, ManagementLevel::Full)).await;
        assert_eq!(
            answer,
            HelperResponse::Created {
                id: "p1".to_owned()
            }
        );
        assert!(ran(&fixture, "pod create --name=web"));
        assert!(ran(
            &fixture,
            "--network=shop --publish=127.0.0.1:8080:80/tcp"
        ));
    }
}

#[tokio::test]
async fn a_pod_that_reaches_the_host_is_not_left_behind() {
    let open =
        json!({"name": "web", "ports": [{"address": "0.0.0.0", "host": 80, "container": 80}]});
    let fixture = ready("manage\n");
    let answer = fixture.ask(create_pod(&open, ManagementLevel::Full)).await;
    assert_eq!(answer, refused(HelperFailure::ReachesHost));
    assert_eq!(fixture.system.runner.lines().len(), 0);

    let host = json!({"NetworkMode": "host"});
    let fixture = ready("manage\n");
    let runner = &fixture.system.runner;
    runner.print_next("pod inspect", made_pod(&["abc123"]));
    runner.print_next(
        "container inspect",
        inspected("/web", "created", &host, &json!({})),
    );
    let spec = json!({"name": "web"});
    let answer = fixture.ask(create_pod(&spec, ManagementLevel::Full)).await;
    assert_eq!(answer, refused(HelperFailure::ReachesHost));
    assert!(ran(&fixture, "pod rm --force p1"));
}

#[tokio::test]
async fn a_container_joins_a_pod_only_when_the_pod_keeps_to_itself() {
    let join = |spec: &mut ContainerSpec| spec.pod = Some("web".parse().unwrap());
    let host = json!({"NetworkMode": "host"});
    for (made, expected) in [
        (
            inspected("/other", "running", &host, &json!({})),
            refused(HelperFailure::ReachesHost),
        ),
        (plain("running"), created()),
    ] {
        let fixture = ready("manage\n");
        let request = HelperRequest::CreateContainer {
            engine: Engine::Podman,
            spec: Box::new(spec(join)),
            ceiling: ManagementLevel::Full,
        };
        let runner = &fixture.system.runner;
        runner.print_next("pod inspect", made_pod(&["abc123"]));
        runner.print_next("container inspect", made);
        // The second run looks for a container of the new name.
        runner.fail_after("container inspect", 1, Some(1));
        runner.print_next("container inspect", "");
        runner.print_next("container inspect", plain("created"));
        assert_eq!(fixture.ask(request).await, expected);
    }
}

fn session_of(answer: HelperResponse) -> rakitra_core::RequestId {
    match answer {
        HelperResponse::Terminal { session } => session,
        answer => panic!("{answer:?}"),
    }
}

fn typed(session: rakitra_core::RequestId, data: Vec<u8>) -> HelperRequest {
    HelperRequest::WriteTerminal {
        session,
        data: TerminalData::new(data).unwrap(),
        size: None,
    }
}

#[tokio::test]
async fn a_terminal_into_what_reaches_the_host_needs_full_for_as_long_as_it_lives() {
    let fixture = full();
    fixture.system.runner.print_next(
        "container inspect",
        inspected("/web", "running", &json!({"Privileged": true}), &json!({})),
    );
    let view = fixture.ask(open_terminal(ManagementLevel::View)).await;
    assert_eq!(view, refused(HelperFailure::LevelTooLow));
    let session = session_of(fixture.ask(open_terminal(ManagementLevel::Full)).await);

    std::fs::write(&fixture.system.paths.level, "manage\n").unwrap();
    assert_eq!(
        fixture.ask(typed(session, b"x".to_vec())).await,
        refused(HelperFailure::LevelTooLow)
    );
}

#[tokio::test(start_paused = true)]
async fn a_terminal_whose_program_left_says_it_is_closed() {
    let fixture = ready("manage\n");
    let session = session_of(terminal(&fixture, plain("running")).await);

    // Nothing printed yet, and nothing typed.
    let quiet = fixture.ask(HelperRequest::ReadTerminal { session }).await;
    assert_eq!(
        quiet,
        HelperResponse::TerminalOutput {
            data: TerminalData::new(Vec::new()).unwrap(),
            closed: false
        }
    );
    assert_eq!(
        fixture.ask(typed(session, Vec::new())).await,
        HelperResponse::Done
    );

    drop(fixture.system.runner.attached.lock().unwrap().remove(0));
    let left = fixture.ask(HelperRequest::ReadTerminal { session }).await;
    assert_eq!(
        left,
        HelperResponse::TerminalOutput {
            data: TerminalData::new(Vec::new()).unwrap(),
            closed: true
        }
    );
    // Closing what has ended is no error.
    assert_eq!(
        fixture.ask(HelperRequest::CloseTerminal { session }).await,
        HelperResponse::Done
    );
}

#[tokio::test(start_paused = true)]
async fn a_program_that_reads_nothing_does_not_hold_the_writer() {
    let fixture = ready("manage\n");
    let session = session_of(terminal(&fixture, plain("running")).await);
    let chunk = vec![b'\n'; rakitra_ipc::MAX_TERMINAL_CHUNK];
    let mut answer = HelperResponse::Done;
    for _ in 0..256 {
        answer = fixture.ask(typed(session, chunk.clone())).await;
        if answer != HelperResponse::Done {
            break;
        }
    }
    assert_eq!(answer, refused(HelperFailure::TimedOut));
}

#[tokio::test(start_paused = true)]
async fn a_terminal_nobody_reads_is_ended_with_what_it_left_running() {
    let fixture = ready("manage\n");
    let closed = session_of(terminal(&fixture, plain("running")).await);
    fixture
        .ask(HelperRequest::CloseTerminal { session: closed })
        .await;
    let session = session_of(terminal(&fixture, plain("running")).await);
    // A process that carries the marker and is already gone.
    let line = fixture.system.runner.lines().pop().unwrap_or_default();
    let exec = fixture
        .system
        .runner
        .lines()
        .into_iter()
        .rfind(|line| line.contains("RAKITRA_TERMINAL="))
        .unwrap_or(line);
    let marker = exec
        .split_whitespace()
        .find(|word| word.starts_with("RAKITRA_TERMINAL="))
        .unwrap()
        .to_owned();
    let process = fixture.system.paths.proc.join(i32::MAX.to_string());
    std::fs::create_dir_all(&process).unwrap();
    std::fs::write(process.join("environ"), &marker).unwrap();
    // Neither a name that is no number nor the first process is killed.
    for name in ["self", "1"] {
        let other = fixture.system.paths.proc.join(name);
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("environ"), &marker).unwrap();
    }

    tokio::time::sleep(std::time::Duration::from_secs(66)).await;

    assert_eq!(
        fixture.ask(HelperRequest::ReadTerminal { session }).await,
        refused(HelperFailure::NotFound)
    );
    assert_eq!(
        *fixture.system.runner.signals.lock().unwrap(),
        ["kill", "kill"]
    );
}

#[tokio::test]
async fn a_container_request_survives_only_the_failures_that_answer_a_question() {
    let container = |state: &'static str| {
        move || {
            let fixture = full();
            fixture
                .system
                .runner
                .print_next("container inspect", plain(state));
            fixture
        }
    };
    let name = || "web".parse().unwrap();
    let cases: Vec<(&str, Vec<String>)> = vec![
        (
            "start",
            tolerated(container("exited"), || {
                request(ContainerAction::Start, ManagementLevel::Full)
            })
            .await,
        ),
        (
            "stop",
            tolerated(container("running"), || {
                request(ContainerAction::Stop, ManagementLevel::Full)
            })
            .await,
        ),
        (
            "usage",
            tolerated(
                || {
                    let fixture = container("running")();
                    fixture.system.runner.print_next(
                        "stats",
                        r#"[{"CPUPerc":"1%","MemUsage":"1MiB","PIDs":"1"}]"#,
                    );
                    fixture
                },
                || HelperRequest::ContainerUsage {
                    engine: Engine::Docker,
                    name: name(),
                },
            )
            .await,
        ),
        (
            "create",
            tolerated(
                || {
                    let fixture = full();
                    let runner = &fixture.system.runner;
                    runner.print_next("container inspect", "");
                    runner.print_next("container inspect", plain("created"));
                    fixture
                },
                || create(spec(|_| {}), ManagementLevel::Full),
            )
            .await,
        ),
        (
            "pod",
            tolerated(
                || {
                    let fixture = full();
                    fixture.system.runner.print_next("pod inspect", "");
                    fixture
                },
                || create_pod(&json!({"name": "web"}), ManagementLevel::Full),
            )
            .await,
        ),
    ];
    // A container that cannot be inspected is one that does not exist yet,
    // and an image that cannot be inspected is pulled.
    for (case, survived) in cases {
        let expected: &[&str] = match case {
            "create" => &["container inspect", "image inspect"],
            _ => &[],
        };
        assert_eq!(survived, expected, "{case}");
    }
}

/// Requests about what the server holds, each after the one command it has
/// to read an answer from.
fn server_requests() -> Vec<(&'static str, &'static str, String, HelperRequest)> {
    let name = || "web".parse().unwrap();
    let engine = Engine::Docker;
    let nginx = || "docker.io/library/nginx:1".to_owned();
    let image = json!([{"RepoTags": [nginx()], "Config": {"Labels": {}}}]).to_string();
    vec![
        (
            "inspect",
            "container inspect",
            plain("running"),
            HelperRequest::InspectContainer {
                engine,
                name: name(),
            },
        ),
        (
            "logs",
            "container inspect",
            plain("running"),
            HelperRequest::ContainerLogs {
                engine,
                name: name(),
                lines: 10,
            },
        ),
        (
            "remove image",
            "image inspect",
            image.clone(),
            HelperRequest::RemoveServerImage {
                engine,
                image: nginx().try_into().unwrap(),
            },
        ),
        (
            "tag",
            "image inspect",
            image,
            HelperRequest::TagServerImage {
                engine,
                source: nginx().try_into().unwrap(),
                target: "docker.io/library/web:2".parse().unwrap(),
            },
        ),
        (
            "prune images",
            "image ls",
            String::new(),
            HelperRequest::PruneServerImages { engine },
        ),
        (
            "prune volumes",
            "volume ls",
            "data\n".to_owned(),
            HelperRequest::PruneVolumes { engine },
        ),
        (
            "prune networks",
            "network ls",
            "shop\n".to_owned(),
            HelperRequest::PruneNetworks { engine },
        ),
        (
            "services",
            "list-unit-files",
            "nginx.service enabled enabled\n".to_owned(),
            HelperRequest::ListServices {
                offset: 0,
                ceiling: ManagementLevel::Full,
            },
        ),
        (
            "service",
            "show",
            "Id=nginx.service\nNames=nginx.service\nLoadState=loaded\n".to_owned(),
            control("nginx", UnitAction::Restart, ManagementLevel::Full),
        ),
        (
            "service logs",
            "show",
            "Id=nginx.service\nNames=nginx.service\nLoadState=loaded\n".to_owned(),
            HelperRequest::ServiceLogs {
                name: "nginx".parse().unwrap(),
                lines: 10,
                ceiling: ManagementLevel::Full,
            },
        ),
    ]
}

#[tokio::test]
async fn a_server_request_survives_only_the_failures_that_answer_a_question() {
    let inspected = |matching: &'static str, output: String| {
        move || {
            let fixture = full();
            fixture.system.runner.print_next(matching, output.clone());
            fixture
        }
    };
    for (case, matching, output, request) in server_requests() {
        let survived = tolerated(inspected(matching, output), || request.clone()).await;
        // A network that cannot be inspected is left where it is.
        let expected: &[&str] = match case {
            "prune networks" => &["network inspect"],
            _ => &[],
        };
        assert_eq!(survived, expected, "{case}");
    }
}

#[test]
fn a_log_line_keeps_tabs_and_drops_other_controls() {
    let line = log_line(b"1970-01-01T00:00:01Z a\tb\x1b[0m\r").unwrap();

    assert_eq!(line.message, "a\tb[0m");
    assert!(log_line(b"yesterday it broke").is_none());
    assert_eq!(log_line(b"1970-01-01T00:00:01Z").unwrap().message, "");
}

#[tokio::test]
async fn a_long_log_line_is_cut_and_lines_without_a_time_are_left_out() {
    let fixture = ready("manage\n");
    let long = "y".repeat(200_000);
    fixture
        .system
        .runner
        .print_next("container inspect", plain("running"));
    fixture.system.runner.print_next(
        "logs",
        format!("no time here\n1970-01-01T00:00:01Z {long}\n"),
    );

    let answer = fixture
        .ask(HelperRequest::ContainerLogs {
            engine: Engine::Docker,
            name: "web".parse().unwrap(),
            lines: 5,
        })
        .await;

    let HelperResponse::ContainerLog { lines } = answer else {
        panic!("no log: {answer:?}");
    };
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].message.len(), MAX_MESSAGE);
}

#[tokio::test]
async fn its_own_items_a_plain_volume_and_a_user_network_do_not_reach_the_host() {
    let fixture = ready("manage\n");
    let source = fixture.system.paths.items.join("web/secrets/token");
    let output = json!([{
        "Id": "abc123",
        "Name": "/web",
        "State": {"Status": "exited"},
        "HostConfig": {"NetworkMode": "shop"},
        "Mounts": [
            {"Type": "bind", "Source": source, "Destination": "/run/secrets/token", "RW": false},
            {"Type": "volume", "Name": "data"},
            {"Type": "tmpfs"},
        ],
    }]);
    fixture.system.runner.print_next(
        "volume inspect",
        json!([{"Driver": "local", "Options": {}}]).to_string(),
    );

    let answer = act_on(
        &fixture,
        output.to_string(),
        ContainerAction::Start,
        ManagementLevel::Manage,
    )
    .await;

    assert!(
        !matches!(answer, HelperResponse::Failed { .. }),
        "{answer:?}"
    );
}

#[test]
fn podman_finds_the_programs_of_its_networks() {
    let path = |engine| {
        let command = command(engine, &["start", "web"]);
        let found = command.env.0.iter().find(|(name, _)| name == "PATH");
        found.map(|(_, value)| value.to_string())
    };

    let podman = path(Engine::Podman).unwrap();
    assert!(podman.split(':').any(|dir| dir == "/usr/sbin"), "{podman}");
    assert_eq!(path(Engine::Docker), None);
}

#[test]
fn only_roots_podman_leaves_the_sandbox_and_only_on_systemd() {
    let mut fixture = full();
    let start = || command(Engine::Podman, &["container", "start", "web"]);
    let moved = unsandboxed(&fixture.system, start());
    assert_eq!(moved.program, SYSTEMD_RUN);
    let end = ["--", PODMAN, "container", "start", "web"].map(OsString::from);
    assert!(moved.args.ends_with(&end), "{:?}", moved.args);
    let path = OsString::from(format!("--setenv=PATH={ROOT_PATH}"));
    assert!(moved.args.contains(&path), "{:?}", moved.args);
    let monitor_stays = OsString::from("--property=KillMode=process");
    assert!(moved.args.contains(&monitor_stays), "{:?}", moved.args);

    let docker = command(Engine::Docker, &["container", "start", "web"]);
    assert_ne!(unsandboxed(&fixture.system, docker).program, SYSTEMD_RUN);

    fixture.system.init = crate::manager::Init::OpenRc;
    assert_eq!(unsandboxed(&fixture.system, start()).program, PODMAN);
}

#[tokio::test]
async fn volumes_networks_and_item_files_change_from_manage_up() {
    let engine = Engine::Docker;
    let name = || "data".parse().unwrap();
    for request in [
        HelperRequest::CreateVolume {
            engine,
            name: name(),
        },
        HelperRequest::RemoveVolume {
            engine,
            name: name(),
        },
        HelperRequest::PruneVolumes { engine },
        HelperRequest::CreateNetwork {
            engine,
            name: name(),
            internal: false,
        },
        HelperRequest::RemoveNetwork {
            engine,
            name: name(),
        },
        HelperRequest::PruneNetworks { engine },
        HelperRequest::ContainerItems {
            engine,
            container: name(),
            items: Vec::new(),
        },
    ] {
        let fixture = ready("view\n");
        assert_eq!(
            fixture.ask(request).await,
            refused(HelperFailure::LevelTooLow)
        );
        assert_eq!(fixture.system.runner.lines().len(), 0);
    }
}
