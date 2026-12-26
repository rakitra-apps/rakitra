use std::io::Write as _;

use super::*;
use crate::manager::Init;
use crate::system::tests::{Fixture, app};
use rakitra_ipc::helper::HelperRequest;

struct Dirs {
    tmp: tempfile::TempDir,
    log: PathBuf,
    init_d: PathBuf,
}

fn dirs() -> Dirs {
    let tmp = tempfile::tempdir().unwrap();
    let log = tmp.path().join("log");
    let init_d = tmp.path().join("init.d");
    std::fs::create_dir_all(&log).unwrap();
    std::fs::create_dir_all(&init_d).unwrap();
    std::fs::write(init_d.join("rakitra-web--20001"), "").unwrap();
    Dirs { tmp, log, init_d }
}

fn append(dirs: &Dirs, text: &str) {
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dirs.log.join("web.log"))
        .unwrap()
        .write_all(text.as_bytes())
        .unwrap();
}

fn max(count: u8) -> LogLines {
    LogLines::try_from(count).unwrap()
}

fn get(dirs: &Dirs, after: Option<&LogCursor>, count: u8) -> (Vec<String>, Option<LogCursor>) {
    match read(&dirs.log, &dirs.init_d, &app(), after, max(count)).unwrap() {
        HelperResponse::Logs { entries, cursor } => (
            entries.into_iter().map(|entry| entry.message).collect(),
            cursor,
        ),
        other => panic!("not logs: {other:?}"),
    }
}

fn cursor(text: &str) -> LogCursor {
    text.parse().unwrap()
}

#[test]
fn a_read_without_a_cursor_gives_the_last_lines_and_a_cursor_after_them() {
    let dirs = dirs();
    append(&dirs, "one\ntwo\nthree\n");
    let (lines, next) = get(&dirs, None, 2);
    assert_eq!(lines, ["two", "three"]);
    assert_eq!(next, Some(cursor("g=0;o=14")));
}

#[test]
fn a_read_with_a_cursor_gives_only_what_came_after() {
    let dirs = dirs();
    append(&dirs, "one\ntwo\n");
    let (_, next) = get(&dirs, None, 10);
    append(&dirs, "three\nfour\n");
    let (lines, next) = get(&dirs, next.as_ref(), 10);
    assert_eq!(lines, ["three", "four"]);
    assert_eq!(next, Some(cursor("g=0;o=19")));
    let (lines, again) = get(&dirs, next.as_ref(), 10);
    assert!(lines.is_empty(), "{lines:?}");
    assert_eq!(again, next);
}

#[test]
fn the_max_stops_the_read_and_the_cursor_stays_at_the_last_line_given() {
    let dirs = dirs();
    append(&dirs, "a\nb\nc\nd\n");
    let (lines, next) = get(&dirs, Some(&cursor("g=0;o=0")), 2);
    assert_eq!(lines, ["a", "b"]);
    assert_eq!(next, Some(cursor("g=0;o=4")));
    let (lines, _) = get(&dirs, next.as_ref(), 2);
    assert_eq!(lines, ["c", "d"]);
}

#[test]
fn a_last_line_without_its_newline_waits() {
    let dirs = dirs();
    append(&dirs, "done\nhalf");
    let (lines, next) = get(&dirs, Some(&cursor("g=0;o=0")), 10);
    assert_eq!(lines, ["done"]);
    assert_eq!(next, Some(cursor("g=0;o=5")));
    append(&dirs, " a line\n");
    let (lines, _) = get(&dirs, next.as_ref(), 10);
    assert_eq!(lines, ["half a line"]);
}

#[test]
fn a_tail_never_gives_a_line_that_is_not_finished() {
    let dirs = dirs();
    append(&dirs, "done\nhalf");
    let (lines, next) = get(&dirs, None, 10);
    assert_eq!(lines, ["done"]);
    assert_eq!(next, Some(cursor("g=0;o=5")));
}

#[test]
fn no_log_or_no_instance_gives_an_empty_answer() {
    let dirs = dirs();
    let (lines, next) = get(&dirs, None, 10);
    assert!(lines.is_empty(), "{lines:?}");
    assert!(next.is_some());
    std::fs::remove_file(dirs.init_d.join("rakitra-web--20001")).unwrap();
    append(&dirs, "x\n");
    let after = cursor("g=0;o=0");
    let (lines, next) = get(&dirs, Some(&after), 10);
    assert!(lines.is_empty(), "{lines:?}");
    assert_eq!(next, Some(after));
}

#[test]
fn a_cursor_of_another_form_starts_over() {
    let dirs = dirs();
    append(&dirs, "x\ny\n");
    for text in ["s=1;i=2;b=3", "g=1", "g=a;o=1", "g=0;o=x", "o=1;g=0"] {
        let (lines, _) = get(&dirs, Some(&cursor(text)), 10);
        // Over from the start (a future generation) or from the tail.
        assert_eq!(lines, ["x", "y"], "{text}");
    }
}

#[test]
fn a_cursor_past_the_end_of_the_file_starts_at_its_beginning() {
    let dirs = dirs();
    append(&dirs, "x\n");
    let (lines, next) = get(&dirs, Some(&cursor("g=0;o=9999")), 10);
    assert_eq!(lines, ["x"]);
    assert_eq!(next, Some(cursor("g=0;o=2")));
}

#[test]
fn lines_are_cut_cleaned_and_lossy() {
    let dirs = dirs();
    let long = "é".repeat(MAX_LOG_MESSAGE_LEN);
    append(&dirs, &format!("{long}\r\n"));
    std::fs::OpenOptions::new()
        .append(true)
        .open(dirs.log.join("web.log"))
        .unwrap()
        .write_all(b"bad \xff byte\n")
        .unwrap();
    let (lines, _) = get(&dirs, None, 10);
    assert!(lines[0].len() <= MAX_LOG_MESSAGE_LEN);
    assert!(lines[0].chars().all(|c| c == 'é'));
    assert_eq!(lines[1], "bad \u{fffd} byte");
}

#[test]
fn a_line_past_the_limit_is_cut_and_skipped_without_holding_the_logs_up() {
    let dirs = dirs();
    append(
        &dirs,
        &format!("{}\nafter\n", "x".repeat(MAX_LINE * 3 + 10)),
    );
    let (lines, next) = get(&dirs, Some(&cursor("g=0;o=0")), 10);
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0].len(), MAX_LOG_MESSAGE_LEN);
    assert_eq!(lines[1], "after");
    assert_eq!(
        next,
        Some(cursor(&format!("g=0;o={}", MAX_LINE * 3 + 10 + 1 + 6)))
    );
}

#[test]
fn an_answer_stops_before_it_passes_the_size_of_one_frame() {
    let dirs = dirs();
    let line = "y".repeat(4000);
    for _ in 0..40 {
        append(&dirs, &format!("{line}\n"));
    }
    let (lines, _) = get(&dirs, Some(&cursor("g=0;o=0")), 200);
    assert!(!lines.is_empty() && lines.len() < 40);
    let size: usize = lines.iter().map(|line| line.len() + ENTRY_OVERHEAD).sum();
    assert!(size <= MAX_LOG_ENTRIES_LEN);
}

#[test]
fn entries_carry_the_newest_instances_port_no_priority_and_the_files_time() {
    let dirs = dirs();
    std::fs::write(dirs.init_d.join("rakitra-web--20002"), "").unwrap();
    // The file clock is coarse: the order is set, not left to the writes.
    std::fs::File::options()
        .write(true)
        .open(dirs.init_d.join("rakitra-web--20001"))
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000))
        .unwrap();
    std::fs::write(dirs.init_d.join("rakitra-web2--20003"), "").unwrap();
    std::fs::write(dirs.init_d.join("rakitra-web--bad"), "").unwrap();
    append(&dirs, "x\n");
    match read(&dirs.log, &dirs.init_d, &app(), None, max(5)).unwrap() {
        HelperResponse::Logs { entries, .. } => {
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].port.get(), 20002);
            assert_eq!(entries[0].priority, None);
            assert!(entries[0].time > 1_700_000_000_000_000);
        }
        other => panic!("{other:?}"),
    }
}

/// A log past the size of rotation, ending in `tail`.
fn big(dirs: &Dirs, tail: &str) {
    let filler = vec![b'f'; usize::try_from(MAX_LOG_FILE).unwrap()];
    std::fs::write(dirs.log.join("web.log"), &filler).unwrap();
    append(dirs, &format!("\n{tail}"));
}

#[test]
fn a_log_past_the_limit_is_rotated_and_the_old_lines_are_still_read() {
    let dirs = dirs();
    append(&dirs, "before\n");
    let (_, next) = get(&dirs, None, 10);
    big(&dirs, "last of the old\n");
    // The old file now ends in a line the cursor has not seen.
    let (lines, next) = get(&dirs, next.as_ref(), 10);
    assert_eq!(lines.last().unwrap(), "last of the old");
    assert_eq!(
        std::fs::metadata(dirs.log.join("web.log")).unwrap().len(),
        0
    );
    assert!(dirs.log.join("web.log.1").exists());
    assert_eq!(
        std::fs::read_to_string(dirs.log.join("web.gen")).unwrap(),
        "1"
    );
    append(&dirs, "fresh\n");
    let (lines, _) = get(&dirs, next.as_ref(), 10);
    assert_eq!(lines, ["fresh"]);
}

#[test]
fn a_cursor_one_generation_old_continues_in_the_old_file_then_the_new_one() {
    let dirs = dirs();
    append(&dirs, "a\n");
    let (_, next) = get(&dirs, None, 10);
    append(&dirs, "b\n");
    rotate_now(&dirs);
    append(&dirs, "c\n");
    let (lines, next) = get(&dirs, next.as_ref(), 10);
    assert_eq!(lines[..2], ["b", "c"]);
    assert_eq!(next, Some(cursor("g=1;o=2")));
}

/// Rotates whatever the log holds, as a log past the limit would be.
fn rotate_now(dirs: &Dirs) {
    let log = dirs.log.join("web.log");
    let mut text = std::fs::read(&log).unwrap();
    text.resize(usize::try_from(MAX_LOG_FILE).unwrap(), b'f');
    std::fs::write(&log, text).unwrap();
    rotate(&dirs.log, &app()).unwrap();
}

#[test]
fn a_cursor_many_generations_old_starts_at_the_oldest_line_kept() {
    let dirs = dirs();
    append(&dirs, "old\n");
    rotate_now(&dirs);
    append(&dirs, "mid\n");
    rotate_now(&dirs);
    append(&dirs, "new\n");
    let (lines, _) = get(&dirs, Some(&cursor("g=0;o=0")), 200);
    assert!(lines.contains(&"mid".to_owned()));
    assert!(lines.contains(&"new".to_owned()));
    assert!(!lines.contains(&"old".to_owned()));
}

#[test]
fn a_tail_after_a_rotation_fills_up_from_the_old_file() {
    let dirs = dirs();
    big(&dirs, "kept\n");
    rotate(&dirs.log, &app()).unwrap();
    append(&dirs, "new\n");
    let (lines, _) = get(&dirs, None, 3);
    assert_eq!(lines, ["kept", "new"]);
}

#[test]
fn a_small_log_is_not_rotated() {
    let dirs = dirs();
    append(&dirs, "x\n");
    rotate(&dirs.log, &app()).unwrap();
    assert!(!dirs.log.join("web.log.1").exists());
    assert!(!dirs.log.join("web.gen").exists());
    // And none at all is no error.
    std::fs::remove_file(dirs.log.join("web.log")).unwrap();
    rotate(&dirs.log, &app()).unwrap();
}

#[test]
fn removing_the_logs_takes_every_file_of_the_app_only() {
    let dirs = dirs();
    for name in ["web.log", "web.log.1", "web.gen", "web2.log"] {
        std::fs::write(dirs.log.join(name), "x").unwrap();
    }
    remove_logs(&dirs.log, &app()).unwrap();
    assert!(!dirs.log.join("web.log").exists());
    assert!(!dirs.log.join("web.log.1").exists());
    assert!(!dirs.log.join("web.gen").exists());
    assert!(dirs.log.join("web2.log").exists());
    // Already gone is fine.
    remove_logs(&dirs.log, &app()).unwrap();
}

#[tokio::test]
async fn read_logs_on_openrc_reads_the_file_and_never_runs_journalctl() {
    let mut fixture = Fixture::new();
    fixture.system.init = Init::OpenRc;
    let paths = &fixture.system.paths;
    std::fs::create_dir_all(&paths.log_dir).unwrap();
    std::fs::create_dir_all(&paths.init_d).unwrap();
    std::fs::write(paths.init_d.join("rakitra-web--20001"), "").unwrap();
    std::fs::write(paths.log_dir.join("web.log"), "hello\n").unwrap();
    let request = HelperRequest::ReadLogs {
        app: app(),
        after: None,
        max: max(10),
    };
    let response = fixture.system.answer(&request).await;
    match response {
        HelperResponse::Logs { entries, .. } => assert_eq!(entries[0].message, "hello"),
        other => panic!("{other:?}"),
    }
    let ran = fixture.system.runner.lines();
    assert!(ran.is_empty(), "{ran:?}");
}

fn read_error(dirs: &Dirs, after: Option<&LogCursor>) -> Failure {
    read(&dirs.log, &dirs.init_d, &app(), after, max(10)).unwrap_err()
}

fn mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

#[test]
fn files_that_cannot_be_removed_or_looked_at_are_errors() {
    let dirs = dirs();
    // A directory with something in it is not removed as a file.
    std::fs::create_dir_all(dirs.log.join("web.log")).unwrap();
    std::fs::write(dirs.log.join("web.log").join("x"), "").unwrap();
    let error = remove_logs(&dirs.log, &app()).unwrap_err();
    assert!(error.detail.contains("removing"), "{error:?}");

    // A log below a file cannot even be measured.
    let file = dirs.log.join("a-file");
    std::fs::write(&file, "").unwrap();
    let error = rotate(&file, &app()).unwrap_err();
    assert!(error.detail.contains("reading"), "{error:?}");
}

#[test]
fn every_step_of_a_rotation_can_fail() {
    for step in ["copy", "old", "gen part", "gen", "truncate"] {
        let dirs = dirs();
        big(&dirs, "x\n");
        match step {
            "copy" => std::fs::create_dir(dirs.log.join("web.log.1.part")).unwrap(),
            "old" => {
                std::fs::create_dir_all(dirs.log.join("web.log.1")).unwrap();
                std::fs::write(dirs.log.join("web.log.1").join("x"), "").unwrap();
            }
            "gen part" => std::fs::create_dir(dirs.log.join("web.gen.part")).unwrap(),
            "gen" => {
                std::fs::create_dir_all(dirs.log.join("web.gen")).unwrap();
                std::fs::write(dirs.log.join("web.gen").join("x"), "").unwrap();
            }
            _ => mode(&dirs.log.join("web.log"), 0o444),
        }
        let error = rotate(&dirs.log, &app()).unwrap_err();
        assert!(error.detail.contains("ing"), "{step}: {error:?}");
        if step == "truncate" {
            mode(&dirs.log.join("web.log"), 0o644);
        }
    }
}

#[test]
fn a_log_that_cannot_be_opened_or_read_fails_a_read() {
    let dirs = dirs();
    append(&dirs, "x\n");
    mode(&dirs.log.join("web.log"), 0);
    let error = read_error(&dirs, None);
    assert!(error.detail.contains("opening"), "{error:?}");
    let error = read_error(&dirs, Some(&cursor("g=0;o=0")));
    assert!(error.detail.contains("opening"), "{error:?}");
    mode(&dirs.log.join("web.log"), 0o644);

    // A directory opens, and then cannot be read.
    std::fs::remove_file(dirs.log.join("web.log")).unwrap();
    std::fs::create_dir(dirs.log.join("web.log")).unwrap();
    let error = read_error(&dirs, None);
    assert!(error.detail.contains("reading"), "{error:?}");
    let error = read_error(&dirs, Some(&cursor("g=0;o=0")));
    assert!(error.detail.contains("reading"), "{error:?}");
}

#[test]
fn an_old_log_that_cannot_be_read_fails_a_tail_that_needs_it() {
    let dirs = dirs();
    append(&dirs, "x\n");
    std::fs::create_dir(dirs.log.join("web.log.1")).unwrap();
    let error = read_error(&dirs, None);
    assert!(error.detail.contains("reading"), "{error:?}");
}

#[test]
fn the_instance_scripts_must_be_listable() {
    let dirs = dirs();
    let file = dirs.tmp.path().join("a-file");
    std::fs::write(&file, "").unwrap();
    let error = read(&dirs.log, &file, &app(), None, max(10)).unwrap_err();
    assert!(error.detail.contains("listing"), "{error:?}");
}

#[test]
fn the_newest_instance_script_names_the_port_whatever_the_listing_order() {
    let dirs = dirs();
    let old = std::fs::File::create(dirs.init_d.join("rakitra-web--20002")).unwrap();
    old.set_modified(std::time::SystemTime::UNIX_EPOCH).unwrap();
    let new = std::fs::File::options()
        .write(true)
        .open(dirs.init_d.join("rakitra-web--20001"))
        .unwrap();
    new.set_modified(std::time::SystemTime::now()).unwrap();
    // Not an instance of the app, or without a port.
    std::fs::write(dirs.init_d.join("rakitra-web--x"), "").unwrap();
    std::fs::write(dirs.init_d.join("other"), "").unwrap();
    let port = newest_port(&dirs.init_d, &app()).unwrap().unwrap();
    assert_eq!(port.to_string(), "20001");
    new.set_modified(std::time::SystemTime::UNIX_EPOCH).unwrap();
    old.set_modified(std::time::SystemTime::now()).unwrap();
    let port = newest_port(&dirs.init_d, &app()).unwrap().unwrap();
    assert_eq!(port.to_string(), "20002");
}

#[test]
fn cursors_from_other_generations_and_missing_files_read_what_there_is() {
    let dirs = dirs();
    // No file at all behind a cursor of the file now.
    let (lines, next) = get(&dirs, Some(&cursor("g=0;o=0")), 10);
    assert_eq!(lines, Vec::<std::string::String>::new());
    assert_eq!(next, Some(cursor("g=0;o=0")));

    // A counter that was lost: the cursor is from the future.
    append(&dirs, "now\n");
    let (lines, _) = get(&dirs, Some(&cursor("g=9;o=3")), 10);
    assert_eq!(lines, ["now"]);
}

#[test]
fn a_tail_that_starts_inside_a_line_without_any_newline_gives_nothing() {
    let dirs = dirs();
    let len = usize::try_from(tail_window()).unwrap() + 100;
    std::fs::write(dirs.log.join("web.log"), vec![b'x'; len]).unwrap();
    let (lines, _) = get(&dirs, None, 10);
    assert!(lines.is_empty(), "{lines:?}");
}

#[test]
fn the_tail_window_is_twice_the_most_a_reply_carries() {
    assert_eq!(tail_window(), wide(MAX_LOG_ENTRIES_LEN) * 2);
}

#[test]
fn a_taken_set_holds_exactly_its_max() {
    let mut taken = Taken::new(2);
    assert!(taken.push("a".to_owned()));
    assert!(taken.push("b".to_owned()));
    assert!(!taken.push("c".to_owned()));
    assert_eq!(taken.lines, ["a", "b"]);
    assert!(!Taken::new(0).push("a".to_owned()));
}

#[test]
fn a_tail_that_the_log_fills_does_not_look_at_the_old_file() {
    let dirs = dirs();
    append(&dirs, "a\nb\n");
    // A directory in place of the old file cannot be read.
    std::fs::create_dir(dirs.log.join("web.log.1")).unwrap();

    let (lines, _) = get(&dirs, None, 2);

    assert_eq!(lines, ["a", "b"]);
}

#[test]
fn the_log_is_rotated_at_8_mib() {
    assert_eq!(MAX_LOG_FILE, 8_388_608);
}

#[test]
fn a_taken_set_is_full_at_the_most_a_reply_carries() {
    // A message of this length takes exactly the whole of the budget.
    let fills = (MAX_LOG_ENTRIES_LEN - ENTRY_OVERHEAD) / 2;
    assert_eq!(fills * 2 + ENTRY_OVERHEAD, MAX_LOG_ENTRIES_LEN);
    let mut taken = Taken::new(10);
    assert!(taken.push("x".repeat(fills)));
    assert!(!taken.push(String::new()));
    // One byte more does not fit.
    assert!(!Taken::new(10).push("x".repeat(fills + 1)));
}

#[test]
fn a_cursor_generations_behind_skips_nothing_of_the_oldest_file_kept() {
    let dirs = dirs();
    append(&dirs, "old\n");
    rotate_now(&dirs);
    append(&dirs, "mid\n");
    rotate_now(&dirs);
    append(&dirs, "new\n");
    let (lines, _) = get(&dirs, Some(&cursor("g=0;o=2")), 200);
    assert!(lines.contains(&"mid".to_owned()), "{}", lines.len());
    assert!(lines.contains(&"new".to_owned()));
}

#[test]
fn a_missing_init_directory_is_no_instance() {
    let dirs = dirs();
    append(&dirs, "one\n");
    std::fs::remove_dir_all(&dirs.init_d).unwrap();
    let (lines, next) = get(&dirs, None, 10);
    assert!(lines.is_empty(), "{lines:?}");
    assert_eq!(next, None);
}

#[test]
fn the_newest_script_wins_and_a_tie_goes_to_the_higher_port() {
    let dirs = dirs();
    std::fs::write(dirs.init_d.join("rakitra-web--20002"), "").unwrap();
    std::fs::write(dirs.init_d.join("rakitra-web--20003"), "").unwrap();
    let time = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
    for name in [
        "rakitra-web--20001",
        "rakitra-web--20002",
        "rakitra-web--20003",
    ] {
        std::fs::File::options()
            .write(true)
            .open(dirs.init_d.join(name))
            .unwrap()
            .set_modified(time)
            .unwrap();
    }
    let port = newest_port(&dirs.init_d, &app()).unwrap().unwrap();
    assert_eq!(port.get(), 20003);
}

#[test]
fn a_full_log_nobody_reads_is_rotated_with_the_others() {
    let dirs = dirs();
    let dir = dirs.log.as_path();
    let full = vec![b'f'; usize::try_from(MAX_LOG_FILE).unwrap()];
    std::fs::write(dir.join("web.log"), &full).unwrap();
    std::fs::write(dir.join("api.log"), "short\n").unwrap();
    std::fs::write(dir.join("not an app.log"), &full).unwrap();

    rotate_all(dir).unwrap();

    assert_eq!(std::fs::metadata(dir.join("web.log")).unwrap().len(), 0);
    assert!(dir.join("web.log.1").exists());
    assert!(!dir.join("api.log.1").exists());
    assert!(!dir.join("not an app.log.1").exists());
}

#[test]
fn no_log_directory_is_nothing_to_rotate() {
    let dirs = dirs();

    rotate_all(&dirs.log.join("missing")).unwrap();
}
