use crate::testing::*;
use crate::{EXIT_FAILURE, EXIT_NOT_FOUND, EXIT_OK, EXIT_USAGE};

const ID: &str = "01936f3e-1a2b-7c3d-8e4f-5a6b7c8d9e01";
/// 2026-12-17 10:46:30 UTC.
const AT: i64 = 1_797_504_390_000;
const CONFIG: &str = r#"{"zone":"example.com"}"#;
const SECRET: &str = "cf-token-secret-77";

fn provider(name: &str, kind: &str, config: &str) -> String {
    let config = config.replace('"', "\\\"");
    format!(
        r#"{{"id":"{ID}","name":"{name}","kind":"{kind}","config":"{config}","created_at_unix_ms":{AT}}}"#
    )
}

fn listed() -> String {
    format!(
        r#"{{"providers":[{},{}]}}"#,
        provider("cf", "cloudflare", CONFIG),
        provider("ns1", "rfc2136", "{}")
    )
}

fn first_line(seen: &Seen) -> String {
    let line = seen.head.lines().next().unwrap_or_default();
    line.trim_end_matches(" http/1.1").to_owned()
}

// --- list ------------------------------------------------------------------

#[test]
fn list_prints_a_table_without_credentials() {
    let script = Script::new(&[("200 OK", &listed())]);

    let outcome = rakitra(&["dns", "list"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(
        outcome.stdout,
        "NAME  KIND        ADDED (UTC)       CONFIG\n\
         cf    cloudflare  2026-12-17 10:46  {\"zone\":\"example.com\"}\n\
         ns1   rfc2136     2026-12-17 10:46  {}\n"
    );
    assert_eq!(first_line(&script.seen()[0]), "get /v1/dns-providers");
}

#[test]
fn list_json_prints_the_answer_as_sent() {
    let script = Script::new(&[("200 OK", &listed())]);

    let outcome = rakitra(&["--json", "dns", "list"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, format!("{}\n", listed()));
    script.seen();
}

#[test]
fn list_of_none_prints_only_the_header() {
    let script = Script::new(&[("200 OK", r#"{"providers":[]}"#)]);

    let outcome = rakitra(&["dns", "list"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert!(outcome.stdout.starts_with("NAME"), "{}", outcome.stdout);
    assert_eq!(outcome.stdout.lines().count(), 1);
    script.seen();
}

#[test]
fn list_shows_no_control_characters_from_the_server() {
    let script = Script::new(&[(
        "200 OK",
        &format!(
            r#"{{"providers":[{{"id":"{ID}","name":"a\u001b[2Jb","kind":"x","config":"{{}}","created_at_unix_ms":0}}]}}"#
        ),
    )]);

    let outcome = rakitra(&["dns", "list"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert!(!outcome.stdout.contains('\u{1b}'));
    script.seen();
}

// --- add -------------------------------------------------------------------

#[test]
fn add_asks_for_the_credentials_without_echo_and_never_prints_them() {
    let script = Script::new(&[("201 Created", &provider("cf", "cloudflare", CONFIG))]);
    let mut prompt = FakePrompt::lines(&[SECRET]);

    let outcome = rakitra(
        &[
            "dns",
            "add",
            "cf",
            "--kind",
            "cloudflare",
            "--config",
            CONFIG,
        ],
        &script.context,
        None,
        Some(&mut prompt),
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert!(
        outcome
            .stdout
            .starts_with("Added DNS provider cf (cloudflare)."),
        "{}",
        outcome.stdout
    );
    assert_eq!(prompt.asked, [("Credentials for cf: ".to_owned(), true)]);
    assert!(!outcome.stdout.contains(SECRET) && !outcome.stderr.contains(SECRET));
    let seen = script.seen();
    assert_eq!(first_line(&seen[0]), "post /v1/dns-providers");
    assert_eq!(
        seen[0].body,
        format!(
            r#"{{"name":"cf","kind":"cloudflare","config":"{}","credentials":"{SECRET}"}}"#,
            CONFIG.replace('"', "\\\"")
        )
    );
}

#[test]
fn add_reads_the_credentials_from_stdin_without_a_terminal() {
    let script = Script::new(&[("201 Created", &provider("ns1", "rfc2136", "{}"))]);

    let outcome = rakitra(
        &["dns", "add", "ns1", "--kind", "rfc2136"],
        &script.context,
        Some("tsig-secret\n"),
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    let seen = script.seen();
    assert!(seen[0].body.contains(r#""credentials":"tsig-secret""#));
    // The config is `{}` when none is given.
    assert!(seen[0].body.contains(r#""config":"{}""#));
}

#[test]
fn add_reads_credentials_and_config_from_files() {
    let script = Script::new(&[("201 Created", &provider("cf", "cloudflare", CONFIG))]);
    let credentials = script.dir.path().join("credentials");
    std::fs::write(&credentials, format!("{SECRET}\n")).unwrap();
    let config = script.dir.path().join("config.json");
    std::fs::write(&config, CONFIG).unwrap();

    let outcome = rakitra(
        &[
            "--json",
            "dns",
            "add",
            "cf",
            "--kind",
            "cloudflare",
            "--config-file",
            config.to_str().unwrap(),
            "--from-file",
            credentials.to_str().unwrap(),
        ],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(
        outcome.stdout,
        format!("{}\n", provider("cf", "cloudflare", CONFIG))
    );
    let seen = script.seen();
    assert!(
        seen[0]
            .body
            .contains(&format!(r#""credentials":"{SECRET}""#))
    );
}

#[test]
fn add_refuses_what_rakitrad_would_refuse_and_sends_nothing() {
    let (dir, context) = nowhere();
    let long = dir.path().join("long");
    std::fs::write(&long, "x".repeat(4097)).unwrap();
    let long = long.to_str().unwrap();
    let ok_name = ["dns", "add", "cf", "--kind", "cloudflare"];
    let too_long = "a".repeat(64);

    let cases: [(Vec<&str>, &str); 9] = [
        (
            vec!["dns", "add", "Bad_Name", "--kind", "cloudflare"],
            "x\n",
        ),
        (vec!["dns", "add", "-cf", "--kind", "cloudflare"], "x\n"),
        (vec!["dns", "add", "cf-", "--kind", "cloudflare"], "x\n"),
        (vec!["dns", "add", &too_long, "--kind", "cloudflare"], "x\n"),
        (vec!["dns", "add", "cf", "--kind", "Cloud Flare"], "x\n"),
        ([&ok_name[..], &["--config", "[1]"]].concat(), "x\n"),
        ([&ok_name[..], &["--config", "not json"]].concat(), "x\n"),
        (ok_name.to_vec(), ""),
        ([&ok_name[..], &["--from-file", long]].concat(), ""),
    ];
    for (args, stdin) in cases {
        let outcome = rakitra(&args, &context, Some(stdin), None);

        assert_eq!(outcome.code, EXIT_USAGE, "{args:?}: {}", outcome.stderr);
        assert_eq!(outcome.stdout, "", "{args:?}");
    }
}

#[test]
fn add_refuses_a_config_over_2048_bytes() {
    let (_dir, context) = nowhere();
    let big = format!(r#"{{"k":"{}"}}"#, "v".repeat(2048));

    let outcome = rakitra(
        &["dns", "add", "cf", "--kind", "cloudflare", "--config", &big],
        &context,
        Some("x\n"),
        None,
    );

    assert_eq!(outcome.code, EXIT_USAGE, "{}", outcome.stderr);
}

#[test]
fn add_takes_a_config_of_exactly_2048_bytes() {
    let (_dir, context) = nowhere();
    let fill = 2048 - r#"{"k":""}"#.len();
    let exact = format!(r#"{{"k":"{}"}}"#, "v".repeat(fill));
    assert_eq!(exact.len(), 2048);

    let outcome = rakitra(
        &[
            "dns",
            "add",
            "cf",
            "--kind",
            "cloudflare",
            "--config",
            &exact,
        ],
        &context,
        Some("x\n"),
        None,
    );

    // Past the config check: the server is what cannot be reached.
    assert_ne!(outcome.code, EXIT_USAGE, "{}", outcome.stderr);
}

#[test]
fn add_takes_one_config_source_only() {
    let (_dir, context) = nowhere();

    let outcome = rakitra(
        &[
            "dns",
            "add",
            "cf",
            "--kind",
            "cloudflare",
            "--config",
            "{}",
            "--config-file",
            "/nonexistent",
        ],
        &context,
        Some("x\n"),
        None,
    );

    assert_eq!(outcome.code, EXIT_USAGE, "{}", outcome.stderr);
}

#[test]
fn add_refused_by_the_provider_reports_failure_without_the_secret() {
    let script = Script::new(&[("422 Unprocessable Entity", &error("dns_provider_invalid"))]);

    let outcome = rakitra(
        &["dns", "add", "cf", "--kind", "cloudflare"],
        &script.context,
        Some(&format!("{SECRET}\n")),
        None,
    );

    assert_eq!(outcome.code, EXIT_USAGE);
    assert_eq!(outcome.stdout, "");
    assert!(!outcome.stderr.contains(SECRET), "{}", outcome.stderr);
    script.seen();
}

#[test]
fn add_of_a_taken_name_passes_the_conflict_on() {
    let script = Script::new(&[("409 Conflict", &error("name_taken"))]);

    let outcome = rakitra(
        &["dns", "add", "cf", "--kind", "cloudflare"],
        &script.context,
        Some("x\n"),
        None,
    );

    assert_eq!(outcome.code, EXIT_FAILURE);
    script.seen();
}

// --- remove ----------------------------------------------------------------

#[test]
fn remove_deletes_by_name() {
    let script = Script::new(&[("204 No Content", "")]);

    let outcome = rakitra(&["dns", "remove", "cf", "-y"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "Deleted DNS provider cf.\n");
    assert_eq!(first_line(&script.seen()[0]), "delete /v1/dns-providers/cf");
}

#[test]
fn remove_without_yes_or_a_terminal_sends_nothing() {
    let script = Script::new(&[]);

    let outcome = rakitra(&["dns", "remove", "cf"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_USAGE);
    assert!(outcome.stderr.contains("--yes"), "{}", outcome.stderr);
    assert!(script.seen().is_empty());
}

#[test]
fn remove_of_an_unknown_provider_is_not_found() {
    let script = Script::new(&[("404 Not Found", &error("not_found"))]);

    let outcome = rakitra(
        &["dns", "remove", "nope", "-y"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_NOT_FOUND, "{}", outcome.stderr);
    script.seen();
}

#[test]
fn remove_of_a_name_that_could_steer_the_path_sends_nothing() {
    let (_dir, context) = nowhere();

    for bad in ["../users", "a/b", "A", ""] {
        let outcome = rakitra(&["dns", "remove", bad, "-y"], &context, None, None);

        assert_eq!(outcome.code, EXIT_USAGE, "{bad}: {}", outcome.stderr);
    }
}

#[test]
fn a_name_or_kind_of_the_wrong_shape_is_refused_before_any_request() {
    let (_dir, context) = nowhere();
    let long = "a".repeat(33);
    for args in [
        &["dns", "remove", "-cf", "--yes"][..],
        &["dns", "remove", "cf-", "--yes"],
        &["dns", "remove", "C F", "--yes"],
        &["dns", "add", "cf", "--kind", ""],
        &["dns", "add", "cf", "--kind", &long],
        &["dns", "add", "cf", "--kind", "Cloud"],
    ] {
        let outcome = rakitra(args, &context, None, None);

        assert_eq!(outcome.code, EXIT_USAGE, "{args:?}: {}", outcome.stderr);
    }
}
