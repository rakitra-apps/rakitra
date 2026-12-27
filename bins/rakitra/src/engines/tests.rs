use super::*;
use crate::testing::*;

const SERVER: &str = r#"{"servers":[{"id":"01890a5d-ac96-774b-bcce-b302099a8057","name":"web1","role":"main","created_at_unix_ms":0,"certificate_expires_at_unix_ms":null,"token_expires_at_unix_ms":null}]}"#;

#[test]
fn a_port_is_host_and_container_with_an_address_and_a_protocol() {
    let simple = port("8080:80").unwrap();
    assert_eq!(
        (simple.address, simple.host, simple.container),
        (None, 8080, 80)
    );
    let full = port("127.0.0.1:53:53/udp").unwrap();
    assert_eq!(full.address.as_deref(), Some("127.0.0.1"));
    assert_eq!(full.protocol.as_deref(), Some("udp"));
    assert_eq!(
        port("[::1]:8080:80").unwrap().address.as_deref(),
        Some("::1")
    );
    for bad in ["", "80", "a:80", "80:b", "65536:80", "80:"] {
        assert!(port(bad).is_err(), "{bad}");
    }
}

#[test]
fn a_volume_is_a_source_and_a_target() {
    assert!(!volume("data:/data").unwrap().read_only);
    assert!(volume("/srv:/srv:ro").unwrap().read_only);
    for bad in ["", "data", ":/data", "data:", "a:/b:no", "a:/b:ro:x"] {
        assert!(volume(bad).is_err(), "{bad}");
    }
}

#[test]
fn an_env_file_skips_comments_and_never_repeats_a_line() {
    let read = variables(&SecretString::from("# no\n\nA=1\nB=x=y\nC=\n")).unwrap();
    let names: Vec<&str> = read.iter().map(|variable| variable.name.as_str()).collect();
    assert_eq!(names, ["A", "B", "C"]);
    for bad in ["A=1\nhunter2", "=hunter2"] {
        let failure = variables(&SecretString::from(bad)).unwrap_err();
        assert!(!failure.message.contains("hunter2"), "{}", failure.message);
    }
}

#[test]
fn a_name_cannot_steer_a_path() {
    for good in ["web", "a_1.b-c", "getty@tty1.service"] {
        assert_eq!(segment(good, "NAME").ok(), Some(good));
    }
    let long = "a".repeat(MAX_SEGMENT + 1);
    for bad in [
        "",
        "..",
        "a/b",
        "a?b",
        "a#b",
        "a%2f",
        "-a",
        ".a",
        long.as_str(),
    ] {
        assert!(segment(bad, "NAME").is_err(), "{bad}");
    }
}

#[test]
fn a_container_is_stopped_by_server_and_name() {
    let script = Script::new(&[("200 OK", SERVER), ("204 No Content", "")]);
    let outcome = rakitra(
        &["container", "stop", "web1", "podman", "db"],
        &script.context,
        None,
        None,
    );
    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "Stopped container db.\n");
    let seen = script.seen();
    assert!(seen[1].head.starts_with(
        "post /v1/servers/01890a5d-ac96-774b-bcce-b302099a8057/containers/podman/db/actions "
    ));
    assert_eq!(seen[1].body, r#"{"action":"stop"}"#);
}

#[test]
fn a_secret_comes_from_stdin_and_is_not_printed() {
    let script = Script::new(&[("200 OK", SERVER), ("204 No Content", "")]);
    let outcome = rakitra(
        &["secret", "set", "web1", "db-password"],
        &script.context,
        Some("hunter2\n"),
        None,
    );
    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
    assert!(!outcome.stdout.contains("hunter2"));
    assert_eq!(script.seen()[1].body, r#"{"value":"hunter2"}"#);
}

#[test]
fn a_remove_that_is_not_confirmed_asks_nothing_of_the_server() {
    let script = Script::new(&[("200 OK", SERVER)]);
    let mut prompt = FakePrompt::lines(&["n"]);
    let outcome = rakitra(
        &["volume", "remove", "web1", "docker", "data"],
        &script.context,
        None,
        Some(&mut prompt),
    );
    assert_ne!(outcome.code, 0);
    assert!(script.seen().is_empty());
}

#[test]
fn an_unknown_engine_of_a_list_is_refused_before_any_request() {
    let (_dir, context) = nowhere();
    let outcome = rakitra(&["container", "list", "web1", "lxc"], &context, None, None);
    assert_eq!(outcome.code, crate::EXIT_USAGE, "{}", outcome.stderr);
}

const ID: &str = "01890a5d-ac96-774b-bcce-b302099a8057";

/// Runs `args` against a server that answers the lookup and then `answers`.
/// Returns the outcome and, for each request after the lookup, its method,
/// its path under the server and its body.
fn served(
    args: &[&str],
    answers: &[(&str, &str)],
    stdin: Option<&str>,
    terminal: bool,
) -> (Outcome, Vec<(String, String)>) {
    // Each request of the server is preceded by a lookup of its name.
    let replies: Vec<(&str, &str)> = answers
        .iter()
        .flat_map(|answer| [("200 OK", SERVER), *answer])
        .collect();
    let script = Script::new(&replies);
    let run = if terminal {
        rakitra_on_terminal
    } else {
        rakitra
    };
    let outcome = run(args, &script.context, stdin, None);
    let sent = script
        .seen()
        .into_iter()
        .filter(|seen| !seen.head.starts_with("get /v1/servers "))
        .map(|seen| {
            let line = seen.head.split(" http/").next().unwrap_or_default();
            let line = line.replace(&format!("/v1/servers/{ID}"), "");
            (line, seen.body)
        })
        .collect();
    (outcome, sent)
}

const DONE: (&str, &str) = ("204 No Content", "");

#[test]
fn a_change_sends_its_request_and_says_what_it_did() {
    let cases: &[(&[&str], &str, &str, &str)] = &[
        (
            &["container", "start", "web1", "docker", "db"],
            "post /containers/docker/db/actions",
            r#"{"action":"start"}"#,
            "Started container db.\n",
        ),
        (
            &["container", "restart", "web1", "docker", "db"],
            "post /containers/docker/db/actions",
            r#"{"action":"restart"}"#,
            "Restarted container db.\n",
        ),
        (
            &["container", "remove", "web1", "docker", "db", "--yes"],
            "delete /containers/docker/db",
            "",
            "Removed container db.\n",
        ),
        (
            &["pod", "start", "web1", "p"],
            "post /pods/p/actions",
            r#"{"action":"start"}"#,
            "Started pod p.\n",
        ),
        (
            &["pod", "stop", "web1", "p"],
            "post /pods/p/actions",
            r#"{"action":"stop"}"#,
            "Stopped pod p.\n",
        ),
        (
            &["pod", "restart", "web1", "p"],
            "post /pods/p/actions",
            r#"{"action":"restart"}"#,
            "Restarted pod p.\n",
        ),
        (
            &["pod", "remove", "web1", "p", "--yes"],
            "delete /pods/p",
            "",
            "Removed pod p.\n",
        ),
        (
            &["image", "pull", "web1", "docker", "nginx:1"],
            "post /images/docker/pull",
            r#"{"image":"nginx:1"}"#,
            "Pulled nginx:1.\n",
        ),
        (
            &["image", "push", "web1", "docker", "nginx:1"],
            "post /images/docker/push",
            r#"{"image":"nginx:1"}"#,
            "Pushed nginx:1.\n",
        ),
        (
            &["image", "tag", "web1", "docker", "a", "b"],
            "post /images/docker/tag",
            r#"{"source":"a","target":"b"}"#,
            "Tagged b.\n",
        ),
        (
            &["image", "remove", "web1", "docker", "a", "--yes"],
            "post /images/docker/remove",
            r#"{"image":"a"}"#,
            "Removed image a.\n",
        ),
        (
            &["image", "prune", "web1", "docker", "--yes"],
            "post /images/docker/prune",
            "",
            "Removed the images nothing uses.\n",
        ),
        (
            &[
                "image",
                "build",
                "web1",
                "docker",
                "https://h/r",
                "t",
                "--branch",
                "main",
            ],
            "post /images/docker/build",
            r#"{"url":"https://h/r","branch":"main","tag":"t"}"#,
            "Built t.\n",
        ),
        (
            &["volume", "create", "web1", "docker", "data"],
            "post /volumes/docker/create",
            r#"{"name":"data"}"#,
            "Created volume data.\n",
        ),
        (
            &["volume", "remove", "web1", "docker", "data", "--yes"],
            "post /volumes/docker/remove",
            r#"{"name":"data"}"#,
            "Removed volume data.\n",
        ),
        (
            &["volume", "prune", "web1", "docker", "--yes"],
            "post /volumes/docker/prune",
            "",
            "Removed the volumes nothing uses.\n",
        ),
        (
            &["network", "create", "web1", "docker", "back", "--internal"],
            "post /networks/docker/create",
            r#"{"name":"back","internal":true}"#,
            "Created network back.\n",
        ),
        (
            &["network", "remove", "web1", "docker", "back", "--yes"],
            "post /networks/docker/remove",
            r#"{"name":"back"}"#,
            "Removed network back.\n",
        ),
        (
            &["network", "prune", "web1", "docker", "--yes"],
            "post /networks/docker/prune",
            "",
            "Removed the networks nothing uses.\n",
        ),
        (
            &["registry", "logout", "web1", "ghcr.io"],
            "delete /registries/ghcr.io",
            "",
            "Forgot the login of ghcr.io.\n",
        ),
        (
            &["service", "start", "web1", "nginx"],
            "post /services/nginx/actions",
            r#"{"action":"start"}"#,
            "Started nginx.\n",
        ),
        (
            &["service", "stop", "web1", "nginx"],
            "post /services/nginx/actions",
            r#"{"action":"stop"}"#,
            "Stopped nginx.\n",
        ),
        (
            &["service", "restart", "web1", "nginx"],
            "post /services/nginx/actions",
            r#"{"action":"restart"}"#,
            "Restarted nginx.\n",
        ),
        (
            &["service", "enable", "web1", "nginx"],
            "post /services/nginx/actions",
            r#"{"action":"enable"}"#,
            "Enabled nginx.\n",
        ),
        (
            &["service", "disable", "web1", "nginx"],
            "post /services/nginx/actions",
            r#"{"action":"disable"}"#,
            "Disabled nginx.\n",
        ),
        (
            &["secret", "remove", "web1", "key", "--yes"],
            "delete /secrets/key",
            "",
            "Removed secret key.\n",
        ),
        (
            &["config", "remove", "web1", "key", "--yes"],
            "delete /configs/key",
            "",
            "Removed config key.\n",
        ),
    ];
    for (args, line, body, said) in cases {
        let (outcome, sent) = served(args, &[DONE], None, false);
        assert_eq!(outcome.code, 0, "{args:?}: {}", outcome.stderr);
        assert_eq!(outcome.stdout, *said, "{args:?}");
        assert_eq!(sent, [((*line).to_owned(), (*body).to_owned())], "{args:?}");
    }
}

#[test]
fn a_change_says_nothing_with_json() {
    let (outcome, _) = served(
        &["--json", "container", "stop", "web1", "docker", "db"],
        &[DONE],
        None,
        false,
    );
    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "");
}

#[test]
fn a_refusal_of_the_server_is_a_failure_of_the_command() {
    let refused = ("409 Conflict", r#"{"code":"no","message":"not this"}"#);
    for args in [
        &["container", "stop", "web1", "docker", "db"][..],
        &["container", "remove", "web1", "docker", "db", "--yes"],
        &["image", "prune", "web1", "docker", "--yes"],
        &["registry", "logout", "web1", "h"],
        &["image", "list", "web1", "docker"],
        &["service", "list", "web1"],
    ] {
        let (outcome, _) = served(args, &[refused], None, false);
        assert_ne!(outcome.code, 0, "{args:?}");
        assert_eq!(outcome.stdout, "", "{args:?}");
    }
}

const CONTAINER: &str = r#"{"id":"abc","name":"db","image":"pg","state":"running","created":"today","restart_policy":"always","ports":["80->80","53"],"mounts":["data:/data"],"networks":["back"],"env_names":["A"],"host_access":[],"rakitra":true}"#;

#[test]
fn a_container_is_shown_a_field_a_line() {
    let args = ["container", "show", "web1", "docker", "db"];
    let (outcome, sent) = served(&args, &[("200 OK", CONTAINER)], None, false);
    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
    for part in ["abc", "80->80, 53", "data:/data", "back", "yes"] {
        assert!(outcome.stdout.contains(part), "{part}: {}", outcome.stdout);
    }
    assert_eq!(sent[0].0, "get /containers/docker/db");

    let other = CONTAINER.replace("\"rakitra\":true", "\"rakitra\":false");
    let (outcome, _) = served(&args, &[("200 OK", &other)], None, false);
    assert!(outcome.stdout.contains("no"), "{}", outcome.stdout);

    let args = ["--json", "container", "show", "web1", "docker", "db"];
    let (outcome, _) = served(&args, &[("200 OK", CONTAINER)], None, false);
    assert_eq!(outcome.stdout, format!("{CONTAINER}\n"));
}

#[test]
fn what_a_container_uses_is_a_table() {
    let usage = r#"{"cpu":"1%","memory":"5MiB","memory_percent":"2%","network":"1kB","disk":"3kB","processes":"7"}"#;
    let args = ["container", "usage", "web1", "docker", "db"];
    let (outcome, sent) = served(&args, &[("200 OK", usage)], None, false);
    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
    assert!(outcome.stdout.contains("5MiB"), "{}", outcome.stdout);
    assert_eq!(sent[0].0, "get /containers/docker/db/usage");
}

#[test]
fn logs_are_a_dated_line_each_with_control_characters_removed() {
    let logs = r#"{"entries":[{"time_unix_us":0,"message":"one\u001b[2J"},{"time_unix_us":18446744073709551615,"message":"two"}]}"#;
    let args = ["container", "logs", "web1", "docker", "db", "--lines", "5"];
    let (outcome, sent) = served(&args, &[("200 OK", logs)], None, false);
    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
    assert_eq!(outcome.stdout.lines().count(), 2);
    assert!(!outcome.stdout.contains('\u{1b}'));
    assert_eq!(sent[0].0, "get /containers/docker/db/logs?lines=5");

    let args = ["--json", "service", "logs", "web1", "nginx"];
    let (outcome, sent) = served(&args, &[("200 OK", logs)], None, false);
    assert_eq!(outcome.stdout, format!("{logs}\n"));
    assert_eq!(sent[0].0, "get /services/nginx/logs");
}

#[test]
fn a_container_is_created_with_everything_asked_for() {
    let (_dir, env) = {
        let dir = rakitra_testkit::private_dir().unwrap();
        let env = dir.path().join("env");
        std::fs::write(&env, "A=1\n").unwrap();
        (dir, env.to_str().unwrap().to_owned())
    };
    let args = [
        "container",
        "create",
        "web1",
        "docker",
        "db",
        "pg:17",
        "-p",
        "80:80",
        "-v",
        "data:/data:rw",
        "--env-file",
        &env,
        "--secret",
        "s",
        "--config",
        "c",
        "--network",
        "back",
        "--pod",
        "p",
        "--restart",
        "always",
        "--memory",
        "64",
        "--privileged",
        "--cap-add",
        "NET_ADMIN",
        "--host-network",
        "--",
        "-c",
        "x",
    ];
    let made = ("200 OK", r#"{"id":"abc"}"#);
    let (outcome, sent) = served(&args, &[made], None, false);
    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "Created container db (abc).\n");
    assert_eq!(sent[0].0, "post /containers");
    let body: serde_json::Value = serde_json::from_str(&sent[0].1).unwrap();
    assert_eq!(body["args"], serde_json::json!(["-c", "x"]));
    assert_eq!(body["env"][0]["name"], "A");
    assert_eq!(body["volumes"][0]["read_only"], false);
    assert_eq!(body["memory_mib"], 64);
    assert_eq!(body["capabilities"][0], "NET_ADMIN");
    assert_eq!(body["host_network"], true);

    let args = [
        "--json",
        "container",
        "create",
        "web1",
        "docker",
        "db",
        "pg",
    ];
    let (outcome, _) = served(&args, &[made], None, false);
    assert_eq!(outcome.stdout, "{\"id\":\"abc\"}\n");
}

#[test]
fn a_create_that_cannot_be_read_asks_nothing_of_the_server() {
    let (_dir, context) = nowhere();
    for more in [
        &["-p", "80"][..],
        &["-v", "data"],
        &["--env-file", "/does/not/exist"],
    ] {
        let mut args = vec!["container", "create", "web1", "docker", "db", "pg"];
        args.extend_from_slice(more);
        let outcome = rakitra(&args, &context, None, None);
        assert_ne!(outcome.code, 0, "{more:?}");
    }
    for args in [
        &["container", "stop", "web1", "docker", "a/b"][..],
        &["pod", "stop", "web1", "a/b"],
        &["pod", "create", "web1", "p", "-p", "x:y"],
        &["registry", "logout", "web1", "a/b"],
        &["service", "stop", "web1", "a/b"],
        &["secret", "remove", "web1", "A B", "--yes"],
        &["image", "list", "web1", "app:A B"],
        &["server", "level", "A B"],
        &["container", "stop", "A B", "docker", "db"],
    ] {
        let outcome = rakitra(args, &context, None, None);
        assert_eq!(outcome.code, crate::EXIT_USAGE, "{args:?}");
    }
}

#[test]
fn a_pod_is_created_with_its_ports_and_network() {
    let args = [
        "pod",
        "create",
        "web1",
        "p",
        "-p",
        "80:80",
        "--network",
        "back",
    ];
    let made = ("200 OK", r#"{"id":"abc"}"#);
    let (outcome, sent) = served(&args, &[made], None, false);
    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "Created pod p (abc).\n");
    assert_eq!(sent[0].0, "post /pods");
}

#[test]
fn a_list_follows_the_pages_of_the_server() {
    let first = r#"{"items":[{"type":"container","id":"1","name":"a","image":"i","state":"s","status":"t","ports":"","rakitra":true}],"next":1}"#;
    // A page that does not move on ends the list.
    let second = r#"{"items":[{"type":"container","id":"2","name":"b","image":"i","state":"s","status":"t","ports":"","rakitra":false}],"next":1}"#;
    let args = ["container", "list", "web1", "app:shop"];
    let (outcome, sent) = served(&args, &[("200 OK", first), ("200 OK", second)], None, false);
    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
    assert_eq!(outcome.stdout.lines().count(), 3, "{}", outcome.stdout);
    let lines: Vec<&str> = sent.iter().map(|(line, _)| line.as_str()).collect();
    assert_eq!(
        lines,
        [
            "get /inventory?source=app&app=shop&kind=containers&offset=0",
            "get /inventory?source=app&app=shop&kind=containers&offset=1",
        ]
    );

    let args = ["--json", "container", "list", "web1", "docker"];
    let (outcome, _) = served(
        &args,
        &[
            ("200 OK", second),
            ("200 OK", r#"{"items":[],"next":null}"#),
        ],
        None,
        false,
    );
    assert!(
        outcome.stdout.contains(r#""name":"b""#),
        "{}",
        outcome.stdout
    );
}

#[test]
fn every_kind_of_entry_has_its_table() {
    let cases: &[(&[&str], &str, &str)] = &[
        (
            &["pod", "list", "web1"],
            r#"{"type":"pod","id":"1","name":"p","status":"up","containers":3}"#,
            "CONTAINERS",
        ),
        (
            &["image", "list", "web1", "podman"],
            r#"{"type":"image","id":"1","name":"nginx","size":"5MB"}"#,
            "SIZE",
        ),
        (
            &["image", "disk-use", "web1", "docker"],
            r#"{"type":"disk_use","kind":"Images","total":4,"active":2,"size":"9MB","reclaimable":"1MB"}"#,
            "RECLAIMABLE",
        ),
        (
            &["volume", "list", "web1", "docker"],
            r#"{"type":"volume","name":"v","driver":"local","rakitra":true}"#,
            "DRIVER",
        ),
        (
            &["network", "list", "web1", "docker"],
            r#"{"type":"network","id":"1","name":"n","driver":"bridge","rakitra":false}"#,
            "DRIVER",
        ),
    ];
    for (args, item, column) in cases {
        let page = format!(r#"{{"items":[{item}],"next":null}}"#);
        let (outcome, _) = served(args, &[("200 OK", &page)], None, false);
        assert_eq!(outcome.code, 0, "{args:?}: {}", outcome.stderr);
        assert!(outcome.stdout.contains(column), "{}", outcome.stdout);
        assert_eq!(outcome.stdout.lines().count(), 2, "{}", outcome.stdout);
    }
}

#[test]
fn registries_and_items_are_listed() {
    let (outcome, _) = served(
        &["registry", "list", "web1"],
        &[("200 OK", r#"{"registries":["ghcr.io"]}"#)],
        None,
        false,
    );
    assert!(outcome.stdout.contains("ghcr.io"), "{}", outcome.stderr);
    let items = r#"{"items":[{"name":"key","updated_at_unix_ms":0}]}"#;
    for kind in ["secret", "config"] {
        let (outcome, sent) = served(&[kind, "list", "web1"], &[("200 OK", items)], None, false);
        assert!(outcome.stdout.contains("key"), "{}", outcome.stderr);
        assert_eq!(sent[0].0, format!("get /{kind}s"));
    }
}

#[test]
fn a_registry_password_comes_from_stdin() {
    let (outcome, sent) = served(
        &["registry", "login", "web1", "ghcr.io", "bob"],
        &[DONE],
        Some("hunter2\n"),
        false,
    );
    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "Kept the login of ghcr.io.\n");
    assert_eq!(
        sent[0],
        (
            "put /registries/ghcr.io".to_owned(),
            r#"{"username":"bob","password":"hunter2"}"#.to_owned()
        )
    );
}

#[test]
fn a_value_comes_from_a_file_as_it_is_and_is_read_back_as_it_is() {
    let dir = rakitra_testkit::private_dir().unwrap();
    let file = dir.path().join("value");
    std::fs::write(&file, "a\n").unwrap();
    let args = [
        "config",
        "set",
        "web1",
        "key",
        "--from-file",
        file.to_str().unwrap(),
    ];
    let (outcome, sent) = served(&args, &[DONE], None, false);
    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "Set config key.\n");
    assert_eq!(sent[0].1, r#"{"value":"a\n"}"#);

    let value = ("200 OK", r#"{"name":"key","value":"a\u001b"}"#);
    let args = ["config", "get", "web1", "key"];
    let (outcome, _) = served(&args, &[value], None, false);
    assert_eq!(outcome.stdout, "a\u{1b}");
    let (outcome, _) = served(&args, &[value], None, true);
    assert!(!outcome.stdout.contains('\u{1b}'));
    let args = ["--json", "config", "get", "web1", "key"];
    let (outcome, _) = served(&args, &[value], None, false);
    assert_eq!(outcome.stdout, format!("{}\n", value.1));
}

#[test]
fn a_stack_is_created_from_a_compose_file() {
    let dir = rakitra_testkit::private_dir().unwrap();
    let file = dir.path().join("compose.yaml");
    std::fs::write(&file, "services: {}\n").unwrap();
    let args = [
        "stack",
        "create",
        "web1",
        "docker",
        "shop",
        file.to_str().unwrap(),
    ];
    let made = ("200 OK", r#"{"network":"shop","containers":["shop-web"]}"#);
    let (outcome, sent) = served(&args, &[made], None, false);
    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
    assert_eq!(
        outcome.stdout,
        "Created network shop.\nCreated container shop-web.\n"
    );
    assert_eq!(sent[0].0, "post /stacks");

    let mut args = args.to_vec();
    args.insert(0, "--json");
    let (outcome, _) = served(&args, &[made], None, false);
    assert_eq!(outcome.stdout, format!("{}\n", made.1));
}

#[test]
fn services_are_listed_page_by_page() {
    let first = r#"{"services":[{"name":"nginx","state":"active","boot":"enabled","protected":false}],"next":1}"#;
    let last = r#"{"services":[{"name":"sshd","state":"active","boot":"enabled","protected":true}],"next":null}"#;
    let args = ["service", "list", "web1"];
    let (outcome, sent) = served(&args, &[("200 OK", first), ("200 OK", last)], None, false);
    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
    assert!(outcome.stdout.contains("sshd"), "{}", outcome.stdout);
    assert_eq!(sent[1].0, "get /services?offset=1");

    let args = ["--json", "service", "list", "web1"];
    let (outcome, _) = served(&args, &[("200 OK", last)], None, false);
    assert!(outcome.stdout.contains("sshd"), "{}", outcome.stdout);
}

#[test]
fn the_level_of_a_server_is_read_and_set() {
    let cases = [
        ("off", None),
        ("view", None),
        ("manage", None),
        ("full", Some(0)),
    ];
    for (level, until) in cases {
        let until = until.map_or_else(|| "null".to_owned(), |time: i64| time.to_string());
        let answer = format!(r#"{{"level":"{level}","full_until_unix_ms":{until}}}"#);
        let (outcome, sent) = served(
            &["server", "level", "web1"],
            &[("200 OK", &answer)],
            None,
            false,
        );
        assert_eq!(outcome.code, 0, "{}", outcome.stderr);
        assert!(outcome.stdout.starts_with(level), "{}", outcome.stdout);
        assert_eq!(sent[0].0, "get /management");
    }
    let answer = r#"{"level":"off","full_until_unix_ms":null}"#;
    for level in ["off", "view", "manage"] {
        let (outcome, sent) = served(
            &["--json", "server", "level", "web1", level],
            &[("200 OK", answer)],
            None,
            false,
        );
        assert_eq!(outcome.stdout, format!("{answer}\n"), "{}", outcome.stderr);
        assert_eq!(sent[0].0, "put /management");
        assert_eq!(sent[0].1, format!(r#"{{"level":"{level}"}}"#));
    }
}
