use std::os::unix::fs::PermissionsExt as _;

use rakitra_ipc::helper::HelperRequest;

use super::*;
use crate::manager::Init;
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
    std::fs::remove_file(&fixture.system.paths.level).unwrap();
    std::fs::create_dir(&fixture.system.paths.level).unwrap();
    assert_eq!(level_of(&fixture).await, ManagementLevel::Off);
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
fn a_podman_list_of_another_shape_is_an_error_for_every_kind() {
    for kind in [
        ResourceKind::Containers,
        ResourceKind::Pods,
        ResourceKind::Images,
        ResourceKind::Volumes,
        ResourceKind::Networks,
    ] {
        let listed = podman_items(kind, b"[1]", false);
        assert!(listed.is_err(), "{kind:?}");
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

const KINDS: [ResourceKind; 6] = [
    ResourceKind::Containers,
    ResourceKind::Pods,
    ResourceKind::Images,
    ResourceKind::Volumes,
    ResourceKind::Networks,
    ResourceKind::DiskUse,
];

#[tokio::test]
async fn every_docker_list_is_read_and_short_lines_are_left_out() {
    for (kind, output) in [
        (
            ResourceKind::Images,
            "i1\t<none>\t<none>\t1MB\ni2\tweb\tv1\t2MB\nshort\n",
        ),
        (
            ResourceKind::Volumes,
            "rakitra-data\tlocal\t\nmine\tlocal\t\nshort\n",
        ),
        (
            ResourceKind::Networks,
            "n1\tbridge\tbridge\t\nn2\trakitra-web\tbridge\t\nshort\tx\n",
        ),
        (
            ResourceKind::DiskUse,
            "Images\t2\t1\t3MB\t1MB\nVolumes\tmany\t1\t3MB\t1MB\nBuild\t1\t1\n",
        ),
    ] {
        let fixture = ready("view\n");
        fixture.system.runner.print_next("docker", output);

        let listed = items(ask(&fixture, InventorySource::Docker, kind).await);

        let expected = if kind == ResourceKind::DiskUse { 1 } else { 2 };
        assert_eq!(listed.len(), expected, "{kind:?}: {listed:?}");
    }
}

#[tokio::test]
async fn every_podman_list_is_asked_and_read() {
    for kind in KINDS {
        let fixture = ready("view\n");
        let output = if kind == ResourceKind::DiskUse {
            "Images|2|1|3MB|1MB\nbad|line\n"
        } else {
            "[]"
        };
        fixture.system.runner.print_next("podman", output);

        let listed = items(ask(&fixture, InventorySource::Podman, kind).await);

        let expected = usize::from(kind == ResourceKind::DiskUse);
        assert_eq!(listed.len(), expected, "{kind:?}: {listed:?}");
        // Podman 3 does not list anything without the programs of its
        // networks.
        let ran = fixture.system.runner.ran.lock().unwrap();
        let podman = ran.last().unwrap();
        assert!(
            podman.env.0.iter().any(|(name, _)| name == "PATH"),
            "{kind:?}"
        );
    }
}

#[test]
fn images_and_volumes_of_podman_say_who_made_them() {
    let images = br#"[{"Id":"a","Size":1500000000},{"Id":"b","Names":["x:1","x:2"],"Size":999}]"#;
    let listed = podman_items(ResourceKind::Images, images, false).unwrap();
    assert!(matches!(
        &listed[..],
        [
            InventoryItem::Image { name: first, size, .. },
            InventoryItem::Image { .. },
            InventoryItem::Image { size: small, .. },
        ] if first == "<none>" && size == "1.50 GB" && small == "999 B"
    ));
    let volumes = br#"[{"Name":"a","Driver":"local","Labels":{"io.rakitra.app":"web"}},
        {"Name":"b","Driver":"local"}]"#;
    let listed = podman_items(ResourceKind::Volumes, volumes, false).unwrap();
    assert!(matches!(
        &listed[..],
        [
            InventoryItem::Volume { rakitra: true, .. },
            InventoryItem::Volume { rakitra: false, .. },
        ]
    ));
}

#[tokio::test]
async fn an_apps_own_podman_is_asked_as_the_app() {
    let fixture = ready("view\n");
    fixture.passwd(&user_line("rakitra app web"));
    fixture
        .system
        .runner
        .print_next("--version", "systemd 255 (255.4)\n");
    fixture.system.runner.print_next(
        "rakitra-inventory-web",
        r#"[{"Name":"data","Driver":"local"}]"#,
    );
    let source = InventorySource::App { app: app() };

    let listed = items(ask(&fixture, source, ResourceKind::Volumes).await);

    assert!(matches!(
        &listed[..],
        [InventoryItem::Volume { rakitra: true, .. }]
    ));
}

#[tokio::test]
async fn an_apps_list_that_cannot_be_asked_is_refused() {
    let source = || InventorySource::App { app: app() };
    let kind = ResourceKind::Volumes;
    let failed = |reason| HelperResponse::Failed { reason };

    let nobody = ready("view\n");
    let unknown = ask(&nobody, source(), kind).await;
    let mut openrc = ready("view\n");
    openrc.passwd(&user_line("rakitra app web"));
    openrc.system.init = Init::OpenRc;
    let without_systemd = ask(&openrc, source(), kind).await;
    let silent = ready("view\n");
    silent.passwd(&user_line("rakitra app web"));
    silent.system.runner.print_next("--version", "what\n");
    let unversioned = ask(&silent, source(), kind).await;

    assert!(
        matches!(unknown, HelperResponse::Failed { .. }),
        "{unknown:?}"
    );
    assert_eq!(without_systemd, failed(HelperFailure::NotInstalled));
    assert_eq!(unversioned, failed(HelperFailure::CommandFailed));
}

#[tokio::test]
async fn a_list_that_fails_or_is_too_long_is_not_cut_short() {
    let broken = ready("view\n");
    broken.system.runner.fail_next("docker", Some(1));
    let asked = ask(&broken, InventorySource::Docker, ResourceKind::Volumes).await;
    let long = ready("view\n");
    let line = format!("{}\tlocal\t\n", "v".repeat(1000));
    long.system
        .runner
        .print_next("docker", line.repeat(OUTPUT.total / 1000));
    let too_long = ask(&long, InventorySource::Docker, ResourceKind::Volumes).await;

    assert_eq!(
        asked,
        HelperResponse::Failed {
            reason: HelperFailure::CommandFailed
        }
    );
    assert_eq!(
        too_long,
        HelperResponse::Failed {
            reason: HelperFailure::TooLarge
        }
    );
}

#[tokio::test]
async fn a_level_that_cannot_be_written_is_not_said_to_be_lowered() {
    let fixture = ready("manage\n");
    let dir = fixture.system.paths.level.parent().unwrap().to_path_buf();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();

    let lowered = lower(&fixture.system, ManagementLevel::Off).await;

    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    // Root writes through the mode, so only the answer of another is checked.
    if crate::system::tests::own().uid != 0 {
        assert_eq!(lowered.unwrap_err().reason, HelperFailure::Io);
    }
}

#[test]
fn a_line_that_is_short_of_a_field_is_no_entry() {
    for (kind, full) in [
        (ResourceKind::Containers, "i\tn\tm\ts\tt\tp\tl"),
        (ResourceKind::Images, "i\tr\tt\ts"),
        (ResourceKind::Volumes, "n\td\tl"),
        (ResourceKind::Networks, "i\tn\td\tl"),
        (ResourceKind::DiskUse, "k\t1\t1\ts\tr"),
    ] {
        assert!(docker_item(kind, full).is_some(), "{kind:?}");
        let fields: Vec<&str> = full.split('\t').collect();
        for short in 1..fields.len() {
            let line = fields[..short].join("\t");
            assert_eq!(docker_item(kind, &line), None, "{kind:?} {line:?}");
        }
    }
    assert_eq!(docker_item(ResourceKind::Pods, "a"), None);
    assert_eq!(docker_item(ResourceKind::DiskUse, "k\tx\t1\ts\tr"), None);
    assert_eq!(docker_item(ResourceKind::DiskUse, "k\t1\tx\ts\tr"), None);
}

#[tokio::test]
async fn podman_that_is_missing_is_reported_for_the_server_and_for_an_app() {
    let fixture = ready("view\n");
    std::fs::remove_file(&fixture.system.paths.podman).ok();
    fixture.passwd(&user_line("rakitra app web"));

    for source in [InventorySource::Podman, InventorySource::App { app: app() }] {
        let answer = ask(&fixture, source, ResourceKind::Volumes).await;

        assert_eq!(
            answer,
            HelperResponse::Failed {
                reason: HelperFailure::NotInstalled
            }
        );
    }
}
