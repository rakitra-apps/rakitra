use rakitra_ipc::helper::{HelperFailure, HelperRequest};
use serde_json::{Value, json};

use rakitra_core::MAX_LOG_CURSOR_LEN;

use super::*;
use crate::system::tests::{Fixture, app};

/// One line of `journalctl --output=json`.
fn record(cursor: &str, unit: &str, message: Value, priority: Value) -> String {
    let mut record = json!({
        "__CURSOR": cursor,
        "__REALTIME_TIMESTAMP": "1765000000000001",
        "__MONOTONIC_TIMESTAMP": "123",
        "_BOOT_ID": "0f1e2d3c",
        "_SYSTEMD_UNIT": unit,
    });
    record["MESSAGE"] = message;
    record["PRIORITY"] = priority;
    record.to_string()
}

fn line(cursor: &str, port: u16, message: &str) -> String {
    record(
        cursor,
        &format!("rakitra-web--{port}.service"),
        json!(message),
        json!("6"),
    )
}

fn cursor(text: &str) -> LogCursor {
    text.parse().unwrap()
}

fn read(after: Option<&str>, max: u8) -> HelperRequest {
    HelperRequest::ReadLogs {
        app: app(),
        after: after.map(cursor),
        max: LogLines::try_from(max).unwrap(),
    }
}

fn logs(response: HelperResponse) -> (Vec<LogEntry>, Option<LogCursor>) {
    match response {
        HelperResponse::Logs { entries, cursor } => (entries, cursor),
        other => panic!("not logs: {other:?}"),
    }
}

fn messages(entries: &[LogEntry]) -> Vec<&str> {
    entries.iter().map(|entry| entry.message.as_str()).collect()
}

#[test]
fn journalctl_reads_the_apps_units_only() {
    let command = command(&app(), None, LogLines::DEFAULT);
    assert_eq!(command.program, "/usr/bin/journalctl");
    assert_eq!(
        command.args,
        [
            "--no-pager",
            "--quiet",
            "--output=json",
            "--output-fields=MESSAGE,PRIORITY,_SYSTEMD_UNIT",
            "--unit=rakitra-web--*.service",
            "--lines=100",
        ]
    );
    assert_eq!(command.timeout, Some(Duration::from_secs(10)));
    let after = cursor("s=1;i=2");
    let command = command_after(&after);
    assert_eq!(command.args.last().unwrap(), "--after-cursor=s=1;i=2");
    assert_eq!(command.args.len(), 7);
}

fn command_after(after: &LogCursor) -> SystemCommand {
    command(&app(), Some(after), LogLines::MAX)
}

#[tokio::test]
async fn the_apps_entries_come_back_in_order_with_the_last_cursor() {
    let fixture = Fixture::new();
    let output = [
        line("c=1", 20001, "listening"),
        line("c=2", 20002, "second instance"),
        record(
            "c=3",
            "rakitra-web--20001.service",
            json!("warn"),
            json!("4"),
        ),
    ]
    .join("\n");
    fixture.runner().print_next(JOURNALCTL, output);

    let (entries, last) = logs(fixture.ask(read(None, 100)).await);

    assert_eq!(
        entries,
        [
            LogEntry {
                time: 1_765_000_000_000_001,
                port: "20001".parse().unwrap(),
                priority: Some(6),
                message: "listening".to_owned(),
            },
            LogEntry {
                time: 1_765_000_000_000_001,
                port: "20002".parse().unwrap(),
                priority: Some(6),
                message: "second instance".to_owned(),
            },
            LogEntry {
                time: 1_765_000_000_000_001,
                port: "20001".parse().unwrap(),
                priority: Some(4),
                message: "warn".to_owned(),
            },
        ]
    );
    assert_eq!(last, Some(cursor("c=3")));
    assert_eq!(
        fixture.ran(),
        [
            "/usr/bin/journalctl --no-pager --quiet --output=json --output-fields=MESSAGE,PRIORITY,_SYSTEMD_UNIT --unit=rakitra-web--*.service --lines=100"
        ]
    );
}

#[tokio::test]
async fn entries_of_other_units_are_left_out_but_still_move_the_cursor() {
    let fixture = Fixture::new();
    let output = [
        line("c=1", 20001, "mine"),
        record("c=2", "rakitra-webx--20001.service", json!("other app"), json!("6")),
        record("c=3", "rakitra-web-x--20001.service", json!("other app"), json!("6")),
        record("c=4", "init.scope", json!("Started rakitra-web--20001.service"), json!("6")),
        record("c=5", "ssh.service", json!("Accepted password"), json!("6")),
        record("c=6", "rakitra-web--020001.service", json!("leading zero"), json!("6")),
        record("c=7", "rakitra-web--8080.service", json!("outside the range"), json!("6")),
        record("c=8", "rakitra-web--20001.service.d", json!("not a service"), json!("6")),
        record("c=9", "rakitra-web--20001.service ", json!("trailing space"), json!("6")),
        record("c=10", "rakitra-web--.service", json!("no port"), json!("6")),
        record("c=11", "rakitra-build-web.service", json!("a build"), json!("6")),
        json!({"__CURSOR": "c=12", "__REALTIME_TIMESTAMP": "1", "MESSAGE": "no unit"}).to_string(),
        json!({"__CURSOR": "c=13", "__REALTIME_TIMESTAMP": "1", "_SYSTEMD_UNIT": ["rakitra-web--20001.service", "ssh.service"], "MESSAGE": "two units"}).to_string(),
        json!({"__CURSOR": "c=14", "__REALTIME_TIMESTAMP": "1", "_SYSTEMD_UNIT": null, "MESSAGE": "null unit"}).to_string(),
    ]
    .join("\n");
    fixture.runner().print_next(JOURNALCTL, output);

    let (entries, last) = logs(fixture.ask(read(None, 100)).await);

    assert_eq!(messages(&entries), ["mine"]);
    assert_eq!(last, Some(cursor("c=14")));
}

#[tokio::test]
async fn messages_are_kept_as_text_whatever_journald_holds() {
    let fixture = Fixture::new();
    let output = [
        record("c=1", "rakitra-web--20001.service", json!([104, 105, 255, 0, 10]), json!("6")),
        record("c=2", "rakitra-web--20001.service", json!(["one", "two"]), json!("6")),
        record("c=3", "rakitra-web--20001.service", json!(null), json!("6")),
        record("c=4", "rakitra-web--20001.service", json!(7), json!("6")),
        record("c=5", "rakitra-web--20001.service", json!([1, 300]), json!("6")),
        record("c=6", "rakitra-web--20001.service", json!(""), json!("6")),
        record("c=7", "rakitra-web--20001.service", json!("\u{1}\t\"é\\ \u{202e}"), json!("6")),
        json!({"__CURSOR": "c=8", "__REALTIME_TIMESTAMP": "1", "_SYSTEMD_UNIT": "rakitra-web--20001.service"}).to_string(),
    ]
    .join("\n");
    fixture.runner().print_next(JOURNALCTL, output);

    let (entries, last) = logs(fixture.ask(read(None, 100)).await);

    assert_eq!(
        messages(&entries),
        ["hi\u{fffd}\u{0}\n", "", "\u{1}\t\"é\\ \u{202e}"]
    );
    assert_eq!(last, Some(cursor("c=8")));
}

#[tokio::test]
async fn priorities_outside_syslogs_are_dropped_not_the_entry() {
    let fixture = Fixture::new();
    let unit = "rakitra-web--20001.service";
    let output = [
        record("c=1", unit, json!("p0"), json!("0")),
        record("c=2", unit, json!("p7"), json!("7")),
        record("c=3", unit, json!("p8"), json!("8")),
        record("c=4", unit, json!("p-1"), json!("-1")),
        record("c=5", unit, json!("pnum"), json!(3)),
        record("c=6", unit, json!("pnull"), json!(null)),
        record("c=7", unit, json!("pword"), json!("err")),
        record("c=8", unit, json!("pbig"), json!("300")),
        record("c=9", unit, json!("ptwo"), json!(["3", "4"])),
    ]
    .join("\n");
    fixture.runner().print_next(JOURNALCTL, output);

    let (entries, _) = logs(fixture.ask(read(None, 100)).await);

    let priorities: Vec<_> = entries.iter().map(|entry| entry.priority).collect();
    assert_eq!(
        priorities,
        [Some(0), Some(7), None, None, None, None, None, None, None]
    );
}

#[tokio::test]
async fn lines_that_name_no_cursor_are_skipped() {
    let fixture = Fixture::new();
    let output = [
        line("c=1", 20001, "first"),
        "not json".to_owned(),
        String::new(),
        "[1,2,3]".to_owned(),
        record("bad cursor!", "rakitra-web--20001.service", json!("odd cursor"), json!("6")),
        record("", "rakitra-web--20001.service", json!("empty cursor"), json!("6")),
        json!({"__CURSOR": 5, "__REALTIME_TIMESTAMP": "1", "_SYSTEMD_UNIT": "rakitra-web--20001.service", "MESSAGE": "number cursor"}).to_string(),
        json!({"__REALTIME_TIMESTAMP": "1", "_SYSTEMD_UNIT": "rakitra-web--20001.service", "MESSAGE": "no cursor"}).to_string(),
        json!({"__CURSOR": "c=2", "_SYSTEMD_UNIT": "rakitra-web--20001.service", "MESSAGE": "no time"}).to_string(),
        r#"{"__CURSOR":"c=3","__CURSOR":"c=4","__REALTIME_TIMESTAMP":"1","MESSAGE":"twice"}"#.to_owned(),
    ]
    .join("\n");
    fixture.runner().print_next(JOURNALCTL, output);

    let (entries, last) = logs(fixture.ask(read(None, 100)).await);

    assert_eq!(messages(&entries), ["first"]);
    assert_eq!(last, Some(cursor("c=1")));
}

/// A line of `journalctl --output=json` with `__CURSOR` first, as it
/// writes it, and a message of `len` bytes.
fn big(cursor: &str, len: usize) -> String {
    format!(
        r#"{{"__CURSOR":"{cursor}","__REALTIME_TIMESTAMP":"1","_SYSTEMD_UNIT":"rakitra-web--20001.service","MESSAGE":"{}"}}"#,
        "a".repeat(len)
    )
}

#[tokio::test]
async fn an_entry_too_long_to_read_is_left_out_but_gone_past() {
    let fixture = Fixture::new();
    let output = [
        line("c=1", 20001, "first"),
        big("c=2", LOG_OUTPUT_LIMITS.line),
        line("c=3", 20001, "third"),
        big("c=4", LOG_OUTPUT_LIMITS.line),
    ]
    .join("\n");
    fixture.runner().print_next(JOURNALCTL, output);

    let (entries, last) = logs(fixture.ask(read(None, 100)).await);

    assert_eq!(messages(&entries), ["first", "third"]);
    assert_eq!(last, Some(cursor("c=4")));
}

#[tokio::test]
async fn an_entry_past_the_output_limit_does_not_hold_the_logs_up() {
    let fixture = Fixture::new();
    let output = [
        line("c=1", 20001, "first"),
        big("c=2", LOG_OUTPUT_LIMITS.total),
        line("c=3", 20001, "never read"),
    ]
    .join("\n");
    fixture.runner().print_next(JOURNALCTL, output);

    let (entries, last) = logs(fixture.ask(read(None, 100)).await);

    // The next read starts after the entry, not in front of it again.
    assert_eq!(messages(&entries), ["first"]);
    assert_eq!(last, Some(cursor("c=2")));
}

#[test]
fn the_cursor_of_a_line_too_long_is_read_from_its_head() {
    for head in [
        r#"{"__CURSOR":"s=1;i=2","MESSAGE":"#,
        r#"{ "__CURSOR" : "s=1;i=2", "__REALTIME_TIMESTAMP" : "1""#,
        "\n\t{\t\"__CURSOR\"\t:\t\"s=1;i=2\"",
        r#"{"__CURSOR":"s=1;i=2""#,
    ] {
        assert_eq!(
            head_cursor(head.as_bytes()),
            Some(cursor("s=1;i=2")),
            "{head}"
        );
    }
    for head in [
        "",
        "{",
        r#"{"__CURSOR":"s=1;i=2"#,
        r#"{"__CURSOR":""}"#,
        r#"{"__CURSOR":"bad cursor"}"#,
        r#"{"__CURSOR":"s=\u0031"}"#,
        r#"{"__CURSOR":5}"#,
        r#"{"MESSAGE":"{"__CURSOR":"s=9""}"#,
        r#"["__CURSOR","s=1"]"#,
        r#"{"__CURSOR""s=1"}"#,
        r#"{__CURSOR:"s=1"}"#,
        r#"x{"__CURSOR":"s=1"}"#,
        r#"{"__CURSORS":"s=1"}"#,
    ] {
        assert_eq!(head_cursor(head.as_bytes()), None, "{head}");
    }
    let mut long = String::from(r#"{"__CURSOR":""#);
    long.push_str(&"a".repeat(MAX_LOG_CURSOR_LEN));
    assert_eq!(
        head_cursor(format!("{long}\"").as_bytes()).map(|c| c.as_str().len()),
        Some(256)
    );
    long.push('a');
    assert_eq!(head_cursor(format!("{long}\"").as_bytes()), None);
    assert_eq!(head_cursor(b"{\"__CURSOR\":\"s=\xff\""), None);
}

#[tokio::test]
async fn an_entry_without_a_usable_time_is_left_out_but_moves_the_cursor() {
    let fixture = Fixture::new();
    let unit = "rakitra-web--20001.service";
    let output = [
        json!({"__CURSOR": "c=1", "__REALTIME_TIMESTAMP": "soon", "_SYSTEMD_UNIT": unit, "MESSAGE": "a"}).to_string(),
        json!({"__CURSOR": "c=2", "__REALTIME_TIMESTAMP": "99999999999999999999999", "_SYSTEMD_UNIT": unit, "MESSAGE": "b"}).to_string(),
        json!({"__CURSOR": "c=3", "__REALTIME_TIMESTAMP": "18446744073709551615", "_SYSTEMD_UNIT": unit, "MESSAGE": "c"}).to_string(),
    ]
    .join("\n");
    fixture.runner().print_next(JOURNALCTL, output);

    let (entries, last) = logs(fixture.ask(read(None, 100)).await);

    assert_eq!(messages(&entries), ["c"]);
    assert_eq!(entries[0].time, u64::MAX);
    assert_eq!(last, Some(cursor("c=3")));
}

#[tokio::test]
async fn without_new_entries_the_cursor_stays_where_it_was() {
    let fixture = Fixture::new();
    let (entries, last) = logs(fixture.ask(read(Some("s=1;i=2"), 5)).await);
    assert_eq!(entries, Vec::<LogEntry>::new());
    assert_eq!(last, Some(cursor("s=1;i=2")));
    assert!(fixture.ran()[0].ends_with("--lines=5 --after-cursor=s=1;i=2"));

    let (entries, last) = logs(fixture.ask(read(None, 1)).await);
    assert_eq!(entries, Vec::<LogEntry>::new());
    assert_eq!(last, None);
}

#[tokio::test]
async fn long_messages_are_cut_on_a_character() {
    let fixture = Fixture::new();
    let output = [
        line("c=1", 20001, &"a".repeat(MAX_LOG_MESSAGE_LEN)),
        line("c=2", 20001, &"a".repeat(MAX_LOG_MESSAGE_LEN + 1)),
        line(
            "c=3",
            20001,
            &format!("{}é", "a".repeat(MAX_LOG_MESSAGE_LEN - 1)),
        ),
        line("c=4", 20001, &"é".repeat(MAX_LOG_MESSAGE_LEN)),
    ]
    .join("\n");
    fixture.runner().print_next(JOURNALCTL, output);

    let (entries, _) = logs(fixture.ask(read(None, 100)).await);

    let lengths: Vec<_> = entries.iter().map(|entry| entry.message.len()).collect();
    assert_eq!(lengths, [4096, 4096, 4095, 4096]);
    assert!(entries[3].message.chars().all(|c| c == 'é'));
}

#[tokio::test]
async fn entries_stop_before_the_answer_outgrows_its_frame() {
    let fixture = Fixture::new();
    let output: Vec<String> = (1..=40)
        .map(|n| line(&format!("c={n}"), 20001, &"a".repeat(MAX_LOG_MESSAGE_LEN)))
        .collect();
    fixture.runner().print_next(JOURNALCTL, output.join("\n"));

    let (entries, last) = logs(fixture.ask(read(None, 200)).await);

    let one = serde_json::to_vec(&entries[0]).unwrap().len() + 1;
    let fit = MAX_LOG_ENTRIES_LEN / one;
    assert_eq!(entries.len(), fit);
    assert!(fit < 40);
    // The next read starts with the first entry left out.
    assert_eq!(last, Some(cursor(&format!("c={fit}"))));
}

#[test]
fn the_worst_entry_always_fits_so_reading_moves_on() {
    let app = app();
    let mut journal = Journal::new(&app, None);
    let worst = record(
        "c=1",
        "rakitra-web--29999.service",
        json!("\u{1}".repeat(MAX_LOG_MESSAGE_LEN * 2)),
        json!("7"),
    );
    assert!(journal.line(Line::Whole(worst.as_bytes())).is_continue());
    let (entries, last) = logs(journal.finish());
    assert_eq!(entries.len(), 1);
    assert_eq!(last, Some(cursor("c=1")));
}

#[test]
fn an_entry_that_would_pass_the_budget_by_one_byte_is_left_out() {
    let app = app();
    let mut journal = Journal::new(&app, None);
    let first = line("c=1", 20001, "x");
    assert!(journal.line(Line::Whole(first.as_bytes())).is_continue());
    let len = journal.len;
    // Fill to exactly the budget, then one byte past it.
    journal.len = MAX_LOG_ENTRIES_LEN - len;
    let second = line("c=2", 20001, "x");
    assert!(journal.line(Line::Whole(second.as_bytes())).is_continue());
    assert_eq!(journal.len, MAX_LOG_ENTRIES_LEN);
    journal.len -= len;
    journal.len += 1;
    let third = line("c=3", 20001, "x");
    assert!(journal.line(Line::Whole(third.as_bytes())).is_break());
    let (entries, last) = logs(journal.finish());
    assert_eq!(entries.len(), 2);
    assert_eq!(last, Some(cursor("c=2")));
}

#[tokio::test]
async fn a_journalctl_that_fails_or_hangs_answers_why() {
    let fixture = Fixture::new();
    fixture.runner().fail_next(JOURNALCTL, Some(1));
    assert_eq!(
        fixture.ask(read(Some("s=1"), 10)).await,
        HelperResponse::Failed {
            reason: HelperFailure::CommandFailed
        }
    );
    fixture.runner().fail_next(JOURNALCTL, None);
    assert_eq!(
        fixture.ask(read(None, 10)).await,
        HelperResponse::Failed {
            reason: HelperFailure::TimedOut
        }
    );
}
