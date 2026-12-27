use std::fs::File;

use rakitra_api::MAX_UPLOAD_BYTES;

use crate::testing::*;
use crate::{EXIT_FAILURE, EXIT_NOT_FOUND, EXIT_OK, EXIT_USAGE};

use super::archive;

const PROJECT: &str = "01936f3e-1a2b-7c3d-8e4f-5a6b7c8d9e01";
const ENVIRONMENT: &str = "01936f3e-1a2b-7c3d-8e4f-5a6b7c8d9e02";
const APP: &str = "01936f3e-1a2b-7c3d-8e4f-5a6b7c8d9e03";
const DEPLOYMENT: &str = "01936f3e-1a2b-7c3d-8e4f-5a6b7c8d9e04";
const OLDER: &str = "01936f3e-1a2b-7c3d-8e4f-5a6b7c8d9e05";
const RELEASE: &str = "01936f3e-1a2b-7c3d-8e4f-5a6b7c8d9e06";
const EARLIER: &str = "01936f3e-1a2b-7c3d-8e4f-5a6b7c8d9e07";
const LONG_AGO: &str = "01936f3e-1a2b-7c3d-8e4f-5a6b7c8d9e08";
/// 2026-12-17 10:46:30 UTC.
const AT: i64 = 1_797_504_390_000;

fn listings() -> String {
    format!(
        r#"{{"apps":[{{"id":"{APP}","name":"web","project_id":"{PROJECT}","project_name":"shop","environment_id":"{ENVIRONMENT}","environment_name":"prod"}}]}}"#
    )
}

fn deployment(id: &str, kind: &str, state: &str, failure: &str, finished: &str) -> String {
    format!(
        r#"{{"id":"{id}","app_id":"{APP}","release_id":null,"kind":"{kind}","state":"{state}","failure":{failure},"actor":"user:ana","created_at_unix_ms":{AT},"finished_at_unix_ms":{finished}}}"#
    )
}

fn queued() -> String {
    deployment(DEPLOYMENT, "git", "queued", "null", "null")
}

fn release(id: &str, live: bool, live_at: &str) -> String {
    format!(
        r#"{{"id":"{id}","app_id":"{APP}","program_place":"release","program":"bin/server","args":["--port","8080"],"live":{live},"created_at_unix_ms":{AT},"live_at_unix_ms":{live_at}}}"#
    )
}

/// The method and path of each request, as `get /v1/apps?name=web`.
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

const FOLLOW: &str =
    "Follow it with: rakitra deployment show 01936f3e-1a2b-7c3d-8e4f-5a6b7c8d9e04\n";

// --- deploy --------------------------------------------------------------

#[test]
fn deploy_asks_for_a_deployment_from_git_and_says_how_to_follow_it() {
    let script = Script::new(&[("200 OK", &listings()), ("202 Accepted", &queued())]);
    script.keep(TOKEN);

    let outcome = rakitra(&["deploy", "web"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(
        outcome.stdout,
        format!("Deployment of app web is queued as deployment {DEPLOYMENT}.\n{FOLLOW}")
    );
    let seen = script.seen();
    assert_eq!(
        lines(&seen),
        [
            "get /v1/apps?name=web".to_owned(),
            on_app("post /v1/apps/{id}/deployments")
        ]
    );
    assert!(
        seen[1].head.contains("content-type: application/json\r\n"),
        "{}",
        seen[1].head
    );
    assert_eq!(seen[1].body, r#"{"kind":"git"}"#);
}

#[test]
fn deploy_of_a_container_app_asks_for_its_image() {
    let container = listings().replace(r#""name":"web""#, r#""name":"web","runtime":"podman""#);
    let cases: [(&[&str], &str, &str); 3] = [
        (&["deploy", "web"], &container, r#"{"kind":"image"}"#),
        (
            &["deploy", "web", "--image", "ghcr.io/me/web:2"],
            &container,
            r#"{"kind":"image","image":"ghcr.io/me/web:2"}"#,
        ),
        // For a native app too: rakitrad says why that cannot be.
        (
            &["deploy", "web", "--image", "ghcr.io/me/web:2"],
            &listings(),
            r#"{"kind":"image","image":"ghcr.io/me/web:2"}"#,
        ),
    ];
    for (args, listed, body) in cases {
        let script = Script::new(&[("200 OK", listed), ("202 Accepted", &queued())]);
        script.keep(TOKEN);

        let outcome = rakitra(args, &script.context, None, None);

        assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
        assert_eq!(script.seen()[1].body, body, "{args:?}");
    }
}

#[test]
fn deploy_takes_an_image_or_a_source_not_both() {
    let (dir, context) = nowhere();
    let path = dir.path().to_str().unwrap();

    for source in ["--archive", "--dir"] {
        let outcome = rakitra(
            &["deploy", "web", "--image", "ghcr.io/me/web:2", source, path],
            &context,
            None,
            None,
        );

        assert_eq!(outcome.code, EXIT_USAGE, "{}", outcome.stderr);
        assert!(
            outcome.stderr.contains("cannot be used with"),
            "{}",
            outcome.stderr
        );
    }
}

#[test]
fn deploy_json_prints_the_answer_as_sent() {
    let script = Script::new(&[("200 OK", &listings()), ("202 Accepted", &queued())]);

    let outcome = rakitra(&["deploy", "web", "--json"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, format!("{}\n", queued()));
    script.seen();
}

#[test]
fn deploy_of_an_app_without_a_git_source_says_so() {
    let script = Script::new(&[
        ("200 OK", &listings()),
        ("409 Conflict", &error("no_git_source")),
    ]);

    let outcome = rakitra(&["deploy", "web"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_FAILURE);
    assert_eq!(outcome.stdout, "");
    assert_eq!(outcome.stderr, "rakitra: no_git_source said\n");
    script.seen();
}

#[test]
fn deploy_of_an_app_that_does_not_exist_is_not_found() {
    let script = Script::new(&[("200 OK", r#"{"apps":[]}"#)]);

    let outcome = rakitra(&["deploy", "web"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_NOT_FOUND);
    assert_eq!(script.seen().len(), 1);
}

#[test]
fn deploy_an_archive_streams_the_file_as_gzip() {
    let script = Script::new(&[
        ("200 OK", &listings()),
        (
            "202 Accepted",
            &deployment(DEPLOYMENT, "upload", "queued", "null", "null"),
        ),
    ]);
    let file = script.dir.path().join("web.tar.gz");
    std::fs::write(&file, "pretend this is gzip").unwrap();

    let outcome = rakitra(
        &["deploy", "web", "--archive", file.to_str().unwrap()],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(
        outcome.stdout,
        format!("Deployment of app web is queued as deployment {DEPLOYMENT}.\n{FOLLOW}")
    );
    let seen = script.seen();
    assert_eq!(
        seen[1].head.lines().next(),
        Some(&*on_app("post /v1/apps/{id}/deployments http/1.1"))
    );
    assert!(
        seen[1].head.contains("content-type: application/gzip\r\n"),
        "{}",
        seen[1].head
    );
    assert!(
        seen[1].head.contains("content-length: 20\r\n"),
        "{}",
        seen[1].head
    );
    assert_eq!(seen[1].body, "pretend this is gzip");
}

#[test]
fn deploy_an_archive_again_after_the_password_sends_it_whole() {
    let queued = deployment(DEPLOYMENT, "upload", "queued", "null", "null");
    let script = Script::new(&[
        ("200 OK", &listings()),
        ("403 Forbidden", &error("reauth_required")),
        ("200 OK", &good()),
        ("200 OK", &listings()),
        ("202 Accepted", &queued),
    ]);
    script.keep(OLD);
    let file = script.dir.path().join("web.tar.gz");
    std::fs::write(&file, "archive").unwrap();
    let mut prompt = FakePrompt::lines(&["pw"]);

    let outcome = rakitra(
        &["deploy", "web", "--archive", file.to_str().unwrap()],
        &script.context,
        None,
        Some(&mut prompt),
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    let seen = script.seen();
    assert_eq!(seen.len(), 5);
    assert_eq!(seen[1].body, "archive");
    assert_eq!(seen[4].body, "archive");
}

#[test]
fn deploy_an_archive_that_cannot_be_used_sends_nothing() {
    let (dir, context) = nowhere();
    let missing = dir.path().join("missing.tar.gz");
    let large = dir.path().join("large.tar.gz");
    File::create(&large)
        .unwrap()
        .set_len(MAX_UPLOAD_BYTES + 1)
        .unwrap();

    for (file, said) in [
        (&missing, "rakitra: --archive: cannot open the file: "),
        (
            &dir.path().to_path_buf(),
            "rakitra: --archive: not a regular file\n",
        ),
        (
            &large,
            "rakitra: --archive: the file has 536870913 bytes, and rakitrad takes at most \
             536870912\n",
        ),
    ] {
        let outcome = rakitra(
            &["deploy", "web", "--archive", file.to_str().unwrap()],
            &context,
            None,
            None,
        );

        assert_eq!(outcome.code, EXIT_USAGE, "{}", outcome.stderr);
        assert!(outcome.stderr.starts_with(said), "{}", outcome.stderr);
    }
}

#[test]
fn deploy_a_directory_streams_it_packed_as_rakitrad_unpacks_it() {
    let queued = deployment(DEPLOYMENT, "upload", "queued", "null", "null");
    let script = Script::new(&[("200 OK", &listings()), ("202 Accepted", &queued)]);
    script.keep(TOKEN);
    let site = script.dir.path().join("site");
    std::fs::create_dir_all(site.join("public")).unwrap();
    std::fs::write(site.join("public/index.html"), "<p>hi</p>").unwrap();
    std::fs::create_dir_all(site.join(".git")).unwrap();
    std::fs::write(site.join(".git/HEAD"), "ref").unwrap();

    let outcome = rakitra(
        &["deploy", "web", "--dir", site.to_str().unwrap()],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(
        outcome.stdout,
        format!("Deployment of app web is queued as deployment {DEPLOYMENT}.\n{FOLLOW}")
    );
    let seen = script.seen();
    let head = &seen[1].head;
    assert_eq!(
        head.lines().next(),
        Some(&*on_app("post /v1/apps/{id}/deployments http/1.1"))
    );
    assert!(
        head.contains("content-type: application/gzip\r\n"),
        "{head}"
    );
    assert!(head.contains("transfer-encoding: chunked\r\n"), "{head}");
    assert!(!head.contains("content-length"), "{head}");
    let dest = rakitra_testkit::private_dir().unwrap();
    let options = rakitra_build::Extract {
        max_bytes: 1 << 20,
        max_entries: 10,
        strip: 0,
        symlinks: rakitra_build::Symlinks::Inside,
    };
    rakitra_build::extract_tar_gz(&seen[1].bytes[..], dest.path(), &options).unwrap();
    assert_eq!(
        std::fs::read_to_string(dest.path().join("public/index.html")).unwrap(),
        "<p>hi</p>"
    );
    assert!(!dest.path().join(".git").exists());
}

#[test]
fn deploy_a_directory_again_after_the_password_packs_it_again() {
    let queued = deployment(DEPLOYMENT, "upload", "queued", "null", "null");
    let script = Script::new(&[
        ("200 OK", &listings()),
        ("403 Forbidden", &error("reauth_required")),
        ("200 OK", &good()),
        ("200 OK", &listings()),
        ("202 Accepted", &queued),
    ]);
    script.keep(OLD);
    let site = script.dir.path().join("site");
    std::fs::create_dir(&site).unwrap();
    std::fs::write(site.join("app.js"), "console.log(1)").unwrap();
    let mut prompt = FakePrompt::lines(&["pw"]);

    let outcome = rakitra(
        &["deploy", "web", "--dir", site.to_str().unwrap()],
        &script.context,
        None,
        Some(&mut prompt),
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    let seen = script.seen();
    assert_eq!(seen.len(), 5);
    assert_ne!(seen[1].bytes.len(), 0);
    assert_eq!(seen[4].bytes, seen[1].bytes);
}

#[test]
fn deploy_a_directory_that_cannot_be_packed_sends_nothing() {
    let (dir, context) = nowhere();
    let file = dir.path().join("app.tar.gz");
    std::fs::write(&file, "").unwrap();
    let with_fifo = dir.path().join("site");
    std::fs::create_dir(&with_fifo).unwrap();
    let made = std::process::Command::new("mkfifo")
        .arg(with_fifo.join("pipe"))
        .status()
        .unwrap();
    assert!(made.success());

    for (path, said) in [
        (&file, "rakitra: --dir: not a directory\n".to_owned()),
        (
            &with_fifo,
            format!(
                "rakitra: --dir: {}/pipe is a FIFO, which rakitrad does not take\n",
                with_fifo.display()
            ),
        ),
    ] {
        let outcome = rakitra(
            &["deploy", "web", "--dir", path.to_str().unwrap()],
            &context,
            None,
            None,
        );

        assert_eq!(outcome.code, EXIT_USAGE, "{}", outcome.stderr);
        assert_eq!(outcome.stderr, said);
    }
}

#[test]
fn deploy_takes_an_archive_or_a_directory_not_both() {
    let (dir, context) = nowhere();
    let path = dir.path().to_str().unwrap();

    let outcome = rakitra(
        &["deploy", "web", "--archive", path, "--dir", path],
        &context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_USAGE, "{}", outcome.stderr);
    assert!(
        outcome.stderr.contains("cannot be used with"),
        "{}",
        outcome.stderr
    );
}

#[test]
fn deploy_an_archive_that_is_a_fifo_is_refused_without_waiting_for_a_writer() {
    let (dir, context) = nowhere();
    let fifo = dir.path().join("fifo.tar.gz");
    let made = std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .unwrap();
    assert!(made.success());

    let outcome = rakitra(
        &["deploy", "web", "--archive", fifo.to_str().unwrap()],
        &context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_USAGE, "{}", outcome.stderr);
    assert_eq!(outcome.stderr, "rakitra: --archive: not a regular file\n");
}

#[test]
fn an_archive_may_have_as_many_bytes_as_rakitrad_takes() {
    let dir = rakitra_testkit::private_dir().unwrap();
    let file = dir.path().join("full.tar.gz");
    File::create(&file)
        .unwrap()
        .set_len(MAX_UPLOAD_BYTES)
        .unwrap();

    let (_, length) = archive(&file).unwrap();

    assert_eq!(length, MAX_UPLOAD_BYTES);
}

#[test]
fn deploy_with_a_bad_app_name_sends_nothing() {
    let (_dir, context) = nowhere();

    let outcome = rakitra(&["deploy", "Web"], &context, None, None);

    assert_eq!(outcome.code, EXIT_USAGE, "{}", outcome.stderr);
    assert!(!outcome.stderr.contains("connect"), "{}", outcome.stderr);
}

#[test]
fn a_queued_answer_that_is_not_a_deployment_is_a_failure() {
    let script = Script::new(&[("200 OK", &listings()), ("202 Accepted", "{}")]);

    let outcome = rakitra(&["deploy", "web"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_FAILURE);
    assert_eq!(outcome.stdout, "");
    script.seen();
}

// --- deployment ----------------------------------------------------------

fn deployments() -> String {
    format!(
        r#"{{"deployments":[{},{}]}}"#,
        deployment(DEPLOYMENT, "git", "building", "null", "null"),
        deployment(
            OLDER,
            "upload",
            "failed",
            r#""build_failed""#,
            &(AT + 60_000).to_string()
        ),
    )
}

#[test]
fn deployment_list_prints_a_row_per_deployment() {
    let script = Script::new(&[("200 OK", &listings()), ("200 OK", &deployments())]);

    let outcome = rakitra(&["deployment", "list", "web"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(
        outcome.stdout,
        format!(
            "ID                                    KIND    STATE                  ACTOR     CREATED (UTC)     FINISHED (UTC)\n\
             {DEPLOYMENT}  git     building               user:ana  2026-12-17 10:46  -\n\
             {OLDER}  upload  failed (build_failed)  user:ana  2026-12-17 10:46  2026-12-17 10:47\n"
        )
    );
    let seen = script.seen();
    assert_eq!(
        seen[1].head.lines().next(),
        Some(&*on_app("get /v1/apps/{id}/deployments http/1.1"))
    );
}

#[test]
fn deployment_list_passes_on_its_limit_and_where_to_start() {
    let script = Script::new(&[("200 OK", &listings()), ("200 OK", r#"{"deployments":[]}"#)]);

    let outcome = rakitra(
        &[
            "deployment",
            "list",
            "web",
            "--limit",
            "100",
            "--before",
            OLDER,
        ],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    let seen = script.seen();
    assert_eq!(
        lines(&seen)[1],
        on_app(&format!(
            "get /v1/apps/{{id}}/deployments?before={OLDER}&limit=100"
        ))
    );
}

#[test]
fn deployment_list_with_only_a_limit_sends_only_the_limit() {
    let script = Script::new(&[("200 OK", &listings()), ("200 OK", r#"{"deployments":[]}"#)]);

    let outcome = rakitra(
        &["deployment", "list", "web", "--limit", "1", "--json"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "{\"deployments\":[]}\n");
    assert_eq!(
        lines(&script.seen())[1],
        on_app("get /v1/apps/{id}/deployments?limit=1")
    );
}

#[test]
fn deployment_list_refuses_a_bad_limit_or_start_before_sending() {
    let (_dir, context) = nowhere();

    for args in [
        &["deployment", "list", "web", "--limit", "0"][..],
        &["deployment", "list", "web", "--limit", "101"],
        &["deployment", "list", "web", "--limit", "-1"],
        &["deployment", "list", "web", "--before", "d1"],
        &["deployment", "list", "Web"],
        &["deployment", "show", "not-an-id"],
    ] {
        let outcome = rakitra(args, &context, None, None);

        assert_eq!(outcome.code, EXIT_USAGE, "{args:?}: {}", outcome.stderr);
        assert!(!outcome.stderr.contains("connect"), "{}", outcome.stderr);
    }
}

#[test]
fn deployment_show_prints_one_deployment() {
    let shown = format!(
        r#"{{"id":"{OLDER}","app_id":"{APP}","release_id":"{RELEASE}","kind":"rollback","state":"live","failure":null,"actor":"webhook:github","created_at_unix_ms":{AT},"finished_at_unix_ms":{AT}}}"#
    );
    let script = Script::new(&[("200 OK", &shown)]);

    let outcome = rakitra(&["deployment", "show", OLDER], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(
        outcome.stdout,
        format!(
            "id              {OLDER}\n\
             app             {APP}\n\
             kind            rollback\n\
             state           live\n\
             release         {RELEASE}\n\
             actor           webhook:github\n\
             created (UTC)   2026-12-17 10:46\n\
             finished (UTC)  2026-12-17 10:46\n"
        )
    );
    assert_eq!(
        lines(&script.seen()),
        [format!("get /v1/deployments/{OLDER}")]
    );
}

#[test]
fn deployment_show_of_a_running_one_has_no_release_or_end_yet() {
    let script = Script::new(&[("200 OK", &queued())]);

    let outcome = rakitra(
        &["deployment", "show", DEPLOYMENT],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert!(
        outcome.stdout.contains("\nrelease         none\n"),
        "{}",
        outcome.stdout
    );
    assert!(
        outcome.stdout.ends_with("\nfinished (UTC)  -\n"),
        "{}",
        outcome.stdout
    );
    script.seen();
}

#[test]
fn deployment_show_json_and_not_found() {
    let script = Script::new(&[("200 OK", &queued())]);
    let outcome = rakitra(
        &["deployment", "show", DEPLOYMENT, "--json"],
        &script.context,
        None,
        None,
    );
    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, format!("{}\n", queued()));
    script.seen();

    let script = Script::new(&[("404 Not Found", &error("not_found"))]);
    let outcome = rakitra(
        &["deployment", "show", DEPLOYMENT],
        &script.context,
        None,
        None,
    );
    assert_eq!(outcome.code, EXIT_NOT_FOUND);
    assert_eq!(outcome.stderr, "rakitra: not_found said\n");
    script.seen();
}

#[test]
fn deployment_show_of_an_answer_that_is_not_a_deployment_is_a_failure() {
    let script = Script::new(&[("200 OK", "[]")]);

    let outcome = rakitra(
        &["deployment", "show", DEPLOYMENT],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_FAILURE);
    script.seen();
}

#[test]
fn values_from_a_later_server_show_as_unknown() {
    let later = format!(
        r#"{{"id":"{DEPLOYMENT}","app_id":"{APP}","release_id":null,"kind":"canary","state":"paused","failure":"out_of_disk","actor":"a","created_at_unix_ms":0,"finished_at_unix_ms":null}}"#
    );
    let script = Script::new(&[("200 OK", &later)]);

    let outcome = rakitra(
        &["deployment", "show", DEPLOYMENT],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert!(
        outcome.stdout.contains("\nkind            unknown\n"),
        "{}",
        outcome.stdout
    );
    assert!(
        outcome
            .stdout
            .contains("\nstate           unknown (unknown)\n"),
        "{}",
        outcome.stdout
    );
    script.seen();
}

#[test]
fn text_from_the_server_cannot_steer_the_terminal() {
    let hostile = format!(
        r#"{{"id":"{DEPLOYMENT}","app_id":"{APP}","release_id":null,"kind":"git","state":"queued","failure":null,"actor":"user:\u001b[2Jx","created_at_unix_ms":0,"finished_at_unix_ms":null}}"#
    );
    let script = Script::new(&[("200 OK", &hostile)]);

    let outcome = rakitra(
        &["deployment", "show", DEPLOYMENT],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert!(!outcome.stdout.contains('\u{1b}'), "{}", outcome.stdout);
    script.seen();
}

#[test]
fn a_queued_id_with_control_characters_is_shown_cleaned() {
    let hostile =
        deployment("d\u{1b}[2J", "git", "queued", "null", "null").replace('\u{1b}', "\\u001b");
    let script = Script::new(&[("200 OK", &listings()), ("202 Accepted", &hostile)]);

    let outcome = rakitra(&["deploy", "web"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert!(!outcome.stdout.contains('\u{1b}'), "{}", outcome.stdout);
    assert!(
        outcome.stdout.contains("deployment d\u{fffd}[2J."),
        "{}",
        outcome.stdout
    );
    script.seen();
}

// --- release -------------------------------------------------------------

#[test]
fn release_list_prints_a_row_per_release() {
    let releases = format!(
        r#"{{"releases":[{},{}]}}"#,
        release(RELEASE, true, &AT.to_string()),
        release(EARLIER, false, "null"),
    );
    let script = Script::new(&[("200 OK", &listings()), ("200 OK", &releases)]);

    let outcome = rakitra(&["release", "list", "web"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(
        outcome.stdout,
        format!(
            "ID                                    LIVE  PROGRAM     CREATED (UTC)     LAST LIVE (UTC)\n\
             {RELEASE}  live  bin/server  2026-12-17 10:46  2026-12-17 10:46\n\
             {EARLIER}  -     bin/server  2026-12-17 10:46  never\n"
        )
    );
    assert_eq!(
        lines(&script.seen())[1],
        on_app("get /v1/apps/{id}/releases")
    );
}

#[test]
fn release_list_json_prints_the_answer_as_sent() {
    let script = Script::new(&[("200 OK", &listings()), ("200 OK", r#"{"releases":[]}"#)]);

    let outcome = rakitra(
        &["release", "list", "web", "--json"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "{\"releases\":[]}\n");
    script.seen();
}

#[test]
fn release_list_with_a_bad_app_name_sends_nothing() {
    let (_dir, context) = nowhere();

    let outcome = rakitra(&["release", "list", "-x"], &context, None, None);

    assert_eq!(outcome.code, EXIT_USAGE, "{}", outcome.stderr);
}

// --- rollback ------------------------------------------------------------

fn rollback_queued() -> String {
    deployment(DEPLOYMENT, "rollback", "queued", "null", "null")
}

#[test]
fn rollback_to_a_named_release_asks_for_it() {
    let script = Script::new(&[
        ("200 OK", &listings()),
        ("202 Accepted", &rollback_queued()),
    ]);

    let outcome = rakitra(&["rollback", "web", EARLIER], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(
        outcome.stdout,
        format!(
            "Rollback of app web to release {EARLIER} is queued as deployment {DEPLOYMENT}.\n{FOLLOW}"
        )
    );
    let seen = script.seen();
    assert_eq!(lines(&seen)[1], on_app("post /v1/apps/{id}/deployments"));
    assert_eq!(
        seen[1].body,
        format!(r#"{{"kind":"rollback","release_id":"{EARLIER}"}}"#)
    );
}

#[test]
fn rollback_without_a_release_goes_back_to_the_one_live_last_before() {
    // Newest first by creation; the one live last is not the newest.
    let releases = format!(
        r#"{{"releases":[{},{},{},{}]}}"#,
        release(RELEASE, false, &(AT - 1000).to_string()),
        release(EARLIER, false, "null"),
        release(LONG_AGO, true, &AT.to_string()),
        release(OLDER, false, &(AT - 500).to_string()),
    );
    let script = Script::new(&[
        ("200 OK", &listings()),
        ("200 OK", &releases),
        ("202 Accepted", &rollback_queued()),
    ]);

    let outcome = rakitra(&["rollback", "web"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    let seen = script.seen();
    assert_eq!(
        lines(&seen),
        [
            "get /v1/apps?name=web".to_owned(),
            on_app("get /v1/apps/{id}/releases"),
            on_app("post /v1/apps/{id}/deployments"),
        ]
    );
    assert_eq!(
        seen[2].body,
        format!(r#"{{"kind":"rollback","release_id":"{OLDER}"}}"#)
    );
}

#[test]
fn rollback_without_an_earlier_release_is_not_found() {
    let releases = format!(
        r#"{{"releases":[{},{}]}}"#,
        release(RELEASE, true, &AT.to_string()),
        release(EARLIER, false, "null"),
    );
    let script = Script::new(&[("200 OK", &listings()), ("200 OK", &releases)]);

    let outcome = rakitra(&["rollback", "web"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_NOT_FOUND);
    assert_eq!(
        outcome.stderr,
        "rakitra: app web has no earlier release to go back to; see them with: \
         rakitra release list web\n"
    );
    assert_eq!(script.seen().len(), 2);
}

#[test]
fn rollback_of_a_stopped_app_goes_back_before_the_release_live_last() {
    let releases = format!(
        r#"{{"releases":[{},{},{}]}}"#,
        release(RELEASE, false, &AT.to_string()),
        release(EARLIER, false, &(AT - 1000).to_string()),
        release(LONG_AGO, false, &(AT - 2000).to_string()),
    );
    let script = Script::new(&[
        ("200 OK", &listings()),
        ("200 OK", &releases),
        ("202 Accepted", &rollback_queued()),
    ]);

    let outcome = rakitra(&["rollback", "web"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(
        script.seen()[2].body,
        format!(r#"{{"kind":"rollback","release_id":"{EARLIER}"}}"#)
    );
}

#[test]
fn rollback_of_a_stopped_app_with_one_release_ever_live_is_not_found() {
    let releases = format!(
        r#"{{"releases":[{},{}]}}"#,
        release(RELEASE, false, &AT.to_string()),
        release(EARLIER, false, "null"),
    );
    let script = Script::new(&[("200 OK", &listings()), ("200 OK", &releases)]);

    let outcome = rakitra(&["rollback", "web"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_NOT_FOUND, "{}", outcome.stderr);
    assert_eq!(script.seen().len(), 2);
}

#[test]
fn rollback_json_prints_the_answer_as_sent() {
    let script = Script::new(&[
        ("200 OK", &listings()),
        ("202 Accepted", &rollback_queued()),
    ]);

    let outcome = rakitra(
        &["rollback", "web", EARLIER, "--json"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, format!("{}\n", rollback_queued()));
    script.seen();
}

#[test]
fn rollback_to_a_release_that_was_never_live_is_refused_by_rakitrad() {
    let script = Script::new(&[
        ("200 OK", &listings()),
        ("409 Conflict", &error("conflict")),
    ]);

    let outcome = rakitra(&["rollback", "web", EARLIER], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_FAILURE);
    assert_eq!(outcome.stderr, "rakitra: conflict said\n");
    script.seen();
}

#[test]
fn rollback_with_a_bad_app_or_release_sends_nothing() {
    let (_dir, context) = nowhere();

    for args in [&["rollback", "Web"][..], &["rollback", "web", "r1"]] {
        let outcome = rakitra(args, &context, None, None);

        assert_eq!(outcome.code, EXIT_USAGE, "{args:?}: {}", outcome.stderr);
        assert!(!outcome.stderr.contains("connect"), "{}", outcome.stderr);
    }
}

#[test]
fn rollback_when_the_releases_cannot_be_read_fails() {
    let script = Script::new(&[("200 OK", &listings()), ("200 OK", "{}")]);

    let outcome = rakitra(&["rollback", "web"], &script.context, None, None);

    assert_eq!(outcome.code, EXIT_FAILURE);
    assert_eq!(script.seen().len(), 2);
}

// --- every command of an app ---------------------------------------------

/// Every command that names an app.
const EVERY_COMMAND: [&[&str]; 6] = [
    &["deploy", "web"],
    &["deployment", "list", "web"],
    &["release", "list", "web"],
    &["rollback", "web"],
    &["rollback", "web", EARLIER],
    &["deployment", "show", DEPLOYMENT],
];

#[test]
fn every_command_of_an_app_that_does_not_exist_is_not_found() {
    for args in &EVERY_COMMAND[..5] {
        let script = Script::new(&[("200 OK", r#"{"apps":[]}"#)]);

        let outcome = rakitra(args, &script.context, None, None);

        assert_eq!(outcome.code, EXIT_NOT_FOUND, "{args:?}: {}", outcome.stderr);
        assert_eq!(script.seen().len(), 1, "{args:?}");
    }
}

#[test]
fn every_command_refuses_an_app_id_that_is_not_one() {
    let odd = listings().replace(APP, "../../v1/users");
    for args in &EVERY_COMMAND[..5] {
        let script = Script::new(&[("200 OK", &odd)]);

        let outcome = rakitra(args, &script.context, None, None);

        assert_eq!(outcome.code, EXIT_FAILURE, "{args:?}: {}", outcome.stderr);
        assert_eq!(script.seen().len(), 1, "{args:?}");
    }
}

#[test]
fn every_command_says_what_rakitrad_refused() {
    for args in EVERY_COMMAND {
        let lookup = args[1] != "show";
        let answers: &[(&str, &str)] = if lookup {
            &[
                ("200 OK", &listings()),
                ("500 Internal Server Error", &error("internal")),
            ]
        } else {
            &[("500 Internal Server Error", &error("internal"))]
        };
        let script = Script::new(answers);

        let outcome = rakitra(args, &script.context, None, None);

        assert_eq!(outcome.code, EXIT_FAILURE, "{args:?}: {}", outcome.stderr);
        assert_eq!(outcome.stderr, "rakitra: internal said\n", "{args:?}");
        script.seen();
    }
}

#[test]
fn every_command_refuses_a_remote_it_does_not_know_before_sending() {
    let (_dir, context) = nowhere();
    for args in EVERY_COMMAND {
        let args: Vec<&str> = ["--remote", "No Such"]
            .iter()
            .chain(args)
            .copied()
            .collect();

        let outcome = rakitra(&args, &context, None, None);

        assert_eq!(outcome.code, EXIT_USAGE, "{args:?}: {}", outcome.stderr);
    }
}
