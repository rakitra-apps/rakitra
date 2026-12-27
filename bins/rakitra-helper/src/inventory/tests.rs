use std::os::unix::fs::PermissionsExt as _;

use rakitra_ipc::helper::HelperRequest;

use super::*;
use crate::system::tests::{Fixture, app, user_line};

fn level_file(fixture: &Fixture, text: &str, mode: u32) {
    let path = &fixture.system.paths.level;
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

fn ready(level: &str) -> Fixture {
    let fixture = Fixture::new();
    level_file(&fixture, level, 0o644);
    std::fs::write(&fixture.system.paths.docker, "").unwrap();
    std::fs::write(&fixture.system.paths.podman, "").unwrap();
    fixture
}

async fn ask(fixture: &Fixture, source: InventorySource, kind: ResourceKind) -> HelperResponse {
    let request = HelperRequest::Inventory {
        source,
        kind,
        offset: 0,
    };
    fixture.ask(request).await
}

fn items(response: HelperResponse) -> Vec<InventoryItem> {
    match response {
        HelperResponse::Inventory { items, .. } => items,
        other => panic!("not a list: {other:?}"),
    }
}

async fn level_of(fixture: &Fixture) -> ManagementLevel {
    match fixture.ask(HelperRequest::ServerManagement).await {
        HelperResponse::ServerManagement { level, .. } => level,
        other => panic!("not a level: {other:?}"),
    }
}

#[tokio::test]
async fn a_level_file_that_cannot_be_trusted_means_off() {
    let fixture = Fixture::new();
    assert_eq!(level_of(&fixture).await, ManagementLevel::Off);
    for (text, mode) in [
        ("view\n", 0o666),
        ("view\n", 0o664),
        ("everything\n", 0o644),
        ("full 1\n", 0o644),
        ("", 0o644),
    ] {
        level_file(&fixture, text, mode);
        assert_eq!(level_of(&fixture).await, ManagementLevel::Off, "{text:?}");
    }
    level_file(&fixture, "manage\n", 0o644);
    assert_eq!(level_of(&fixture).await, ManagementLevel::Manage);
}

#[tokio::test]
async fn the_api_lowers_the_level_and_never_raises_it() {
    let fixture = ready("manage\n");
    let lower = |level| HelperRequest::LowerServerManagement { level };
    for level in [ManagementLevel::Full, ManagementLevel::Manage] {
        fixture.ask(lower(level)).await;
        assert_eq!(level_of(&fixture).await, ManagementLevel::Manage);
    }
    assert_eq!(
        fixture.ask(lower(ManagementLevel::Full)).await,
        HelperResponse::Failed {
            reason: HelperFailure::LevelTooLow
        }
    );
    fixture.ask(lower(ManagementLevel::Off)).await;
    assert_eq!(level_of(&fixture).await, ManagementLevel::Off);
}

#[tokio::test]
async fn nothing_is_listed_below_view() {
    let fixture = ready("off\n");
    assert_eq!(
        ask(&fixture, InventorySource::Docker, ResourceKind::Containers).await,
        HelperResponse::Failed {
            reason: HelperFailure::LevelTooLow
        }
    );
    assert_eq!(fixture.system.runner.lines().len(), 0);
}

#[tokio::test]
async fn a_missing_engine_is_reported() {
    let fixture = ready("view\n");
    std::fs::remove_file(&fixture.system.paths.docker).unwrap();
    assert_eq!(
        ask(&fixture, InventorySource::Docker, ResourceKind::Images).await,
        HelperResponse::Failed {
            reason: HelperFailure::NotInstalled
        }
    );
}

#[tokio::test]
async fn docker_containers_are_read_from_its_template() {
    let fixture = ready("view\n");
    fixture.system.runner.print_next(
        " ps ",
        "b2\tzed\tnginx\texited\tExited (0)\t\t\n\
         a1\trakitra-web-20001\tweb:1\trunning\tUp 2 hours\t127.0.0.1:20001->80/tcp\tabc\n\
         garbled line\n\
         c3\tev\x1b[31mil\timg\trunning\tUp\t\t\n",
    );
    let listed = items(ask(&fixture, InventorySource::Docker, ResourceKind::Containers).await);
    let names: Vec<(&str, bool)> = listed
        .iter()
        .map(|item| match item {
            InventoryItem::Container { name, rakitra, .. } => (name.as_str(), *rakitra),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(
        names,
        [
            ("ev[31mil", false),
            ("rakitra-web-20001", true),
            ("zed", false)
        ]
    );
}

#[tokio::test]
async fn docker_has_no_pods() {
    let fixture = ready("view\n");
    let listed = items(ask(&fixture, InventorySource::Docker, ResourceKind::Pods).await);
    assert_eq!(listed.len(), 0);
    assert_eq!(fixture.system.runner.lines().len(), 0);
}

#[test]
fn the_ports_of_every_podman_version_are_read() {
    let old = br#"[{"Id":"a","Names":["c1"],"Labels":null,"State":"running",
        "Ports":[{"hostPort":8081,"containerPort":80,"protocol":"tcp","hostIP":"127.0.0.1"}]}]"#;
    let new = br#"[{"Id":"a","Names":["c1"],"Labels":null,"State":"running",
        "Ports":[{"host_ip":"127.0.0.1","container_port":80,"host_port":8081,"range":1,"protocol":"tcp"}]}]"#;
    for output in [&old[..], &new[..]] {
        let listed = podman_items(ResourceKind::Containers, output, false).unwrap();
        assert!(matches!(
            &listed[..],
            [InventoryItem::Container { ports, .. }] if ports == "127.0.0.1:8081->80/tcp"
        ));
    }
}

#[test]
fn a_network_of_podman_3_takes_its_driver_from_the_plugins() {
    let output = br#"[{"Name":"n1","CNIVersion":"0.4.0","Plugins":[{"type":"bridge"}]},
        {"name":"rakitra-web","id":"5017","driver":"macvlan"}]"#;
    let listed = podman_items(ResourceKind::Networks, output, false).unwrap();
    assert!(matches!(
        &listed[..],
        [
            InventoryItem::Network { driver: first, rakitra: false, .. },
            InventoryItem::Network { driver: second, rakitra: true, .. },
        ] if first == "bridge" && second == "macvlan"
    ));
}

#[test]
fn an_infra_container_is_not_listed_or_counted() {
    let containers = br#"[{"Id":"i","Names":["x-infra"],"IsInfra":true}]"#;
    assert_eq!(
        podman_items(ResourceKind::Containers, containers, false)
            .unwrap()
            .len(),
        0
    );
    let pods = br#"[{"Id":"p","Name":"p1","InfraId":"i","Containers":[{"Id":"i"},{"Id":"s"}]}]"#;
    let listed = podman_items(ResourceKind::Pods, pods, false).unwrap();
    assert!(matches!(
        &listed[..],
        [InventoryItem::Pod { containers: 1, .. }]
    ));
}

#[test]
fn an_empty_or_unreadable_podman_list() {
    for empty in [&b"[]"[..], b"null"] {
        assert_eq!(
            podman_items(ResourceKind::Volumes, empty, false)
                .unwrap()
                .len(),
            0
        );
    }
    for bad in [&b""[..], b"{}", b"[{\"Driver\":\"local\"}]", b"[{"] {
        assert!(podman_items(ResourceKind::Volumes, bad, false).is_err());
    }
}

#[test]
fn sizes_are_written_in_decimal_units() {
    assert_eq!(bytes(0), "0 B");
    assert_eq!(bytes(999), "999 B");
    assert_eq!(bytes(1_000), "1.00 kB");
    assert_eq!(bytes(4_690_894), "4.69 MB");
    assert_eq!(bytes(1_050_000_000), "1.05 GB");
    assert!(bytes(u64::MAX).ends_with(" GB"));
}

#[test]
fn long_text_is_cut_on_a_character() {
    let cut = clean(&"é".repeat(MAX_TEXT));
    assert_eq!(cut.len(), MAX_TEXT);
    assert_eq!(clean(" a\u{0}b\r "), "ab");
}

#[test]
fn a_page_is_bounded_and_says_where_the_next_starts() {
    let volume = |number: usize| InventoryItem::Volume {
        name: format!("v{number:04}"),
        driver: "local".to_owned(),
        rakitra: false,
    };
    let all: Vec<InventoryItem> = (0..=MAX_INVENTORY_ITEMS).map(volume).collect();
    let HelperResponse::Inventory { items, next } = page(all.clone(), 0) else {
        panic!("not a page");
    };
    assert_eq!(items.len(), MAX_INVENTORY_ITEMS);
    assert_eq!(next, Some(100));
    for offset in [100, 101, u32::MAX] {
        let HelperResponse::Inventory { next, .. } = page(all.clone(), offset) else {
            panic!("not a page");
        };
        assert_eq!(next, None);
    }
    let big: Vec<InventoryItem> = (0..MAX_INVENTORY_ITEMS)
        .map(|_| InventoryItem::Volume {
            name: "n".repeat(MAX_TEXT),
            driver: "d".repeat(MAX_TEXT),
            rakitra: false,
        })
        .collect();
    let HelperResponse::Inventory { items, next } = page(big, 0) else {
        panic!("not a page");
    };
    assert!(serde_json::to_vec(&items).unwrap().len() <= MAX_INVENTORY_BYTES + 2);
    assert_eq!(next, u32::try_from(items.len()).ok());
}

#[tokio::test]
async fn an_app_without_a_running_keeper_has_nothing() {
    let fixture = ready("view\n");
    fixture.passwd(&user_line("rakitra app web"));
    fixture.system.runner.fail_next("is-active", Some(3));
    let source = InventorySource::App { app: app() };
    let listed = items(ask(&fixture, source, ResourceKind::Containers).await);
    assert_eq!(listed.len(), 0);
    assert!(
        !fixture
            .system
            .runner
            .lines()
            .iter()
            .any(|line| line.contains("podman"))
    );
}
