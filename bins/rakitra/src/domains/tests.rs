use crate::testing::*;
use crate::{EXIT_FAILURE, EXIT_NOT_FOUND, EXIT_OK, EXIT_USAGE};

const PROJECT: &str = "01936f3e-1a2b-7c3d-8e4f-5a6b7c8d9e01";
const ENVIRONMENT: &str = "01936f3e-1a2b-7c3d-8e4f-5a6b7c8d9e02";
const APP: &str = "01936f3e-1a2b-7c3d-8e4f-5a6b7c8d9e03";
const SHOP: &str = "01936f3e-1a2b-7c3d-8e4f-5a6b7c8d9e04";
const WILD: &str = "01936f3e-1a2b-7c3d-8e4f-5a6b7c8d9e05";
/// 2026-12-17 10:46:30 UTC.
const AT: i64 = 1_797_504_390_000;

fn listings() -> String {
    format!(
        r#"{{"apps":[{{"id":"{APP}","name":"web","project_id":"{PROJECT}","project_name":"shop","environment_id":"{ENVIRONMENT}","environment_name":"prod"}}]}}"#
    )
}

const NO_CERTIFICATE: &str = r#"{"state":"none","failures":0}"#;

fn domain(id: &str, host: &str) -> String {
    with_certificate(id, host, NO_CERTIFICATE)
}

fn with_certificate(id: &str, host: &str, certificate: &str) -> String {
    format!(
        r#"{{"id":"{id}","app_id":"{APP}","host":"{host}","created_at_unix_ms":{AT},"certificate":{certificate}}}"#
    )
}

fn redirect(id: &str, host: &str, target: &str) -> String {
    format!(
        r#"{{"id":"{id}","app_id":"{APP}","host":"{host}","redirect_to":"{target}","created_at_unix_ms":{AT},"certificate":{NO_CERTIFICATE}}}"#
    )
}

fn domains() -> String {
    format!(
        r#"{{"domains":[{},{}]}}"#,
        domain(SHOP, "shop.example.com"),
        domain(WILD, "*.example.com")
    )
}

fn lines(seen: &[Seen]) -> Vec<String> {
    seen.iter()
        .map(|seen| {
            let line = seen.head.lines().next().unwrap_or_default();
            line.trim_end_matches(" http/1.1").to_owned()
        })
        .collect()
}

fn on_app(path: &str) -> String {
    path.replace("{id}", APP)
}

// --- list ------------------------------------------------------------------

#[test]
fn domain_list_prints_a_table() {
    let script = Script::new(&[("200 OK", &listings()), ("200 OK", &domains())]);

    let outcome = rakitra(&["domain", "list", "web"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(
        outcome.stdout,
        format!(
            "HOST              ID                                    ADDED (UTC)       CERTIFICATE  REDIRECTS TO\n\
             shop.example.com  {SHOP}  2026-12-17 10:46  none\n\
             *.example.com     {WILD}  2026-12-17 10:46  none\n"
        )
    );
    assert_eq!(
        lines(&script.seen()),
        [
            "get /v1/apps?name=web".to_owned(),
            on_app("get /v1/apps/{id}/domains")
        ]
    );
}

#[test]
fn domain_list_shows_where_a_domain_redirects() {
    let script = Script::new(&[
        ("200 OK", &listings()),
        (
            "200 OK",
            &format!(
                r#"{{"domains":[{},{}]}}"#,
                domain(SHOP, "example.com"),
                redirect(WILD, "www.example.com", r"example.com\u001b")
            ),
        ),
    ]);

    let outcome = rakitra(&["domain", "list", "web"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(
        outcome.stdout,
        format!(
            "HOST             ID                                    ADDED (UTC)       CERTIFICATE  REDIRECTS TO\n\
             example.com      {SHOP}  2026-12-17 10:46  none\n\
             www.example.com  {WILD}  2026-12-17 10:46  none         example.com\u{fffd}\n"
        )
    );
    script.seen();
}

#[test]
fn domain_list_says_where_each_certificate_stands() {
    let certificate = |state: &str, extra: &str| format!(r#"{{"state":"{state}"{extra}}}"#);
    let ends = r#","not_after_unix_ms":1797504390000,"failures":0"#;
    let rows = [
        ("a.example.com", certificate("valid", ends)),
        ("b.example.com", certificate("expiring", ends)),
        ("c.example.com", certificate("expired", ends)),
        (
            "d.example.com",
            certificate("needs_dns01", r#","failures":0"#),
        ),
        ("e.example.com", certificate("disabled", r#","failures":0"#)),
        ("f.example.com", certificate("revoked", r#","failures":0"#)),
        (
            "g.example.com",
            certificate(
                "none",
                r#","failures":3,"next_attempt_unix_ms":1797504390000,"last_error":"no\u001b""#,
            ),
        ),
    ];
    let body = rows
        .iter()
        .enumerate()
        .map(|(n, (host, certificate))| with_certificate(&format!("{n:0>36}"), host, certificate))
        .collect::<Vec<_>>()
        .join(",");
    let script = Script::new(&[
        ("200 OK", &listings()),
        ("200 OK", &format!(r#"{{"domains":[{body}]}}"#)),
    ]);

    let outcome = rakitra(&["domain", "list", "web"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    let cells: Vec<String> = outcome
        .stdout
        .lines()
        .skip(1)
        .map(|line| {
            line.split("  ")
                .skip(3)
                .collect::<Vec<_>>()
                .join("  ")
                .trim()
                .to_owned()
        })
        .collect();
    assert_eq!(
        cells,
        [
            "valid until 2026-12-17 10:46",
            "expiring 2026-12-17 10:46",
            "expired 2026-12-17 10:46",
            "needs DNS-01",
            "disabled (see: rakitra acme enable)",
            "unknown",
            "none, 3 failed, next try 2026-12-17 10:46",
        ]
    );
    script.seen();
}

#[test]
fn a_next_try_without_failures_is_not_shown() {
    let certificate = r#"{"state":"none","failures":0,"next_attempt_unix_ms":1797504390000}"#;
    let script = Script::new(&[
        ("200 OK", &listings()),
        (
            "200 OK",
            &format!(
                r#"{{"domains":[{}]}}"#,
                with_certificate(&format!("{:0>36}", 1), "a.example.com", certificate)
            ),
        ),
    ]);

    let outcome = rakitra(&["domain", "list", "web"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert!(!outcome.stdout.contains("next try"), "{}", outcome.stdout);
    script.seen();
}

#[test]
fn domain_list_with_json_prints_the_answer() {
    let script = Script::new(&[("200 OK", &listings()), ("200 OK", &domains())]);

    let outcome = rakitra(
        &["--json", "domain", "list", "web"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, format!("{}\n", domains()));
    script.seen();
}

#[test]
fn domain_list_cleans_what_the_server_sent() {
    let script = Script::new(&[
        ("200 OK", &listings()),
        (
            "200 OK",
            &format!(r#"{{"domains":[{}]}}"#, domain(SHOP, r"a\u001b[2Jb")),
        ),
    ]);

    let outcome = rakitra(&["domain", "list", "web"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert!(
        outcome.stdout.contains("a\u{fffd}[2Jb"),
        "{}",
        outcome.stdout
    );
    assert!(!outcome.stdout.contains('\u{1b}'));
    script.seen();
}

// --- add -------------------------------------------------------------------

#[test]
fn domain_add_sends_the_host_in_lowercase() {
    let script = Script::new(&[
        ("200 OK", &listings()),
        ("201 Created", &domain(SHOP, "shop.example.com")),
    ]);

    let outcome = rakitra(
        &["domain", "add", "web", "Shop.Example.COM"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(
        outcome.stdout,
        "Added domain shop.example.com to app web.\n"
    );
    let seen = script.seen();
    assert_eq!(lines(&seen)[1], on_app("post /v1/apps/{id}/domains"));
    assert_eq!(seen[1].body, r#"{"host":"shop.example.com"}"#);
}

#[test]
fn domain_add_takes_a_wildcard_and_prints_json() {
    let script = Script::new(&[
        ("200 OK", &listings()),
        ("201 Created", &domain(WILD, "*.example.com")),
    ]);

    let outcome = rakitra(
        &["--json", "domain", "add", "web", "*.example.com"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(
        outcome.stdout,
        format!("{}\n", domain(WILD, "*.example.com"))
    );
    assert_eq!(script.seen()[1].body, r#"{"host":"*.example.com"}"#);
}

#[test]
fn domain_add_sends_where_the_domain_redirects() {
    let script = Script::new(&[
        ("200 OK", &listings()),
        (
            "201 Created",
            &redirect(SHOP, "www.example.com", r"example.com\u001b"),
        ),
    ]);

    let outcome = rakitra(
        &[
            "domain",
            "add",
            "web",
            "www.example.com",
            "--redirect-to",
            "Example.COM",
        ],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(
        outcome.stdout,
        "Added domain www.example.com to app web; it redirects to example.com\u{fffd}.\n"
    );
    assert_eq!(
        script.seen()[1].body,
        r#"{"host":"www.example.com","redirect_to":"example.com"}"#
    );
}

#[test]
fn domain_add_refuses_a_bad_redirect_without_asking_rakitrad() {
    let (_dir, context) = nowhere();

    for target in ["*.example.com", "exa mple.com", "https://example.com", ""] {
        let outcome = rakitra(
            &[
                "domain",
                "add",
                "web",
                "www.example.com",
                "--redirect-to",
                target,
            ],
            &context,
            None,
            None,
        );

        assert_eq!(outcome.code, EXIT_USAGE, "{target}: {}", outcome.stderr);
        assert!(
            outcome.stderr.starts_with("rakitra: --redirect-to: "),
            "{}",
            outcome.stderr
        );
    }
}

#[test]
fn domain_add_refuses_a_bad_host_without_asking_rakitrad() {
    let (_dir, context) = nowhere();

    for host in [
        "exa mple.com",
        "*.",
        "*.*.example.com",
        "bad-.example.com",
        "ex\u{e4}mple.com",
        "",
    ] {
        let outcome = rakitra(&["domain", "add", "web", host], &context, None, None);

        assert_eq!(outcome.code, EXIT_USAGE, "{host}: {}", outcome.stderr);
        assert!(
            outcome.stderr.starts_with("rakitra: HOST: "),
            "{}",
            outcome.stderr
        );
        assert!(!outcome.stderr.contains("connect"), "{}", outcome.stderr);
    }
}

#[test]
fn domain_add_of_a_host_already_taken_is_a_failure() {
    let script = Script::new(&[
        ("200 OK", &listings()),
        ("409 Conflict", &error("conflict")),
    ]);

    let outcome = rakitra(
        &["domain", "add", "web", "shop.example.com"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_FAILURE);
    assert_eq!(outcome.stdout, "");
    script.seen();
}

#[test]
fn domain_add_answered_with_something_else_is_a_failure() {
    let script = Script::new(&[("200 OK", &listings()), ("201 Created", "{}")]);

    let outcome = rakitra(
        &["domain", "add", "web", "shop.example.com"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_FAILURE);
    assert_eq!(outcome.stdout, "");
    script.seen();
}

// --- delete ----------------------------------------------------------------

#[test]
fn domain_delete_finds_the_domain_by_host_and_deletes_it() {
    let script = Script::new(&[
        ("200 OK", &listings()),
        ("200 OK", &domains()),
        ("204 No Content", ""),
    ]);

    let outcome = rakitra(
        &["domain", "delete", "web", "*.EXAMPLE.com", "--yes"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "Deleted domain *.example.com of app web.\n");
    assert_eq!(
        lines(&script.seen()),
        [
            "get /v1/apps?name=web".to_owned(),
            on_app("get /v1/apps/{id}/domains"),
            format!("delete /v1/domains/{WILD}"),
        ]
    );
}

#[test]
fn domain_delete_asks_first() {
    let script = Script::new(&[
        ("200 OK", &listings()),
        ("200 OK", &domains()),
        ("204 No Content", ""),
    ]);
    let mut prompt = FakePrompt::lines(&["y"]);

    let outcome = rakitra(
        &["--json", "domain", "delete", "web", "shop.example.com"],
        &script.context,
        None,
        Some(&mut prompt),
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "");
    assert_eq!(
        prompt.asked,
        [(
            "Delete domain shop.example.com of app web? [y/N] ".to_owned(),
            false
        )]
    );
    assert_eq!(
        lines(&script.seen())[2],
        format!("delete /v1/domains/{SHOP}")
    );
}

#[test]
fn domain_delete_keeps_the_domain_on_no() {
    let (_dir, context) = nowhere();
    let mut prompt = FakePrompt::lines(&["n"]);

    let outcome = rakitra(
        &["domain", "delete", "web", "shop.example.com"],
        &context,
        None,
        Some(&mut prompt),
    );

    assert_eq!(outcome.code, EXIT_FAILURE);
    assert_eq!(outcome.stderr, "rakitra: nothing was deleted\n");
}

#[test]
fn domain_delete_of_a_host_the_app_lacks_is_not_found() {
    let script = Script::new(&[("200 OK", &listings()), ("200 OK", &domains())]);

    let outcome = rakitra(
        &["domain", "delete", "web", "example.com", "-y"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_NOT_FOUND);
    assert_eq!(
        outcome.stderr,
        "rakitra: app web has no domain example.com; see them with: rakitra domain list web\n"
    );
    assert_eq!(lines(&script.seen()).len(), 2);
}

#[test]
fn domain_delete_refuses_an_id_from_the_server_that_is_not_one() {
    let script = Script::new(&[
        ("200 OK", &listings()),
        (
            "200 OK",
            &format!(
                r#"{{"domains":[{}]}}"#,
                domain("../../v1/apps", "shop.example.com")
            ),
        ),
    ]);

    let outcome = rakitra(
        &["domain", "delete", "web", "shop.example.com", "-y"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_FAILURE);
    assert_eq!(lines(&script.seen()).len(), 2);
}

#[test]
fn domain_delete_refuses_a_bad_host_before_asking() {
    let (_dir, context) = nowhere();
    let mut prompt = FakePrompt::default();

    let outcome = rakitra(
        &["domain", "delete", "web", "not a host"],
        &context,
        None,
        Some(&mut prompt),
    );

    assert_eq!(outcome.code, EXIT_USAGE);
    assert_eq!(prompt.asked, NOT_ASKED);
}

// --- renew -----------------------------------------------------------------

#[test]
fn domain_renew_asks_for_an_order_by_host() {
    let script = Script::new(&[
        ("200 OK", &listings()),
        ("200 OK", &domains()),
        ("202 Accepted", &domain(SHOP, "shop.example.com")),
    ]);

    let outcome = rakitra(
        &["domain", "renew", "web", "SHOP.example.com"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(
        outcome.stdout,
        "Renewal of shop.example.com of app web requested; rakitrad orders it when the \
         server's order limit allows. Follow it with: rakitra domain list web\n"
    );
    assert_eq!(
        lines(&script.seen()),
        [
            "get /v1/apps?name=web".to_owned(),
            on_app("get /v1/apps/{id}/domains"),
            format!("post /v1/domains/{SHOP}/renew"),
        ]
    );
}

#[test]
fn domain_renew_with_json_prints_the_answer() {
    let script = Script::new(&[
        ("200 OK", &listings()),
        ("200 OK", &domains()),
        ("202 Accepted", &domain(WILD, "*.example.com")),
    ]);

    let outcome = rakitra(
        &["--json", "domain", "renew", "web", "*.example.com"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(
        outcome.stdout,
        format!("{}\n", domain(WILD, "*.example.com"))
    );
    script.seen();
}

#[test]
fn domain_renew_of_a_host_the_app_lacks_is_not_found() {
    let script = Script::new(&[("200 OK", &listings()), ("200 OK", &domains())]);

    let outcome = rakitra(
        &["domain", "renew", "web", "example.com"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_NOT_FOUND);
    assert_eq!(
        outcome.stderr,
        "rakitra: app web has no domain example.com; see them with: rakitra domain list web\n"
    );
    assert_eq!(lines(&script.seen()).len(), 2);
}

#[test]
fn domain_renew_reports_what_the_server_refuses() {
    for (status, code, message) in [
        (
            "409 Conflict",
            "certificate_not_due",
            "the certificate is valid for more than 30 days; it is renewed then",
        ),
        (
            "429 Too Many Requests",
            "too_many_requests",
            "too many requests; try again later",
        ),
    ] {
        let script = Script::new(&[
            ("200 OK", &listings()),
            ("200 OK", &domains()),
            (
                status,
                &format!(r#"{{"error":{{"code":"{code}","message":"{message}"}}}}"#),
            ),
        ]);

        let outcome = rakitra(
            &["domain", "renew", "web", "shop.example.com"],
            &script.context,
            None,
            None,
        );

        assert_eq!(outcome.code, EXIT_FAILURE, "{code}");
        assert!(outcome.stderr.contains(message), "{}", outcome.stderr);
        script.seen();
    }
}

#[test]
fn domain_renew_refuses_a_bad_host_without_asking_rakitrad() {
    let (_dir, context) = nowhere();

    let outcome = rakitra(
        &["domain", "renew", "web", "not a host"],
        &context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_USAGE);
}

// --- every command ---------------------------------------------------------

const EVERY_COMMAND: [&[&str]; 4] = [
    &["domain", "list", "web"],
    &["domain", "add", "web", "shop.example.com"],
    &["domain", "delete", "web", "shop.example.com", "--yes"],
    &["domain", "renew", "web", "shop.example.com"],
];

#[test]
fn every_domain_command_reports_an_app_that_is_not_there() {
    for args in EVERY_COMMAND {
        let script = Script::new(&[("200 OK", r#"{"apps":[]}"#)]);

        let outcome = rakitra(args, &script.context, None, None);

        assert_eq!(outcome.code, EXIT_NOT_FOUND, "{args:?}: {}", outcome.stderr);
        script.seen();
    }
}

#[test]
fn every_domain_command_refuses_a_bad_app_name() {
    let (_dir, context) = nowhere();
    for args in EVERY_COMMAND {
        let mut args = args.to_vec();
        args[2] = "Web";

        let outcome = rakitra(&args, &context, None, None);

        assert_eq!(outcome.code, EXIT_USAGE, "{args:?}: {}", outcome.stderr);
        assert!(!outcome.stderr.contains("connect"), "{}", outcome.stderr);
    }
}
