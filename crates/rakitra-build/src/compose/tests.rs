use std::fs;
use std::os::unix::fs::symlink;

use super::*;

/// A source with `file` as its Compose file and a Dockerfile at the top and
/// in `web`.
fn source(file: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("compose.yaml"), file).unwrap();
    fs::write(dir.path().join("Dockerfile"), "FROM x").unwrap();
    fs::create_dir(dir.path().join("web")).unwrap();
    fs::write(dir.path().join("web/Containerfile"), "FROM x").unwrap();
    dir
}

fn read(file: &str) -> Result<Services<ImageSource>, ComposeError> {
    compose(source(file).path())
}

/// One service `a` with `line` among its keys.
fn with(line: &str) -> String {
    format!("services:\n  a:\n    image: docker.io/library/redis\n    {line}\n")
}

#[track_caller]
fn refuses(file: &str) {
    match read(file) {
        Err(ComposeError::Refused { .. }) => {}
        other => panic!("{file:?} gave {other:?}"),
    }
}

#[test]
fn a_whole_file_is_read() {
    let file = r#"
version: "3.9"
name: shop
services:
  web:
    build:
      context: ./web/
      dockerfile: Containerfile
    command: ["server", "--price=$$5"]
    environment:
      PORT:
      DB_HOST: db
      LIMIT: 10
    depends_on: [db]
    restart: always
    expose: ["80"]
  db:
    image: docker.io/library/postgres:16
    environment:
      - POSTGRES_PASSWORD
      - PGDATA=/data/pg
      - EMPTY=
    volumes:
      - data:/data
      - data:/backup:ro
volumes:
  data:
"#;
    let services = read(file).unwrap();
    let [db, web] = services.as_slice() else {
        panic!("{services:?}");
    };
    assert_eq!((db.name.as_str(), web.name.as_str()), ("db", "web"));
    assert!(services.has_volumes());
    assert_eq!(
        web.image,
        ImageSource::Build {
            context: Some("web".parse().unwrap()),
            dockerfile: "web/Containerfile".parse().unwrap(),
        }
    );
    let words: Vec<_> = web.command.iter().map(CommandArg::as_str).collect();
    assert_eq!(words, ["server", "--price=$5"]);
    let vars: Vec<_> = web
        .env
        .iter()
        .map(|v| (v.name.as_str(), v.value.as_ref().map(PlainValue::as_str)))
        .collect();
    assert_eq!(
        vars,
        [
            ("PORT", None),
            ("DB_HOST", Some("db")),
            ("LIMIT", Some("10"))
        ]
    );
    let modes: Vec<_> = db.volumes.iter().map(|m| m.read_only).collect();
    assert_eq!(modes, [false, true]);
    let values: Vec<_> = db.env.iter().map(|v| v.value.is_some()).collect();
    assert_eq!(values, [false, true, true]);
}

#[test]
fn a_build_of_the_top_folder() {
    let services = read("services:\n  a:\n    build: .\n").unwrap();
    assert_eq!(
        services.as_slice().first().unwrap().image,
        ImageSource::Build {
            context: None,
            dockerfile: "Dockerfile".parse().unwrap(),
        }
    );
}

#[test]
fn what_is_not_supported_is_refused() {
    for line in [
        "ports: [\"80:80\"]",
        "privileged: true",
        "network_mode: host",
        "cap_add: [SYS_ADMIN]",
        "devices: []",
        "env_file: .env",
        "volumes: [\"/etc:/host\"]",
        "volumes: [\"./data:/data\"]",
        "volumes: [\"missing:/data\"]",
        "volumes: [\"data\"]",
        "build: .",
        "command: server",
        "command: [\"$HOME\"]",
        "environment: {A: \"${B}\"}",
        "environment: [PATH]",
        "depends_on: [nobody]",
        "depends_on: [a]",
        "depends_on: {b: {condition: service_healthy}}",
        "image: docker.io/library/redis",
    ] {
        let file = with(line);
        assert!(read(&file).is_err(), "{line}");
    }
}

#[test]
fn yaml_tricks_are_refused() {
    refuses("services:\n  a: &x\n    image: docker.io/library/redis\n");
    refuses("x: &x 1\nservices: *x\n");
    refuses("services:\n  a:\n    <<: {image: docker.io/library/redis}\n");
    refuses("services:\n  a:\n    image: !!str docker.io/library/redis\n");
    refuses("services: {}\n---\nservices: {}\n");
    refuses("services:\n  ? [a]\n  : 1\n");
    refuses("");
    refuses("- services\n");
    refuses("configs: {}\n");
    refuses("volumes: {data: {driver: local}}\nservices: {}\n");
    refuses(&format!("services: {}{}\n", "[".repeat(7), "]".repeat(7)));
    assert!(matches!(
        read("services: [\n"),
        Err(ComposeError::Syntax { .. })
    ));
}

#[test]
fn the_services_are_counted() {
    assert!(matches!(
        read("services: {}\n"),
        Err(ComposeError::Services(ServicesError::Count))
    ));
    let mut nine = "services:\n".to_owned();
    for i in 0..9 {
        nine.push_str(&format!("  s{i}: {{image: docker.io/library/redis}}\n"));
    }
    assert!(matches!(
        read(&nine),
        Err(ComposeError::Services(ServicesError::Count))
    ));
}

#[test]
fn the_file_is_one_regular_file_of_bounded_size() {
    let empty = tempfile::tempdir().unwrap();
    assert!(matches!(compose(empty.path()), Err(ComposeError::Missing)));

    let two = source(&with("restart: no"));
    fs::write(two.path().join("docker-compose.yml"), "").unwrap();
    assert!(matches!(compose(two.path()), Err(ComposeError::Several)));

    let linked = tempfile::tempdir().unwrap();
    symlink("/etc/hostname", linked.path().join("compose.yaml")).unwrap();
    assert!(matches!(compose(linked.path()), Err(ComposeError::File(_))));

    let large = "#".repeat(65 * 1024);
    assert!(matches!(read(&large), Err(ComposeError::File(_))));
}

#[test]
fn a_build_stays_inside_the_source() {
    refuses("services:\n  a:\n    build: ..\n");
    refuses("services:\n  a:\n    build: /srv\n");
    refuses("services:\n  a:\n    build: nowhere\n");
    refuses("services:\n  a:\n    build: {dockerfile: ../Dockerfile}\n");
    let dir = source("services:\n  a:\n    build: out\n");
    symlink("/etc", dir.path().join("out")).unwrap();
    assert!(matches!(
        compose(dir.path()),
        Err(ComposeError::Refused { .. })
    ));
}
