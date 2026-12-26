use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};

use super::*;
use crate::testing::*;
use crate::{EXIT_FAILURE, EXIT_USAGE};

const CERT: &str = "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n";

fn answer() -> String {
    serde_json::json!({
        "certificate_pem": CERT,
        "ca_pem": CERT.replace("AAAA", "BBBB"),
    })
    .to_string()
}

fn name() -> ServerName {
    "edge-1".parse().unwrap()
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[test]
fn a_join_writes_every_credential_with_the_right_mode() {
    let script = Script::new(&[("200 OK", &answer())]);
    let dir = rakitra_testkit::private_dir().unwrap();

    perform(
        &script.context,
        &Address::Local,
        &name(),
        "rjt1_secret",
        dir.path(),
        "main.example.com:443\n",
    )
    .unwrap();

    let seen = script.thread.join().unwrap();
    assert!(
        seen[0].head.starts_with("post /v1/agent/join"),
        "{}",
        seen[0].head
    );
    let sent: serde_json::Value = serde_json::from_str(&seen[0].body).unwrap();
    assert_eq!(sent["token"], "rjt1_secret");
    assert!(
        sent["csr_pem"]
            .as_str()
            .unwrap()
            .contains("CERTIFICATE REQUEST")
    );
    let public = sent["box_public_key"].as_str().unwrap();
    assert_eq!(public.len(), 64);
    let key = fs::read_to_string(dir.path().join("worker.key")).unwrap();
    assert!(key.contains("PRIVATE KEY"));
    // The private halves never travel.
    assert!(!seen[0].body.contains("PRIVATE KEY"));
    let box_key = fs::read_to_string(dir.path().join("box.key")).unwrap();
    assert_eq!(box_key.len(), 64);
    assert_ne!(box_key, public);
    assert_eq!(
        fs::read_to_string(dir.path().join("worker.pem")).unwrap(),
        CERT
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("main")).unwrap(),
        "main.example.com:443\n"
    );
    for private in ["worker.key", "box.key"] {
        assert_eq!(mode(&dir.path().join(private)), 0o600, "{private}");
    }
    assert_eq!(mode(&dir.path().join("worker.pem")), 0o644);
}

#[test]
fn a_refused_token_writes_nothing() {
    let script = Script::new(&[("401 Unauthorized", &error("invalid_token"))]);
    let dir = rakitra_testkit::private_dir().unwrap();

    let failure = perform(
        &script.context,
        &Address::Local,
        &name(),
        "rjt1_bad",
        dir.path(),
        "a.b:443\n",
    )
    .unwrap_err();

    assert_ne!(failure.exit, 0);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn an_answer_without_a_certificate_writes_nothing() {
    for body in [
        r#"{"certificate_pem":"junk","ca_pem":"junk"}"#.to_owned(),
        serde_json::json!({"certificate_pem": CERT, "ca_pem": ""}).to_string(),
        serde_json::json!({"certificate_pem": "x".repeat(MAX_PEM + 1), "ca_pem": CERT}).to_string(),
        "{}".to_owned(),
    ] {
        let script = Script::new(&[("200 OK", &body)]);
        let dir = rakitra_testkit::private_dir().unwrap();

        let failure = perform(
            &script.context,
            &Address::Local,
            &name(),
            "t",
            dir.path(),
            "a.b:443\n",
        )
        .unwrap_err();

        assert_ne!(failure.exit, 0, "{body}");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0, "{body}");
    }
}

#[test]
fn only_a_certificate_passes() {
    assert!(is_certificate(CERT));
    assert!(!is_certificate(""));
    assert!(!is_certificate(
        "-----BEGIN PRIVATE KEY-----\n-----END PRIVATE KEY-----\n"
    ));
    assert!(!is_certificate("-----BEGIN CERTIFICATE-----\nAAAA\n"));
}

#[test]
fn a_certificate_may_be_64_kib_and_not_a_byte_more() {
    let frame = |len: usize| {
        let (head, tail) = (
            "-----BEGIN CERTIFICATE-----\n",
            "\n-----END CERTIFICATE-----",
        );
        let fill = len - head.len() - tail.len();
        format!("{head}{}{tail}", "A".repeat(fill))
    };
    assert!(is_certificate(&frame(64 * 1024)));
    assert!(!is_certificate(&frame(64 * 1024 + 1)));
}

#[test]
fn a_directory_that_cannot_be_read_is_not_made() {
    let parent = rakitra_testkit::private_dir().unwrap();
    let file = parent.path().join("file");
    fs::write(&file, "x").unwrap();
    // Below a file the error is "not a directory", not "not found".
    let failure = check_dir(&file.join("agent")).unwrap_err();
    assert!(
        failure.message.contains("cannot read"),
        "{}",
        failure.message
    );
}

#[test]
fn a_directory_that_already_holds_credentials_is_kept() {
    let dir = rakitra_testkit::private_dir().unwrap();
    for file in FILES {
        let again = rakitra_testkit::private_dir().unwrap();
        fs::write(again.path().join(file), "x").unwrap();
        let failure = check_dir(again.path()).unwrap_err();
        assert!(failure.message.contains(file), "{}", failure.message);
    }
    check_dir(dir.path()).unwrap();
}

#[test]
fn a_state_directory_is_made_closed_and_checked() {
    let parent = rakitra_testkit::private_dir().unwrap();
    let dir = parent.path().join("agent");
    check_dir(&dir).unwrap();
    assert_eq!(mode(&dir), 0o700);

    // A file, a link, a directory open to others, a missing parent.
    let file = parent.path().join("file");
    fs::write(&file, "x").unwrap();
    assert!(check_dir(&file).is_err());
    let link = parent.path().join("link");
    symlink(&dir, &link).unwrap();
    assert!(check_dir(&link).is_err());
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o777)).unwrap();
    assert!(check_dir(&dir).unwrap_err().message.contains("writable"));
    assert!(check_dir(&parent.path().join("a/b")).is_err());
}

#[test]
fn a_failed_write_removes_what_it_wrote() {
    let dir = rakitra_testkit::private_dir().unwrap();
    // The second file is a link: `create_new` does not follow it.
    symlink("/nonexistent", dir.path().join("two")).unwrap();

    let failure = write_all(dir.path(), &[("one", "1", 0o600), ("two", "2", 0o600)]).unwrap_err();

    assert!(failure.message.contains("two"), "{}", failure.message);
    assert!(!dir.path().join("one").exists());
}

#[test]
fn join_takes_only_an_https_address_and_a_name() {
    let script = Script::new(&[]);
    let dir = rakitra_testkit::private_dir().unwrap();
    let state = dir.path().to_str().unwrap();
    for args in [
        vec![
            "join",
            "ssh://host",
            "--name",
            "edge-1",
            "--state-dir",
            state,
        ],
        vec![
            "join",
            "http://host",
            "--name",
            "edge-1",
            "--state-dir",
            state,
        ],
        vec![
            "join",
            "https://[::1]:8443",
            "--name",
            "edge-1",
            "--state-dir",
            state,
        ],
        vec![
            "join",
            "https://host",
            "--name",
            "Edge 1",
            "--state-dir",
            state,
        ],
    ] {
        let outcome = rakitra(&args, &script.context, Some("rjt1_x\n"), None);
        assert_eq!(outcome.code, EXIT_USAGE, "{args:?}: {}", outcome.stderr);
    }
    let outcome = rakitra(&["join", "https://host"], &script.context, None, None);
    assert_eq!(outcome.code, EXIT_USAGE);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn join_without_a_token_asks_for_one() {
    let script = Script::new(&[]);
    let dir = rakitra_testkit::private_dir().unwrap();
    let args = [
        "join",
        "https://127.0.0.1:1",
        "--name",
        "edge-1",
        "--no-input",
        "--state-dir",
        dir.path().to_str().unwrap(),
    ];

    let outcome = rakitra(&args, &script.context, None, None);

    assert_eq!(outcome.code, EXIT_USAGE, "{}", outcome.stderr);
    assert!(outcome.stderr.contains("join token"), "{}", outcome.stderr);
}

#[test]
fn a_server_that_cannot_be_reached_leaves_the_directory_empty() {
    let script = Script::new(&[]);
    let dir = rakitra_testkit::private_dir().unwrap();
    let args = [
        "join",
        "https://127.0.0.1:1",
        "--name",
        "edge-1",
        "--state-dir",
        dir.path().to_str().unwrap(),
    ];

    let outcome = rakitra(&args, &script.context, Some("rjt1_x\n"), None);

    assert_eq!(outcome.code, EXIT_FAILURE, "{}", outcome.stderr);
    assert!(!outcome.stderr.contains("rjt1_x"));
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
}
