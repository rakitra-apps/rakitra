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
