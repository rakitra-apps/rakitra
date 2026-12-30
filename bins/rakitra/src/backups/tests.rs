//! Tests of `rakitra backup`.

use super::command;
use crate::testing::*;
use crate::{EXIT_OK, EXIT_USAGE};

const DATABASE: &str = "01936f3e-1a2b-7c3d-8e4f-5a6b7c8d9d01";
const ENVIRONMENT: &str = "01936f3e-1a2b-7c3d-8e4f-5a6b7c8d9e02";
const BACKUP: &str = "01936f3e-1a2b-7c3d-8e4f-5a6b7c8d9b01";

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

fn backup(state: &str) -> String {
    format!(
        r#"{{"id":"{BACKUP}","database_id":"{DATABASE}","name":"main","engine":"postgres","state":"{state}","size_bytes":2048,"created_at_unix_ms":1797504390000}}"#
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
fn a_backup_is_of_one_database_or_of_rakitras_own() {
    let takes = |line: &str| {
        command()
            .try_get_matches_from(line.split_whitespace())
            .is_ok()
    };

    assert!(takes("backup run shop"));
    assert!(takes("backup run --rakitra"));
    assert!(takes("backup schedule --rakitra --every 24 --keep 7"));
    assert!(takes("backup unschedule --rakitra"));
    assert!(!takes("backup run"));
    assert!(!takes("backup run shop --rakitra"));
    assert!(!takes("backup schedule --every 24 --keep 7"));
    assert!(!takes("backup unschedule"));
}

#[test]
fn storage_show_prints_what_is_set_without_a_secret() {
    let set = r#"{"storage":{"endpoint":"https://s3.example","region":"auto","bucket":"b","prefix":"p/","access_key_id":"AK"}}"#;
    for (body, wanted) in [
        (set, "https://s3.example"),
        ("{}", "No backup storage is set."),
    ] {
        let script = Script::new(&[("200 OK", body)]);

        let outcome = rakitra(&["backup", "storage", "show"], &script.context, None, None);

        assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
        assert!(outcome.stdout.contains(wanted), "{}", outcome.stdout);
        assert_eq!(lines(&script.seen()), ["get /v1/backup-storage"]);
    }
}

#[test]
fn storage_show_with_json_prints_the_answer() {
    let script = Script::new(&[("200 OK", "{}")]);

    let outcome = rakitra(
        &["--json", "backup", "storage", "show"],
        &script.context,
        None,
        None,
    );

    assert_eq!(outcome.stdout, "{}\n", "{}", outcome.stderr);
    script.seen();
}

#[test]
fn storage_set_reads_the_secret_without_echo() {
    let script = Script::new(&[("204 No Content", "")]);
    let mut prompt = FakePrompt::lines(&["hush"]);

    let outcome = rakitra(
        &[
            "backup",
            "storage",
            "set",
            "--endpoint",
            "https://s3.example",
            "--region",
            "auto",
            "--bucket",
            "b",
            "--access-key-id",
            "AK",
        ],
        &script.context,
        None,
        Some(&mut prompt),
    );

    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert!(prompt.asked[0].1, "the secret must be hidden");
    assert!(!outcome.stdout.contains("hush"), "{}", outcome.stdout);
    let seen = script.seen();
    assert_eq!(lines(&seen), ["put /v1/backup-storage"]);
    assert!(seen[0].body.contains("hush"), "{}", seen[0].body);
}

#[test]
fn storage_remove_asks_first() {
    let script = Script::new(&[("204 No Content", "")]);

    let outcome = rakitra(
        &["backup", "storage", "remove", "--yes"],
        &script.context,
        None,
        None,
    );

    assert_eq!(
        outcome.stdout, "Removed the backup storage.\n",
        "{}",
        outcome.stderr
    );
    assert_eq!(lines(&script.seen()), ["delete /v1/backup-storage"]);

    let script = Script::new(&[]);
    let mut prompt = FakePrompt::lines(&[""]);
    let outcome = rakitra(
        &["backup", "storage", "remove"],
        &script.context,
        None,
        Some(&mut prompt),
    );
    assert_ne!(outcome.code, EXIT_OK);
    assert!(script.seen().is_empty());
}

#[test]
fn run_starts_a_backup_of_one_database_or_of_rakitras_own() {
    for json in [false, true] {
        let script = Script::new(&[
            ("200 OK", &databases()),
            ("202 Accepted", &backup("running")),
        ]);
        let mut args = vec!["backup", "run", "main"];
        if json {
            args.push("--json");
        }
        let outcome = rakitra(&args, &script.context, None, None);
        assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
        assert_eq!(outcome.stdout.contains("Backing up main"), !json);
        assert_eq!(
            lines(&script.seen())[1],
            format!("post /v1/databases/{DATABASE}/backups")
        );

        let script = Script::new(&[("202 Accepted", &backup("running"))]);
        let mut args = vec!["backup", "run", "--rakitra"];
        if json {
            args.push("--json");
        }
        let outcome = rakitra(&args, &script.context, None, None);
        assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
        assert_eq!(outcome.stdout.contains("Rakitra's database"), !json);
        assert_eq!(lines(&script.seen()), ["post /v1/backups"]);
    }
}

#[test]
fn schedule_and_unschedule_of_a_database() {
    let script = Script::new(&[("200 OK", &databases()), ("204 No Content", "")]);
    let outcome = rakitra(
        &["backup", "schedule", "main", "--every", "24", "--keep", "7"],
        &script.context,
        None,
        None,
    );
    assert_eq!(
        outcome.stdout, "Backing up main every 24 hours, keeping 7.\n",
        "{}",
        outcome.stderr
    );
    let seen = script.seen();
    assert_eq!(
        lines(&seen)[1],
        format!("put /v1/databases/{DATABASE}/backup-schedule")
    );
    assert_eq!(seen[1].body, r#"{"interval_hours":24,"keep":7}"#);

    let script = Script::new(&[("200 OK", &databases()), ("204 No Content", "")]);
    let outcome = rakitra(
        &["backup", "unschedule", "main", "--json"],
        &script.context,
        None,
        None,
    );
    assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "");
    assert_eq!(
        lines(&script.seen())[1],
        format!("delete /v1/databases/{DATABASE}/backup-schedule")
    );
}

#[test]
fn schedule_and_unschedule_of_rakitras_own() {
    let script = Script::new(&[("204 No Content", "")]);
    let outcome = rakitra(
        &[
            "backup",
            "schedule",
            "--rakitra",
            "--every",
            "1",
            "--keep",
            "1",
        ],
        &script.context,
        None,
        None,
    );
    assert!(
        outcome.stdout.contains("every 1 hours"),
        "{}",
        outcome.stderr
    );
    assert_eq!(lines(&script.seen()), ["put /v1/backup-schedule"]);

    let script = Script::new(&[("204 No Content", "")]);
    let outcome = rakitra(
        &["backup", "unschedule", "--rakitra"],
        &script.context,
        None,
        None,
    );
    assert!(outcome.stdout.contains("Stopped"), "{}", outcome.stderr);
    assert_eq!(lines(&script.seen()), ["delete /v1/backup-schedule"]);
}

#[test]
fn schedule_refuses_values_out_of_range() {
    for (every, keep) in [("0", "1"), ("721", "1"), ("1", "0"), ("1", "366")] {
        let script = Script::new(&[]);

        let outcome = rakitra(
            &[
                "backup", "schedule", "main", "--every", every, "--keep", keep,
            ],
            &script.context,
            None,
            None,
        );

        assert_eq!(outcome.code, EXIT_USAGE, "{every} {keep}");
        assert!(script.seen().is_empty());
    }
}

#[test]
fn list_of_every_backup_says_how_rakitras_own_is_scheduled() {
    let listed = format!(r#"{{"backups":[{}]}}"#, backup("stored"));
    for (own, wanted) in [
        (
            r#"{"schedule":{"interval_hours":6,"keep":2}}"#,
            "every 6 hours, keeping 2",
        ),
        ("{}", "no backup schedule"),
    ] {
        let script = Script::new(&[("200 OK", &listed), ("200 OK", own)]);

        let outcome = rakitra(&["backup", "list"], &script.context, None, None);

        assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
        assert!(outcome.stdout.contains("2.0K"), "{}", outcome.stdout);
        assert!(outcome.stdout.contains(wanted), "{}", outcome.stdout);
        assert_eq!(
            lines(&script.seen()),
            ["get /v1/backups", "get /v1/backup-schedule"]
        );
    }

    let script = Script::new(&[("200 OK", &listed)]);
    let outcome = rakitra(&["--json", "backup", "list"], &script.context, None, None);
    assert_eq!(outcome.stdout, format!("{listed}\n"), "{}", outcome.stderr);
    script.seen();
}

#[test]
fn list_of_a_database_never_restored_or_as_json_says_nothing_of_a_restore() {
    let none = r#"{"backups":[]}"#;
    for args in [
        &["backup", "list", "main"][..],
        &["--json", "backup", "list", "main"][..],
    ] {
        let script = Script::new(&[("200 OK", &databases()), ("200 OK", none)]);

        let outcome = rakitra(args, &script.context, None, None);

        assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
        assert!(
            !outcome.stdout.contains("Last restore:"),
            "{}",
            outcome.stdout
        );
        script.seen();
    }
}

#[test]
fn list_of_a_database_shows_the_last_restore() {
    let failed = format!(
        r#"{{"backups":[],"restore":{{"backup_id":"{BACKUP}","state":"failed","error":"disk\u001b full","started_at_unix_ms":0}}}}"#
    );
    let done = format!(
        r#"{{"backups":[],"restore":{{"backup_id":"{BACKUP}","state":"done","started_at_unix_ms":0}}}}"#
    );
    for body in [&failed, &done] {
        let script = Script::new(&[("200 OK", &databases()), ("200 OK", body)]);

        let outcome = rakitra(&["backup", "list", "main"], &script.context, None, None);

        assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
        assert!(
            outcome.stdout.contains("Last restore:"),
            "{}",
            outcome.stdout
        );
        assert_eq!(outcome.stdout.contains("full"), body == &failed);
        assert!(!outcome.stdout.contains('\u{1b}'));
        script.seen();
    }
}

#[test]
fn restore_asks_first_and_names_the_backup() {
    for json in [false, true] {
        let answer =
            format!(r#"{{"backup_id":"{BACKUP}","state":"running","started_at_unix_ms":1}}"#);
        let script = Script::new(&[("200 OK", &databases()), ("202 Accepted", &answer)]);
        let mut args = vec!["backup", "restore", "main", BACKUP, "--yes"];
        if json {
            args.push("--json");
        }

        let outcome = rakitra(&args, &script.context, None, None);

        assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stderr);
        assert_eq!(outcome.stdout.contains("Restoring main"), !json);
        let seen = script.seen();
        assert_eq!(
            lines(&seen)[1],
            format!("post /v1/databases/{DATABASE}/restore")
        );
        assert!(seen[1].body.contains(BACKUP));
    }

    let script = Script::new(&[]);
    let mut prompt = FakePrompt::lines(&["no"]);
    let outcome = rakitra(
        &["backup", "restore", "main", BACKUP],
        &script.context,
        None,
        Some(&mut prompt),
    );
    assert_ne!(outcome.code, EXIT_OK);
    assert!(script.seen().is_empty());
}

#[test]
fn every_backup_command_passes_on_a_refusal() {
    for args in [
        &["backup", "list"][..],
        &["backup", "list", "main"],
        &["backup", "run", "main"],
        &["backup", "run", "--rakitra"],
        &["backup", "restore", "main", BACKUP, "--yes"],
        &["backup", "schedule", "main", "--every", "1", "--keep", "1"],
        &[
            "backup",
            "schedule",
            "--rakitra",
            "--every",
            "1",
            "--keep",
            "1",
        ],
        &["backup", "unschedule", "main"],
        &["backup", "unschedule", "--rakitra"],
        &["backup", "storage", "show"],
        &["backup", "storage", "remove", "--yes"],
    ] {
        let refused = r#"{"error":{"code":"forbidden","message":"forbidden said"}}"#;
        let script = Script::new(&[("403 Forbidden", refused)]);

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
fn an_answer_that_cannot_be_read_is_an_error() {
    for args in [
        &["backup", "run", "--rakitra"][..],
        &["backup", "storage", "show"],
        &["backup", "list"],
    ] {
        let script = Script::new(&[("200 OK", "1")]);

        let outcome = rakitra(args, &script.context, None, None);

        assert_ne!(outcome.code, EXIT_OK, "{args:?} {}", outcome.stdout);
        script.seen();
    }
}
