//! Tests of `rakitra db`.

use crate::testing::*;
use crate::{EXIT_NOT_FOUND, EXIT_OK, EXIT_USAGE};

const DATABASE: &str = "01936f3e-1a2b-7c3d-8e4f-5a6b7c8d9d01";
const ENVIRONMENT: &str = "01936f3e-1a2b-7c3d-8e4f-5a6b7c8d9e02";
const PROJECT: &str = "01936f3e-1a2b-7c3d-8e4f-5a6b7c8d9e01";
const APP: &str = "01936f3e-1a2b-7c3d-8e4f-5a6b7c8d9e03";

fn database(name: &str, engine: &str, ready: bool, busy: bool) -> String {
    format!(
        r#"{{"id":"{DATABASE}","environment_id":"{ENVIRONMENT}","name":"{name}","engine":"{engine}","runtime":"container","port":5433,"memory_bytes":268435456,"ready":{ready},"busy":{busy},"created_at_unix_ms":1,"apps":[]}}"#
    )
}

fn databases() -> String {
    format!(
        r#"{{"databases":[{}]}}"#,
        database("main", "postgres", true, false)
    )
}

fn projects() -> String {
    format!(r#"{{"projects":[{{"id":"{PROJECT}","name":"shop","created_at_unix_ms":1}}]}}"#)
}

fn environments() -> String {
    format!(
        r#"{{"environments":[{{"id":"{ENVIRONMENT}","project_id":"{PROJECT}","name":"prod","created_at_unix_ms":1}}]}}"#
    )
}

fn listings() -> String {
    format!(
        r#"{{"apps":[{{"id":"{APP}","name":"web","project_id":"{PROJECT}","project_name":"shop","environment_id":"{ENVIRONMENT}","environment_name":"prod"}}]}}"#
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
fn db_list_tells_ready_starting_and_failed_apart() {
    let body = format!(
        r#"{{"databases":[{},{},{}]}}"#,
        database("a", "postgres", true, false),
        database("b", "valkey", false, true),
        database("c", "mariadb", false, false),
    );
    let script = Script::new(&[("200 OK", &body)]);

    let outcome = rakitra(&["db", "list"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    for wanted in [
        "ready", "starting", "failed", "postgres", "valkey", "mariadb",
    ] {
        assert!(outcome.stdout.contains(wanted), "{}", outcome.stdout);
    }
    assert_eq!(lines(&script.seen()), ["get /v1/databases"]);
}

#[test]
fn db_create_sends_the_database_to_its_environment() {
    for (engine, warns) in [("postgres", false), ("mongodb", true)] {
        let script = Script::new(&[
            ("200 OK", &projects()),
            ("200 OK", &environments()),
            ("202 Accepted", &database("main", engine, false, true)),
        ]);

        let outcome = rakitra(
            &[
                "db", "create", "main", "--engine", engine, "-p", "shop", "-e", "prod", "--memory",
                "256M",
            ],
            &script.context,
            None,
            None,
        );

        assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
        assert!(
            outcome.stdout.contains("Creating database main"),
            "{}",
            outcome.stdout
        );
        assert_eq!(
            outcome.stdout.contains("MongoDB needs"),
            warns,
            "{}",
            outcome.stdout
        );
        let seen = script.seen();
        assert_eq!(
            lines(&seen)[2],
            format!("post /v1/environments/{ENVIRONMENT}/databases")
        );
        assert!(
            seen[2].body.contains("\"memory\":\"256M\""),
            "{}",
            seen[2].body
        );
    }
}

#[test]
fn db_create_with_json_prints_the_answer() {
    let made = database("main", "postgres", false, true);
    let script = Script::new(&[
        ("200 OK", &projects()),
        ("200 OK", &environments()),
        ("202 Accepted", &made),
    ]);

    let outcome = rakitra(
        &[
            "--json", "db", "create", "main", "--engine", "postgres", "-p", "shop", "-e", "prod",
            "--native",
        ],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, format!("{made}\n"));
    assert!(script.seen()[2].body.contains("\"native\":true"));
}

#[test]
fn db_delete_removes_the_database_named() {
    for json in [false, true] {
        let script = Script::new(&[("200 OK", &databases()), ("204 No Content", "")]);
        let mut args = vec!["db", "delete", "main", "--yes"];
        if json {
            args.push("--json");
        }

        let outcome = rakitra(&args, &script.context, None, None);

        assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
        assert_eq!(outcome.stdout.is_empty(), json, "{}", outcome.stdout);
        assert_eq!(
            lines(&script.seen())[1],
            format!("delete /v1/databases/{DATABASE}")
        );
    }
}

#[test]
fn db_delete_keeps_the_database_when_the_answer_is_no() {
    let script = Script::new(&[]);
    let mut prompt = FakePrompt::lines(&["n"]);

    let outcome = rakitra(
        &["db", "delete", "main"],
        &script.context,
        None,
        Some(&mut prompt),
    );

    assert_ne!(outcome.code, EXIT_OK);
    assert!(prompt.asked[0].0.contains("Delete database main"));
    assert!(script.seen().is_empty());
}

#[test]
fn db_attach_gives_the_app_the_url() {
    let attached = r#"{"ok":true}"#;
    for json in [false, true] {
        let script = Script::new(&[
            ("200 OK", &databases()),
            ("200 OK", &listings()),
            ("200 OK", attached),
        ]);
        let mut args = vec!["db", "attach", "main", "web", "--env", "PG_URL"];
        if json {
            args.push("--json");
        }

        let outcome = rakitra(&args, &script.context, None, None);

        assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
        assert_eq!(outcome.stdout.contains("Attached web to main"), !json);
        let seen = script.seen();
        assert_eq!(
            lines(&seen)[2],
            format!("post /v1/databases/{DATABASE}/apps")
        );
        assert!(seen[2].body.contains("PG_URL"), "{}", seen[2].body);
    }
}

#[test]
fn db_detach_names_the_database_and_the_app_in_the_path() {
    let script = Script::new(&[
        ("200 OK", &databases()),
        ("200 OK", &listings()),
        ("204 No Content", ""),
    ]);

    let outcome = rakitra(
        &["db", "detach", "main", "web"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "Detached web from main.\n");
    assert_eq!(
        lines(&script.seen())[2],
        format!("delete /v1/databases/{DATABASE}/apps/{APP}")
    );
}

#[test]
fn db_says_when_there_is_no_such_database() {
    let script = Script::new(&[("200 OK", r#"{"databases":[]}"#)]);

    let outcome = rakitra(
        &["db", "detach", "main", "web"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_NOT_FOUND, "{}", outcome.stderr);
    assert!(
        outcome.stderr.contains("there is no database `main`"),
        "{}",
        outcome.stderr
    );
    script.seen();
}

#[test]
fn db_refuses_a_name_that_is_not_one_before_asking_the_server() {
    let script = Script::new(&[]);

    for args in [
        &["db", "delete", "../x", "--yes"][..],
        &["db", "attach", "main", "../x"],
        &["db", "attach", "main", "web", "--env", "a b"],
    ] {
        let outcome = rakitra(args, &script.context, None, None);

        assert_eq!(outcome.code, EXIT_USAGE, "{args:?} {}", outcome.stderr);
    }
    assert!(script.seen().is_empty());
}

#[test]
fn every_db_command_passes_on_a_refusal() {
    for args in [
        &["db", "list"][..],
        &["db", "delete", "main", "--yes"],
        &["db", "attach", "main", "web"],
        &["db", "detach", "main", "web"],
        &[
            "db", "create", "main", "--engine", "valkey", "-p", "shop", "-e", "prod",
        ],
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
}

#[test]
fn an_answer_that_is_not_a_database_is_an_error() {
    let script = Script::new(&[
        ("200 OK", &projects()),
        ("200 OK", &environments()),
        ("202 Accepted", "{}"),
    ]);

    let outcome = rakitra(
        &[
            "db", "create", "main", "--engine", "valkey", "-p", "shop", "-e", "prod",
        ],
        &script.context,
        None,
        None,
    );

    assert_ne!(outcome.code, EXIT_OK, "{}", outcome.stdout);
    script.seen();
}
