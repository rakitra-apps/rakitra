//! Tests that run each command against a config it cannot read and against
//! a server that answers with nonsense, so every command's early failures
//! are walked the same way.

use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt as _;

use crate::EXIT_OK;
use crate::testing::*;

/// Commands that call rakitrad, with the arguments that make them valid.
const COMMANDS: &[&[&str]] = &[
    &["project", "list"],
    &["project", "create", "shop"],
    &["project", "delete", "shop"],
    &["environment", "list", "shop"],
    &["environment", "create", "shop", "prod"],
    &["environment", "delete", "shop", "prod"],
    &["app", "list"],
    &["app", "show", "web"],
    &["app", "delete", "web"],
    &["app", "container", "web"],
    &["domain", "list", "web"],
    &["domain", "add", "web", "web.example.com"],
    &["domain", "renew", "web", "web.example.com"],
    &["domain", "delete", "web", "web.example.com"],
    &["panel", "domain"],
    &["panel", "domain", "panel.example.com"],
    &["panel", "status"],
    &["panel", "mode", "public"],
    &["panel", "confirm"],
    &["server", "list"],
    &["server", "add", "w1"],
    &["server", "remove", "w1"],
    &["dns", "list"],
    &["dns", "remove", "cf"],
    &["session", "list"],
    &["session", "revoke", "11111111-1111-7111-8111-111111111111"],
    &["logs", "web"],
    &["deployment", "list", "web"],
    &["env", "list", "web"],
    &["git", "show", "web"],
    &["version"],
];

#[test]
fn a_config_that_cannot_be_read_stops_every_command_before_it_asks_anything() {
    for args in COMMANDS.iter().chain(OF_A_SERVER).chain(OF_AN_APP) {
        let (_dir, context) = nowhere();
        let path = context.config.clone().unwrap();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, b"{}").unwrap();
        fs::set_permissions(&path, Permissions::from_mode(0o644)).unwrap();

        let outcome = rakitra(args, &context, Some("pw\n"), None);

        assert_ne!(outcome.code, EXIT_OK, "{args:?}: {}", outcome.stdout);
        assert!(
            outcome.stderr.contains("config"),
            "{args:?}: {}",
            outcome.stderr
        );
    }
}

#[test]
fn a_server_that_answers_with_nonsense_fails_every_command() {
    let nonsense = vec![("200 OK", "nonsense"); 6];
    for args in COMMANDS.iter().chain(OF_A_SERVER).chain(OF_AN_APP) {
        let script = Script::new(&nonsense);

        let outcome = rakitra(args, &script.context, Some("pw\n"), None);

        assert_ne!(outcome.code, EXIT_OK, "{args:?}: {}", outcome.stdout);
        script.seen();
    }
}

/// Commands that look a server up by name first.
const OF_A_SERVER: &[&[&str]] = &[
    &["container", "list", "web1", "docker"],
    &["container", "show", "web1", "docker", "db"],
    &["container", "usage", "web1", "docker", "db"],
    &["container", "logs", "web1", "docker", "db"],
    &["container", "start", "web1", "docker", "db"],
    &["container", "remove", "web1", "docker", "db", "--yes"],
    &["container", "create", "web1", "docker", "db", "nginx:1"],
    &["pod", "list", "web1"],
    &["pod", "create", "web1", "p"],
    &["pod", "stop", "web1", "p"],
    &["pod", "remove", "web1", "p", "--yes"],
    &["image", "list", "web1", "docker"],
    &["image", "disk-use", "web1", "docker"],
    &["image", "pull", "web1", "docker", "nginx:1"],
    &["image", "remove", "web1", "docker", "a", "--yes"],
    &["image", "prune", "web1", "docker", "--yes"],
    &["volume", "list", "web1", "docker"],
    &["volume", "create", "web1", "docker", "data"],
    &["volume", "remove", "web1", "docker", "data", "--yes"],
    &["network", "prune", "web1", "docker", "--yes"],
    &["registry", "list", "web1"],
    &["registry", "login", "web1", "ghcr.io", "bob"],
    &["registry", "logout", "web1", "ghcr.io"],
    &["service", "list", "web1"],
    &["service", "start", "web1", "nginx"],
    &["service", "logs", "web1", "nginx"],
    &["secret", "list", "web1"],
    &["secret", "set", "web1", "key"],
    &["secret", "remove", "web1", "key", "--yes"],
    &["config", "get", "web1", "key"],
    &["server", "level", "web1"],
];

/// Commands that look an app up by name first.
const OF_AN_APP: &[&[&str]] = &[
    &["app", "connect", "web", "db", "--to", "web"],
    &["app", "disconnect", "web", "db"],
    &["app", "connections", "web"],
    &["app", "strict", "web", "on"],
];

#[test]
fn a_refusal_after_the_server_was_found_fails_every_command_of_it() {
    let server = r#"{"servers":[{"id":"01890a5d-ac96-774b-bcce-b302099a8057","name":"web1","role":"main","created_at_unix_ms":0,"certificate_expires_at_unix_ms":null,"token_expires_at_unix_ms":null}]}"#;
    let broken = error("broken");
    for args in OF_A_SERVER {
        let script = Script::new(&[("200 OK", server), ("500 Internal Server Error", &broken)]);

        let outcome = rakitra(args, &script.context, Some("pw\n"), None);

        assert_ne!(outcome.code, EXIT_OK, "{args:?}: {}", outcome.stdout);

        // A command that reads no answer back takes any success, and
        // prints none of it.
        let script = Script::new(&[("200 OK", server), ("200 OK", "nonsense")]);
        let outcome = rakitra(args, &script.context, Some("pw\n"), None);
        assert!(!outcome.stdout.contains("nonsense"), "{args:?}");
    }
}
