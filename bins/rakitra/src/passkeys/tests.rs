//! Tests of `rakitra passkey`.

use crate::testing::*;
use crate::{EXIT_NOT_FOUND, EXIT_OK, EXIT_USAGE};

const ID: &str = "01936f3e-1a2b-7c3d-8e4f-5a6b7c8d9a02";

fn listed() -> String {
    format!(
        r#"{{"passkeys":[{{"id":"{ID}","name":"laptop","relying_party":"panel.example.com","created_at_unix_ms":0,"last_used_at_unix_ms":null}},{{"id":"{ID}","name":"phone","relying_party":"panel.example.com","created_at_unix_ms":0,"last_used_at_unix_ms":0}}]}}"#
    )
}

#[test]
fn list_shows_when_each_was_used() {
    for json in [false, true] {
        let script = Script::new(&[("200 OK", &listed())]);
        let mut args = vec!["passkey", "list"];
        if json {
            args.push("--json");
        }

        let outcome = rakitra(&args, &script.context, None, None);

        assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
        assert_eq!(
            outcome.stdout.contains("never"),
            !json,
            "{}",
            outcome.stdout
        );
        assert!(outcome.stdout.contains("laptop"), "{}", outcome.stdout);
        script.seen();
    }
}

#[test]
fn delete_finds_the_passkey_by_name() {
    let script = Script::new(&[("200 OK", &listed()), ("204 No Content", "")]);

    let outcome = rakitra(
        &["passkey", "delete", "laptop"],
        &script.context,
        None,
        None,
    );

    assert_eq!(
        outcome.stdout, "Deleted passkey laptop.\n",
        "{}",
        outcome.stderr
    );
    let seen = script.seen();
    assert!(
        seen[1]
            .head
            .starts_with(&format!("delete /v1/account/passkeys/{ID}")),
        "{}",
        seen[1].head
    );
}

#[test]
fn delete_of_a_passkey_that_is_not_there_says_so() {
    let script = Script::new(&[("200 OK", r#"{"passkeys":[]}"#)]);

    let outcome = rakitra(
        &["passkey", "delete", "laptop"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_NOT_FOUND, "{}", outcome.stderr);
    script.seen();
}

#[test]
fn delete_refuses_an_empty_name() {
    let script = Script::new(&[]);

    let outcome = rakitra(&["passkey", "delete", ""], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_USAGE, "{}", outcome.stderr);
    assert!(script.seen().is_empty());
}
