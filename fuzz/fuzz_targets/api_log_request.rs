//! Reads arbitrary bytes as a request for an app's log (ADR 0015): its
//! query and `Last-Event-ID` headers, and a log entry written as an event.
//! A query asks for 1 to 200 lines, 100 unless `lines` is allowed, a
//! cursor holds only what journald writes, and an entry stays one event
//! of one data line, whatever its message holds.

#![no_main]

use libfuzzer_sys::fuzz_target;

fn is_cursor(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b';' || byte == b'=')
}

fuzz_target!(|input: &[u8]| {
    let read = rakitrad::fuzzing::log_request(input);
    let with_lines = input.first().is_some_and(|first| first % 2 == 1);
    if let Some((after, lines)) = &read.query {
        assert!((1..=200).contains(lines), "{lines}");
        assert!(with_lines || *lines == 100, "{lines}");
        if let Some(after) = after {
            assert!(is_cursor(after), "{after:?}");
        }
    }
    let id = read.last_event_id.clone().flatten();
    if let Some(id) = &id {
        assert!(is_cursor(id), "{id:?}");
    }
    if input.is_empty() {
        assert!(read.event.is_empty());
        return;
    }
    let event = &read.event;
    assert!(!event.contains('\r'), "{event:?}");
    let expected = match &id {
        Some(id) => {
            let tail = format!("\nid: {id}\n\n");
            assert!(event.ends_with(&tail), "{event:?}");
            4
        }
        None => {
            assert!(event.ends_with("}\n\n"), "{event:?}");
            3
        }
    };
    assert!(event.starts_with("event: log\ndata: {"), "{event:?}");
    assert_eq!(event.matches('\n').count(), expected, "{event:?}");
});
