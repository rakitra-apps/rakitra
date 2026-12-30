//! Tests of `rakitra member`.

use crate::EXIT_OK;
use crate::testing::*;

const PROJECT: &str = "01936f3e-1a2b-7c3d-8e4f-5a6b7c8d9e01";
const ENVIRONMENT: &str = "01936f3e-1a2b-7c3d-8e4f-5a6b7c8d9e02";

fn projects() -> String {
    format!(r#"{{"projects":[{{"id":"{PROJECT}","name":"shop","created_at_unix_ms":1}}]}}"#)
}

fn environments() -> String {
    format!(
        r#"{{"environments":[{{"id":"{ENVIRONMENT}","project_id":"{PROJECT}","name":"prod","created_at_unix_ms":1}}]}}"#
    )
}

fn grant(username: &str, role: &str, environment: &str) -> String {
    format!(
        r#"{{"username":"{username}","role":"{role}","project_id":"{PROJECT}","environment_id":{environment}}}"#
    )
}

/// The method and path of each request, as `get /v1/databases`.
fn lines(seen: &[Seen]) -> Vec<String> {
    seen.iter()
        .map(|seen| {
            let line = seen.head.lines().next().unwrap_or_default();
            line.trim_end_matches(" http/1.1").to_owned()
        })
        .collect()
}

#[test]
fn list_of_a_project_names_the_environment_of_each_grant() {
    let grants = format!(
        r#"{{"grants":[{},{},{}]}}"#,
        grant("ana", "admin", "null"),
        grant("budi", "viewer", &format!("\"{ENVIRONMENT}\"")),
        grant("cici", "developer", "\"gone\""),
    );
    let script = Script::new(&[
        ("200 OK", &projects()),
        ("200 OK", &grants),
        ("200 OK", &projects()),
        ("200 OK", &environments()),
    ]);

    let outcome = rakitra(&["member", "list", "shop"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    for wanted in ["all", "prod", "gone", "admin", "viewer", "developer"] {
        assert!(outcome.stdout.contains(wanted), "{}", outcome.stdout);
    }
    assert_eq!(
        lines(&script.seen())[1],
        format!("get /v1/projects/{PROJECT}/grants")
    );
}

#[test]
fn list_of_a_project_as_json_asks_for_no_environment_names() {
    let grants = format!(r#"{{"grants":[{}]}}"#, grant("ana", "admin", "null"));
    let script = Script::new(&[("200 OK", &projects()), ("200 OK", &grants)]);

    let outcome = rakitra(
        &["--json", "member", "list", "shop"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.stdout, format!("{grants}\n"), "{}", outcome.stderr);
    assert_eq!(script.seen().len(), 2);
}

#[test]
fn list_of_an_environment_keeps_to_it() {
    let grants = format!(
        r#"{{"grants":[{}]}}"#,
        grant("budi", "viewer", &format!("\"{ENVIRONMENT}\"")),
    );
    let script = Script::new(&[
        ("200 OK", &projects()),
        ("200 OK", &environments()),
        ("200 OK", &grants),
    ]);

    let outcome = rakitra(
        &["member", "list", "shop", "-e", "prod"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert!(outcome.stdout.contains("prod"), "{}", outcome.stdout);
    assert_eq!(
        lines(&script.seen())[2],
        format!("get /v1/environments/{ENVIRONMENT}/grants")
    );
}

#[test]
fn add_gives_each_role() {
    for role in ["viewer", "developer", "admin"] {
        for json in [false, true] {
            let made = grant("budi", role, "null");
            let script = Script::new(&[("200 OK", &projects()), ("200 OK", &made)]);
            let mut args = vec!["member", "add", "shop", "budi", "--role", role];
            if json {
                args.push("--json");
            }

            let outcome = rakitra(&args, &script.context, None, None);

            assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
            assert_eq!(
                outcome
                    .stdout
                    .contains(&format!("budi is now {role} of project shop.")),
                !json,
                "{}",
                outcome.stdout
            );
            let seen = script.seen();
            assert_eq!(
                lines(&seen)[1],
                format!("put /v1/projects/{PROJECT}/grants")
            );
            assert!(seen[1].body.contains(role), "{}", seen[1].body);
        }
    }
}

#[test]
fn remove_takes_the_role_on_the_scope_named() {
    let script = Script::new(&[("200 OK", &projects()), ("204 No Content", "")]);
    let outcome = rakitra(
        &["member", "remove", "shop", "budi"],
        &script.context,
        None,
        None,
    );
    assert_eq!(
        outcome.stdout, "Removed the role of budi on project shop.\n",
        "{}",
        outcome.stderr
    );
    assert_eq!(
        lines(&script.seen())[1],
        format!("delete /v1/projects/{PROJECT}/grants/budi")
    );

    let script = Script::new(&[
        ("200 OK", &projects()),
        ("200 OK", &environments()),
        ("204 No Content", ""),
    ]);
    let outcome = rakitra(
        &["member", "remove", "shop", "budi", "-e", "prod", "--json"],
        &script.context,
        None,
        None,
    );
    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "");
    assert_eq!(
        lines(&script.seen())[2],
        format!("delete /v1/environments/{ENVIRONMENT}/grants/budi")
    );
}

#[test]
fn every_member_command_passes_on_a_refusal_and_refuses_a_bad_name() {
    for args in [
        &["member", "list", "shop"][..],
        &["member", "add", "shop", "budi", "--role", "viewer"],
        &["member", "remove", "shop", "budi"],
    ] {
        let refused = error("forbidden");
        let script = Script::new(&[("403 Forbidden", &refused)]);

        let outcome = rakitra(args, &script.context, None, None);

        assert!(
            outcome.stderr.contains("forbidden said"),
            "{args:?} {}",
            outcome.stderr
        );
        script.seen();
    }
    for args in [
        &["member", "list", "../x"][..],
        &["member", "list", "shop", "-e", "../x"],
        &["member", "add", "shop", "../x", "--role", "viewer"],
        &["member", "remove", "shop", "../x"],
    ] {
        let script = Script::new(&[]);

        let outcome = rakitra(args, &script.context, None, None);

        assert_eq!(
            outcome.code,
            crate::EXIT_USAGE,
            "{args:?} {}",
            outcome.stderr
        );
        assert!(script.seen().is_empty());
    }
}
