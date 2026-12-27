//! What the owner does with images, registry logins, volumes, networks,
//! item files and native services (ADR 0050, 0052, 0053).

use rakitra_core::ServerItemKind;
use rakitra_ipc::helper::HelperRequest;
use rakitra_ipc::{ContainerItem, ItemBytes, ItemData, UnitAction};
use serde_json::json;

use super::tests::{full, ran, ready, refused};
use super::*;
use crate::manager::Init;
use crate::system::tests::Fixture;

const MANAGE: &str = "manage\n";

fn done() -> HelperResponse {
    HelperResponse::Done
}

fn image(tags: &[&str], labels: &Value) -> String {
    json!([{"RepoTags": tags, "Config": {"Labels": labels}}]).to_string()
}

fn pull(name: &str) -> HelperRequest {
    HelperRequest::PullServerImage {
        engine: Engine::Docker,
        image: name.parse().unwrap(),
    }
}

fn tag(source: &str, target: &str) -> HelperRequest {
    HelperRequest::TagServerImage {
        engine: Engine::Docker,
        source: source.to_owned().try_into().unwrap(),
        target: target.parse().unwrap(),
    }
}

fn push(name: &str) -> HelperRequest {
    HelperRequest::PushServerImage {
        engine: Engine::Podman,
        image: name.parse().unwrap(),
    }
}

fn remove_image(name: &str) -> HelperRequest {
    HelperRequest::RemoveServerImage {
        engine: Engine::Docker,
        image: name.to_owned().try_into().unwrap(),
    }
}

fn build(url: &str, branch: Option<&str>, name: &str) -> HelperRequest {
    HelperRequest::BuildServerImage {
        engine: Engine::Docker,
        url: url.parse().unwrap(),
        branch: branch.map(|branch| branch.parse().unwrap()),
        tag: name.parse().unwrap(),
    }
}

fn login(registry: &str) -> HelperRequest {
    HelperRequest::RegistryLogin {
        registry: registry.to_owned().try_into().unwrap(),
        username: "owner".to_owned().try_into().unwrap(),
        password: "hunter2".to_owned().try_into().unwrap(),
    }
}

fn logout(registry: &str) -> HelperRequest {
    HelperRequest::RegistryLogout {
        registry: registry.to_owned().try_into().unwrap(),
    }
}

async fn registries(fixture: &Fixture) -> Vec<String> {
    match fixture.ask(HelperRequest::Registries).await {
        HelperResponse::Registries { registries } => registries
            .iter()
            .map(|registry| registry.as_str().to_owned())
            .collect(),
        answer => panic!("{answer:?}"),
    }
}

fn logins_file(fixture: &Fixture) -> std::path::PathBuf {
    let level = &fixture.system.paths.level;
    level.parent().unwrap().join("registry/config.json")
}

#[tokio::test]
async fn images_change_from_manage_up() {
    for request in [
        pull("docker.io/library/nginx:1"),
        tag("docker.io/library/nginx:1", "docker.io/library/web:2"),
        push("docker.io/library/web:2"),
        remove_image("docker.io/library/web:2"),
        HelperRequest::PruneServerImages {
            engine: Engine::Docker,
        },
        build("https://example.com/a.git", None, "docker.io/library/web:2"),
        login("docker.io"),
        logout("docker.io"),
    ] {
        let fixture = ready("view\n");
        assert_eq!(
            fixture.ask(request).await,
            refused(HelperFailure::LevelTooLow)
        );
        assert_eq!(fixture.ran().len(), 0);
    }
}

#[tokio::test]
async fn an_image_is_pulled_tagged_pushed_and_removed() {
    let fixture = ready(MANAGE);
    assert_eq!(fixture.ask(pull("docker.io/library/nginx:1")).await, done());
    assert!(ran(&fixture, "pull docker.io/library/nginx:1"));
    for request in [
        tag("docker.io/library/nginx:1", "registry.example/web:2"),
        push("registry.example/web:2"),
        remove_image("docker.io/library/nginx:1"),
    ] {
        fixture.runner().print_next(
            "image inspect",
            image(&["docker.io/library/nginx:1"], &json!({})),
        );
        assert_eq!(fixture.ask(request).await, done());
    }
    assert!(ran(
        &fixture,
        "tag docker.io/library/nginx:1 registry.example/web:2"
    ));
    assert!(ran(&fixture, "push registry.example/web:2"));
    assert!(ran(&fixture, "rmi docker.io/library/nginx:1"));
    assert_eq!(
        fixture
            .ask(HelperRequest::PruneServerImages {
                engine: Engine::Docker
            })
            .await,
        done()
    );
    assert!(ran(&fixture, "image prune --force"));
}

#[tokio::test]
async fn an_image_rakitra_made_is_left_alone() {
    let ours = [
        (
            image(&["localhost/rakitra/web:3"], &json!({})),
            "abc123abc123",
        ),
        (image(&["rakitra-web:3"], &json!({})), "abc123abc123"),
        (
            image(&[], &json!({"io.rakitra.release": "3"})),
            "abc123abc123",
        ),
        (image(&[], &json!({})), "localhost/rakitra/web"),
    ];
    for (found, name) in ours {
        for request in [remove_image(name), tag(name, "docker.io/library/mine:1")] {
            let fixture = ready(MANAGE);
            fixture.runner().print_next("image inspect", found.clone());
            assert_eq!(
                fixture.ask(request).await,
                refused(HelperFailure::Protected)
            );
            assert!(!ran(&fixture, "rmi"));
            assert!(!ran(&fixture, " tag "));
        }
    }
    for request in [
        pull("localhost/rakitra/web:1"),
        tag("docker.io/library/nginx:1", "localhost/rakitra/web:1"),
        build("https://example.com/a.git", None, "localhost/rakitra/web:1"),
    ] {
        let fixture = ready(MANAGE);
        assert_eq!(
            fixture.ask(request).await,
            refused(HelperFailure::Protected)
        );
        assert_eq!(fixture.ran().len(), 0);
    }
}

#[tokio::test]
async fn an_image_in_use_stays_and_a_missing_one_is_not_found() {
    let fixture = ready(MANAGE);
    fixture.runner().print_next(
        "image inspect",
        image(&["docker.io/library/nginx:1"], &json!(null)),
    );
    fixture.runner().fail_next("rmi", Some(1));
    assert_eq!(
        fixture.ask(remove_image("docker.io/library/nginx:1")).await,
        refused(HelperFailure::InUse)
    );
    fixture.runner().fail_next("image inspect", Some(1));
    assert_eq!(
        fixture.ask(remove_image("docker.io/library/gone:1")).await,
        refused(HelperFailure::NotFound)
    );
}

#[tokio::test]
async fn an_image_is_built_from_a_repository() {
    let fixture = ready(MANAGE);
    let url = "https://example.com/a.git";
    assert_eq!(
        fixture
            .ask(build(url, None, "docker.io/library/web:1"))
            .await,
        done()
    );
    assert!(ran(
        &fixture,
        "--tag=docker.io/library/web:1 https://example.com/a.git"
    ));
    assert!(ran(&fixture, "--label=io.rakitra.managed=true"));
    assert_eq!(
        fixture
            .ask(build(url, Some("dev"), "docker.io/library/web:2"))
            .await,
        done()
    );
    assert!(ran(&fixture, "https://example.com/a.git#dev"));
    // Without `.git` the engine would take the URL for an archive.
    assert_eq!(
        fixture
            .ask(build(
                "https://example.com/a",
                Some("dev"),
                "docker.io/library/web:3"
            ))
            .await,
        refused(HelperFailure::CommandFailed)
    );
    fixture.runner().fail_next("build", Some(1));
    assert_eq!(
        fixture
            .ask(build(url, None, "docker.io/library/web:4"))
            .await,
        refused(HelperFailure::BuildFailed)
    );
}

#[tokio::test]
async fn a_login_is_kept_for_root_only_and_never_read_back() {
    use std::os::unix::fs::PermissionsExt as _;

    let fixture = ready(MANAGE);
    assert_eq!(registries(&fixture).await, Vec::<String>::new());
    assert_eq!(fixture.ask(login("docker.io")).await, done());
    assert_eq!(fixture.ask(login("registry.example")).await, done());
    assert_eq!(
        registries(&fixture).await,
        ["docker.io", "registry.example"]
    );
    let file = logins_file(&fixture);
    let mode = std::fs::metadata(&file).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.contains("https://index.docker.io/v1/"));
    assert!(!text.contains("hunter2"));
    // Each engine is given the file in its own way.
    assert_eq!(fixture.ask(pull("registry.example/a:1")).await, done());
    assert!(ran(&fixture, "--config="));
    fixture.runner().print_next(
        "image inspect",
        image(&["docker.io/library/a:1"], &json!({})),
    );
    assert_eq!(fixture.ask(push("docker.io/library/a:1")).await, done());
    assert!(ran(&fixture, "push --authfile="));
    assert!(!fixture.ran().iter().any(|line| line.contains("hunter2")));

    assert_eq!(fixture.ask(logout("docker.io")).await, done());
    assert_eq!(registries(&fixture).await, ["registry.example"]);
    assert_eq!(
        fixture.ask(logout("docker.io")).await,
        refused(HelperFailure::NotFound)
    );
}

#[tokio::test]
async fn only_so_many_logins_are_kept_and_a_damaged_file_is_not_replaced() {
    let fixture = ready(MANAGE);
    for index in 0..16 {
        let registry = format!("r{index}.example");
        assert_eq!(fixture.ask(login(&registry)).await, done());
    }
    assert_eq!(
        fixture.ask(login("one-more.example")).await,
        refused(HelperFailure::InUse)
    );
    // Signing in again replaces a login.
    assert_eq!(fixture.ask(login("r0.example")).await, done());

    std::fs::write(logins_file(&fixture), "not json").unwrap();
    for request in [
        login("registry.example"),
        logout("r0.example"),
        HelperRequest::Registries,
    ] {
        assert_eq!(fixture.ask(request).await, refused(HelperFailure::Io));
    }
    assert_eq!(
        std::fs::read_to_string(logins_file(&fixture)).unwrap(),
        "not json"
    );
}

fn create_volume(name: &str) -> HelperRequest {
    HelperRequest::CreateVolume {
        engine: Engine::Docker,
        name: name.parse().unwrap(),
    }
}

fn remove_volume(name: &str) -> HelperRequest {
    HelperRequest::RemoveVolume {
        engine: Engine::Docker,
        name: name.parse().unwrap(),
    }
}

fn create_network(name: &str, internal: bool) -> HelperRequest {
    HelperRequest::CreateNetwork {
        engine: Engine::Podman,
        name: name.parse().unwrap(),
        internal,
    }
}

fn remove_network(name: &str) -> HelperRequest {
    HelperRequest::RemoveNetwork {
        engine: Engine::Docker,
        name: name.parse().unwrap(),
    }
}

/// An engine that knows nothing by the name it is asked about.
fn free(fixture: &Fixture, words: &'static str) {
    fixture.runner().fail_next(words, Some(1));
}

#[tokio::test]
async fn a_volume_or_network_is_made_under_a_free_name() {
    let fixture = ready(MANAGE);
    free(&fixture, "volume inspect");
    assert_eq!(fixture.ask(create_volume("data")).await, done());
    assert!(ran(
        &fixture,
        "volume create --label=io.rakitra.managed=true data"
    ));
    for internal in [false, true] {
        free(&fixture, "network inspect");
        assert_eq!(fixture.ask(create_network("back", internal)).await, done());
    }
    assert!(ran(&fixture, "--internal back"));

    fixture
        .runner()
        .print_next("volume inspect", json!([{}]).to_string());
    assert_eq!(
        fixture.ask(create_volume("data")).await,
        refused(HelperFailure::InUse)
    );
    // An engine that cannot be asked is not an engine without the name.
    fixture.runner().fail_next("volume inspect", None);
    let answer = fixture.ask(create_volume("data")).await;
    assert_ne!(answer, done());
    free(&fixture, "network inspect");
    fixture.runner().fail_next("network create", Some(1));
    assert_eq!(
        fixture.ask(create_network("back", false)).await,
        refused(HelperFailure::CommandFailed)
    );
}

#[tokio::test]
async fn what_is_kept_is_neither_made_nor_removed() {
    let fixture = ready(MANAGE);
    for request in [
        create_volume("rakitra-web"),
        create_network("bridge", false),
        remove_volume("rakitra-web"),
        remove_network("podman"),
    ] {
        assert_eq!(
            fixture.ask(request).await,
            refused(HelperFailure::Protected)
        );
    }
    assert_eq!(fixture.ran().len(), 0);
    for (words, request) in [
        ("volume inspect", remove_volume("data")),
        ("network inspect", remove_network("back")),
    ] {
        // Podman writes `labels` in lower case for a network.
        fixture.runner().print_next(
            words,
            json!([{"labels": {"io.rakitra.app": "web"}}]).to_string(),
        );
        assert_eq!(
            fixture.ask(request).await,
            refused(HelperFailure::Protected)
        );
    }
    assert!(!ran(&fixture, " rm "));
}

#[tokio::test]
async fn what_is_in_use_stays() {
    let fixture = ready(MANAGE);
    for (words, request) in [
        ("volume inspect", remove_volume("data")),
        ("network inspect", remove_network("back")),
    ] {
        fixture.runner().print_next(words, json!([{}]).to_string());
        assert_eq!(fixture.ask(request.clone()).await, done());
        fixture.runner().print_next(words, json!([{}]).to_string());
        fixture.runner().fail_next(" rm ", Some(1));
        assert_eq!(fixture.ask(request).await, refused(HelperFailure::InUse));
    }
}

#[tokio::test]
async fn pruning_takes_only_what_nothing_needs() {
    let prune = HelperRequest::PruneVolumes {
        engine: Engine::Docker,
    };
    let anonymous = "a1".repeat(32);
    let listed = format!("{anonymous}\ndata\nrakitra-web\n--all\n");
    let fixture = ready(MANAGE);
    fixture.runner().print_next("volume ls", listed.clone());
    fixture
        .runner()
        .print_next("volume inspect", json!([{}]).to_string());
    assert_eq!(fixture.ask(prune.clone()).await, done());
    let removed: Vec<_> = fixture
        .ran()
        .into_iter()
        .filter(|line| line.contains(" rm "))
        .collect();
    assert_eq!(removed.len(), 1, "{removed:?}");
    assert!(removed[0].ends_with(&anonymous));

    // What is in use stays without failing the prune.
    fixture.runner().print_next("volume ls", listed.clone());
    fixture
        .runner()
        .print_next("volume inspect", json!([{}]).to_string());
    fixture.runner().fail_next(" rm ", Some(1));
    assert_eq!(fixture.ask(prune.clone()).await, done());

    // An engine that hangs does.
    fixture.runner().print_next("volume ls", listed);
    fixture.runner().fail_next("volume inspect", None);
    assert_ne!(fixture.ask(prune).await, done());

    fixture.runner().print_next("network ls", "bridge\nback\n");
    fixture
        .runner()
        .print_next("network inspect", json!([{}]).to_string());
    let prune = HelperRequest::PruneNetworks {
        engine: Engine::Docker,
    };
    assert_eq!(fixture.ask(prune).await, done());
    assert!(ran(&fixture, "network rm back"));
    assert!(!ran(&fixture, "network rm bridge"));
}

fn item(kind: ServerItemKind) -> ContainerItem {
    ContainerItem {
        kind,
        name: "token".parse().unwrap(),
    }
}

fn write(kind: ServerItemKind, data: ItemData) -> HelperRequest {
    HelperRequest::WriteContainerItem {
        engine: Engine::Docker,
        container: "web".parse().unwrap(),
        item: item(kind),
        data,
    }
}

fn value() -> ItemData {
    ItemData::Plain(ItemBytes::new(b"hunter2".to_vec()).unwrap())
}

fn asked() -> HelperRequest {
    HelperRequest::ContainerItems {
        engine: Engine::Docker,
        container: "web".parse().unwrap(),
        items: vec![item(ServerItemKind::Secret)],
    }
}

fn mounted(source: &std::path::Path) -> String {
    json!([{"Id": "abc", "Mounts": [{"Type": "bind", "Source": source}]}]).to_string()
}

#[tokio::test]
async fn the_file_of_an_item_is_written_behind_directories_only_root_enters() {
    use std::os::unix::fs::PermissionsExt as _;

    let fixture = ready(MANAGE);
    free(&fixture, "container inspect");
    assert_eq!(
        fixture.ask(write(ServerItemKind::Secret, value())).await,
        done()
    );
    let dir = fixture.system.paths.items.join("web/secrets");
    let file = dir.join("token");
    assert_eq!(std::fs::read(&file).unwrap(), b"hunter2");
    let mode =
        |path: &std::path::Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&file), 0o444);
    assert_eq!(mode(&dir), 0o700);
    assert_eq!(mode(&fixture.system.paths.items), 0o700);

    // A container that mounts it takes a new value.
    fixture
        .runner()
        .print_next("container inspect", mounted(&file));
    assert_eq!(
        fixture.ask(write(ServerItemKind::Secret, value())).await,
        done()
    );
    // One that does not is given nothing it was not made with.
    fixture
        .runner()
        .print_next("container inspect", mounted(&file));
    assert_eq!(
        fixture.ask(write(ServerItemKind::Config, value())).await,
        refused(HelperFailure::Protected)
    );
    assert!(!fixture.system.paths.items.join("web/configs").exists());
}

#[tokio::test]
async fn a_sealed_value_is_never_written() {
    let fixture = ready(MANAGE);
    let sealed = ItemData::Sealed(ItemBytes::new(vec![1, 2, 3]).unwrap());
    assert_eq!(
        fixture.ask(write(ServerItemKind::Secret, sealed)).await,
        refused(HelperFailure::CommandFailed)
    );
    assert!(!fixture.system.paths.items.exists());
}

#[tokio::test]
async fn the_files_of_a_container_that_is_gone_are_removed() {
    let fixture = ready(MANAGE);
    free(&fixture, "container inspect");
    assert_eq!(
        fixture.ask(write(ServerItemKind::Secret, value())).await,
        done()
    );
    let present = |all| HelperResponse::ItemsPresent { all };
    fixture
        .runner()
        .print_next("container inspect", json!([{"Id": "abc"}]).to_string());
    assert_eq!(fixture.ask(asked()).await, present(true));

    // A daemon that is down says the same about the container.
    free(&fixture, "container inspect");
    free(&fixture, "container ls");
    assert_ne!(fixture.ask(asked()).await, present(true));
    assert!(fixture.system.paths.items.join("web").exists());

    free(&fixture, "container inspect");
    assert_eq!(fixture.ask(asked()).await, refused(HelperFailure::NotFound));
    assert!(!fixture.system.paths.items.join("web").exists());

    fixture
        .runner()
        .print_next("container inspect", json!([{"Id": "abc"}]).to_string());
    assert_eq!(fixture.ask(asked()).await, present(false));
}

#[test]
fn only_a_file_of_its_own_counts_as_an_item_mount() {
    let fixture = Fixture::new();
    let system = &fixture.system;
    let root = system.paths.items.display().to_string();
    let own = |name: &str, from: String, to: &str, writable| {
        items::is_own_mount(system, name, &from, to, writable)
    };
    let from = format!("{root}/web/secrets/token");
    let to = "/run/secrets/token";
    assert!(own("/web", from.clone(), to, false));
    assert!(!own("web", from.clone(), to, true));
    assert!(!own("db", from.clone(), to, false));
    assert!(!own("../web", from.clone(), to, false));
    assert!(!own("web", from, "/etc/passwd", false));
    for rest in ["web/secrets", "web/secrets/token/more", "web/keys/token"] {
        assert!(!own("web", format!("{root}/{rest}"), to, false), "{rest}");
    }
}

fn service(name: &str, action: UnitAction) -> HelperRequest {
    HelperRequest::ControlService {
        name: name.parse().unwrap(),
        action,
        ceiling: ManagementLevel::Full,
    }
}

fn list(offset: u32) -> HelperRequest {
    HelperRequest::ListServices {
        offset,
        ceiling: ManagementLevel::Full,
    }
}

fn logs_of(name: &str) -> HelperRequest {
    HelperRequest::ServiceLogs {
        name: name.parse().unwrap(),
        lines: 100,
        ceiling: ManagementLevel::Full,
    }
}

fn shows(fixture: &Fixture, id: &str) {
    fixture
        .runner()
        .print_next("show", format!("Id={id}\nNames={id}\nLoadState=loaded\n"));
}

fn openrc() -> Fixture {
    let mut fixture = full();
    fixture.system.init = Init::OpenRc;
    let paths = &fixture.system.paths;
    for dir in [
        paths.init_d.clone(),
        paths.openrc_state.join("started"),
        paths.runlevels.join("default"),
    ] {
        std::fs::create_dir_all(dir).unwrap();
    }
    for name in ["nginx", "sshd", "net.lo"] {
        std::fs::write(paths.init_d.join(name), "").unwrap();
    }
    std::os::unix::fs::symlink("net.lo", paths.init_d.join("net.eth0")).unwrap();
    std::fs::write(paths.openrc_state.join("started/nginx"), "").unwrap();
    std::fs::write(paths.openrc_state.join("started/unknown"), "").unwrap();
    std::fs::write(paths.runlevels.join("default/nginx"), "").unwrap();
    fixture
}

/// A unit: its name, state, boot setting and whether it is protected.
type Row = (String, String, String, bool);

fn listed(answer: HelperResponse) -> (Vec<Row>, Option<u32>) {
    match answer {
        HelperResponse::Services { services, next } => (
            services
                .into_iter()
                .map(|unit| (unit.name, unit.state, unit.boot, unit.protected))
                .collect(),
            next,
        ),
        answer => panic!("{answer:?}"),
    }
}

fn row(name: &str, state: &str, boot: &str, kept: bool) -> Row {
    (name.to_owned(), state.to_owned(), boot.to_owned(), kept)
}

#[tokio::test]
async fn the_services_of_systemd_are_listed_by_name() {
    let fixture = full();
    fixture.runner().print_next(
        "list-unit-files",
        "nginx.service enabled enabled\nssh.service enabled\ngetty@.service static\nhalf\n",
    );
    fixture.runner().print_next(
        "list-units",
        "nginx.service loaded active running x\n\
         gone.service not-found inactive dead x\n\
         getty@tty1.service loaded active running x\n\
         short.service loaded\n",
    );
    let (services, next) = listed(fixture.ask(list(0)).await);
    assert_eq!(
        services,
        [
            row("getty@tty1", "active", "", false),
            row("nginx", "active", "enabled", false),
            row("ssh", "inactive", "enabled", true),
        ]
    );
    assert_eq!(next, None);
}

#[tokio::test]
async fn a_long_list_of_services_comes_in_pages() {
    let fixture = full();
    let files = (0..rakitra_ipc::MAX_INVENTORY_ITEMS + 3)
        .map(|index| format!("s{index:05}.service enabled\n"))
        .collect::<Vec<_>>()
        .concat();
    fixture
        .runner()
        .print_next("list-unit-files", files.clone());
    let (first, next) = listed(fixture.ask(list(0)).await);
    let next = next.unwrap();
    assert_eq!(first.len(), usize::try_from(next).unwrap());
    fixture.runner().print_next("list-unit-files", files);
    let (second, end) = listed(fixture.ask(list(next)).await);
    assert_eq!(end, None);
    assert_eq!(
        first.len() + second.len(),
        rakitra_ipc::MAX_INVENTORY_ITEMS + 3
    );
}

#[tokio::test]
async fn the_services_of_openrc_are_read_from_its_directories() {
    let fixture = openrc();
    let (services, _) = listed(fixture.ask(list(0)).await);
    assert_eq!(
        services,
        [
            row("net.eth0", "stopped", "disabled", false),
            row("net.lo", "stopped", "disabled", false),
            row("nginx", "started", "enabled", false),
            row("sshd", "stopped", "disabled", true),
        ]
    );
    assert_eq!(fixture.ran().len(), 0);

    let mut bare = full();
    bare.system.init = Init::OpenRc;
    assert_eq!(listed(bare.ask(list(0)).await).0, []);
}

#[tokio::test]
async fn a_service_of_systemd_is_controlled_by_the_unit_its_name_stands_for() {
    for (action, verb) in [
        (UnitAction::Start, "start"),
        (UnitAction::Stop, "stop"),
        (UnitAction::Restart, "restart"),
        (UnitAction::Enable, "enable"),
        (UnitAction::Disable, "disable"),
    ] {
        let fixture = full();
        shows(&fixture, "nginx.service");
        assert_eq!(fixture.ask(service("web.service", action)).await, done());
        assert!(ran(&fixture, &format!("{verb} -- nginx.service")));
    }
    let fixture = full();
    shows(&fixture, "nginx.service");
    fixture.runner().fail_next("start --", Some(1));
    assert_eq!(
        fixture.ask(service("nginx", UnitAction::Start)).await,
        refused(HelperFailure::CommandFailed)
    );
}

#[tokio::test]
async fn a_template_or_an_unknown_service_is_not_found() {
    let fixture = full();
    fixture.runner().print_next(
        "show",
        "Id=no.service\nNames=no.service\nLoadState=not-found\n",
    );
    for name in ["no", "getty@.service"] {
        assert_eq!(
            fixture.ask(service(name, UnitAction::Start)).await,
            refused(HelperFailure::NotFound),
            "{name}"
        );
    }
    let fixture = openrc();
    assert_eq!(
        fixture.ask(service("absent", UnitAction::Start)).await,
        refused(HelperFailure::NotFound)
    );
}

#[tokio::test]
async fn a_protected_service_keeps_running() {
    for (name, action) in [
        ("rakitrad.service", UnitAction::Start),
        ("rk-web@1.service", UnitAction::Stop),
        ("systemd-reboot.service", UnitAction::Start),
        ("nftables.service", UnitAction::Disable),
    ] {
        let fixture = full();
        shows(&fixture, name);
        assert_eq!(
            fixture.ask(service(name, action)).await,
            refused(HelperFailure::Protected),
            "{name}"
        );
    }
    // The way in may be restarted.
    let fixture = full();
    shows(&fixture, "ssh.service");
    assert_eq!(
        fixture.ask(service("ssh", UnitAction::Restart)).await,
        done()
    );
}

#[tokio::test]
async fn a_service_of_openrc_is_controlled_without_what_needs_it() {
    for (action, words) in [
        (UnitAction::Start, "rc-service nginx start"),
        (UnitAction::Stop, "rc-service --nodeps nginx stop"),
        (UnitAction::Restart, "rc-service --nodeps nginx restart"),
        (UnitAction::Enable, "rc-update add nginx default"),
        (UnitAction::Disable, "rc-update del nginx default"),
    ] {
        let fixture = openrc();
        assert_eq!(fixture.ask(service("nginx", action)).await, done());
        assert!(ran(&fixture, words), "{:?}", fixture.ran());
    }
    assert_eq!(
        openrc().ask(logs_of("nginx")).await,
        refused(HelperFailure::NotInstalled)
    );
}

#[tokio::test]
async fn the_journal_of_a_service_is_read_and_cleaned() {
    let fixture = full();
    shows(&fixture, "nginx.service");
    let long = "é".repeat(3000);
    fixture.runner().print_next(
        "--unit=",
        format!(
            "1700000000.000001 host nginx[1]: up\u{1b}[31m\n\
             -- Boot --\n\
             1700000000.1 host short fraction\n\
             x.000000 host not a time\n\
             99999999999999999999.000000 host too late\n\
             1700000001.000000 host {long}\n\
             1700000002.000000 alone\n"
        ),
    );
    let HelperResponse::ContainerLog { lines } = fixture.ask(logs_of("nginx")).await else {
        panic!("no logs");
    };
    assert_eq!(lines.len(), 3, "{lines:?}");
    assert_eq!(lines[0].time, 1_700_000_000_000_001);
    assert_eq!(lines[0].message, "nginx[1]: up[31m");
    assert!(lines[1].message.len() <= MAX_MESSAGE);
    assert_eq!(lines[2].message, "alone");
    assert!(ran(&fixture, "--lines=100"));
}
