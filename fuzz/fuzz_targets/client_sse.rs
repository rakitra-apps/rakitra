//! Reads arbitrary bytes as a log event stream, the way the CLI reads what
//! rakitrad sends (ADR 0016). Where the stream is cut into pieces never
//! changes the events read, the last id, or whether the stream stops (only
//! which fault it names first); no event holds more data than the limit,
//! and every id kept can be sent back as `Last-Event-ID`.

#![no_main]

use libfuzzer_sys::fuzz_target;
use rakitra_client::sse::{Event, MAX_DATA, Parser};

/// The events of `pieces` read in turn, whether the stream stopped, and
/// the last id.
fn read<'a>(pieces: impl IntoIterator<Item = &'a [u8]>) -> (Vec<Event>, bool, Option<String>) {
    let mut parser = Parser::new();
    let mut events = Vec::new();
    let mut stopped = false;
    for piece in pieces {
        if parser.push(piece, &mut events).is_err() {
            stopped = true;
            break;
        }
    }
    (events, stopped, parser.last_id().map(str::to_owned))
}

fn sendable(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_graphic())
}

fuzz_target!(|bytes: &[u8]| {
    let Some((&cut, stream)) = bytes.split_first() else {
        return;
    };
    let whole = read([stream]);
    let (at, after) = stream.split_at(usize::from(cut).min(stream.len()));
    assert_eq!(read([at, after]), whole, "cut at {cut}");
    assert_eq!(read(stream.chunks(1)), whole, "byte by byte");
    let (events, stopped, last) = whole;
    for event in &events {
        assert!(event.data.len() <= MAX_DATA);
        assert!(event.id.as_deref().is_none_or(sendable), "{:?}", event.id);
    }
    if !stopped {
        assert!(last.as_deref().is_none_or(sendable), "{last:?}");
    }
});
