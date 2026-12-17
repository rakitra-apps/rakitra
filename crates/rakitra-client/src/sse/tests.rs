use super::*;

/// No events.
const NONE: [Event; 0] = [];

/// The events of `stream`, read in one piece, and the last id.
fn read(stream: &[u8]) -> (Result<Vec<Event>, StreamError>, Option<String>) {
    let mut parser = Parser::new();
    let mut events = Vec::new();
    let outcome = parser.push(stream, &mut events).map(|()| events);
    (outcome, parser.last_id().map(str::to_owned))
}

fn log(data: &str, id: Option<&str>) -> Event {
    Event {
        name: "log".to_owned(),
        data: data.to_owned(),
        id: id.map(str::to_owned),
    }
}

#[test]
fn events_as_rakitrad_writes_them_are_read_with_the_cursor_of_the_last() {
    let stream = b": keep-alive\n\nevent: log\ndata: {\"a\":1}\n\nevent: log\ndata: {\"b\":2}\nid: s=1;i=2\n\n";

    let (events, id) = read(stream);

    assert_eq!(
        events.unwrap(),
        [log("{\"a\":1}", None), log("{\"b\":2}", Some("s=1;i=2"))]
    );
    assert_eq!(id.as_deref(), Some("s=1;i=2"));
}

#[test]
fn a_stream_cut_anywhere_reads_the_same() {
    let stream =
        b"event: log\r\ndata: one\r\nid: c1\r\n\r\n: ping\n\nevent: log\ndata: two\nid: c2\n\n";
    let (whole, whole_id) = read(stream);
    for cut in 0..=stream.len() {
        let mut parser = Parser::new();
        let mut events = Vec::new();
        parser.push(&stream[..cut], &mut events).unwrap();
        parser.push(&stream[cut..], &mut events).unwrap();
        assert_eq!(Ok(events), whole, "cut at {cut}");
        assert_eq!(
            parser.last_id().map(str::to_owned),
            whole_id,
            "cut at {cut}"
        );
    }
    let mut parser = Parser::new();
    let mut events = Vec::new();
    for byte in stream {
        parser.push(&[*byte], &mut events).unwrap();
    }
    assert_eq!(Ok(events), whole);
}

#[test]
fn data_lines_are_joined_with_lf_and_an_event_without_a_name_is_a_message() {
    let (events, _) = read(b"data\ndata:\ndata:  two spaces\ndata:x\n\n");

    assert_eq!(
        events.unwrap(),
        [Event {
            name: "message".to_owned(),
            data: "\n\n two spaces\nx".to_owned(),
            id: None,
        }]
    );
}

#[test]
fn a_blank_line_without_data_makes_no_event_but_its_id_counts() {
    let (events, id) = read(b"event: log\nid: c9\n\n\n\n");

    assert_eq!(events.unwrap(), NONE);
    assert_eq!(id.as_deref(), Some("c9"));
}

#[test]
fn an_id_counts_only_once_its_event_ends() {
    let mut parser = Parser::new();
    let mut events = Vec::new();

    parser
        .push(b"id: c1\n\nevent: log\nid: c2\ndata: x\n", &mut events)
        .unwrap();

    assert_eq!(events, NONE);
    assert_eq!(parser.last_id(), Some("c1"));
    parser.push(b"\n", &mut events).unwrap();
    assert_eq!(events, [log("x", Some("c2"))]);
    assert_eq!(parser.last_id(), Some("c2"));
}

#[test]
fn an_empty_id_forgets_the_last() {
    let (_, id) = read(b"id: c1\n\nid\n\n");

    assert_eq!(id, None);
    let (_, id) = read(b"id: c1\n\nid:\n\n");
    assert_eq!(id, None);
}

#[test]
fn comments_and_unknown_fields_are_skipped() {
    let (events, id) = read(b": hi\nretry: 10\nfoo: bar\n:\nevent: log\ndata: x\n\n");

    assert_eq!(events.unwrap(), [log("x", None)]);
    assert_eq!(id, None);
}

#[test]
fn a_last_event_without_its_blank_line_is_not_given() {
    let (events, _) = read(b"event: log\ndata: x\n");

    assert_eq!(events.unwrap(), NONE);
}

#[test]
fn a_line_at_the_limit_is_read_and_one_byte_more_is_refused() {
    let at = format!("data: {}\n\n", "x".repeat(MAX_LINE - 6));
    let (events, _) = read(at.as_bytes());
    assert_eq!(events.unwrap()[0].data.len(), MAX_LINE - 6);
    // The CR of a CRLF does not count.
    let crlf = format!("data: {}\r\n\r\n", "x".repeat(MAX_LINE - 6));
    let (events, _) = read(crlf.as_bytes());
    assert_eq!(events.unwrap()[0].data.len(), MAX_LINE - 6);

    let over = format!(": {}\n", "x".repeat(MAX_LINE - 1));
    assert_eq!(read(over.as_bytes()).0, Err(StreamError::LineTooLong));
    // Without its end, too: a line is not gathered past the limit.
    let endless = vec![b'x'; MAX_LINE + 1];
    assert_eq!(read(&endless).0, Err(StreamError::LineTooLong));
    let mut parser = Parser::new();
    let mut events = Vec::new();
    parser.push(&endless[..MAX_LINE], &mut events).unwrap();
    assert_eq!(
        parser.push(b"x", &mut events),
        Err(StreamError::LineTooLong)
    );
}

#[test]
fn data_at_the_limit_is_read_and_one_byte_more_is_refused() {
    let half = "x".repeat(MAX_DATA / 2);
    let at = format!("data: {half}\ndata: {}\n\n", &half[1..]);
    let (events, _) = read(at.as_bytes());
    assert_eq!(events.unwrap()[0].data.len(), MAX_DATA);

    let over = format!("data: {half}\ndata: {half}\n\n");
    assert_eq!(read(over.as_bytes()).0, Err(StreamError::EventTooLarge));
}

#[test]
fn text_that_is_not_utf_8_is_refused() {
    assert_eq!(read(b"data: \xff\n\n").0, Err(StreamError::NotUtf8));
}

#[test]
fn a_bare_cr_is_refused_wherever_it_comes() {
    for stream in [&b"data: a\rdata: b\n\n"[..], b"data: a\r\r\n", b"\rx\n"] {
        assert_eq!(read(stream).0, Err(StreamError::BareCr), "{stream:?}");
    }
    let mut parser = Parser::new();
    let mut events = Vec::new();
    parser.push(b"data: a\r", &mut events).unwrap();
    assert_eq!(parser.push(b"x", &mut events), Err(StreamError::BareCr));
}

#[test]
fn an_id_that_cannot_be_sent_back_is_refused() {
    for stream in [
        &b"id: a b\n"[..],
        b"id: \x00\n",
        b"id: caf\xc3\xa9\n",
        b"id: a\tb\n",
    ] {
        assert_eq!(read(stream).0, Err(StreamError::InvalidId), "{stream:?}");
    }
}

#[test]
fn events_before_an_error_are_kept() {
    let mut parser = Parser::new();
    let mut events = Vec::new();

    let outcome = parser.push(b"event: log\ndata: x\n\ndata: \xff\n", &mut events);

    assert_eq!(outcome, Err(StreamError::NotUtf8));
    assert_eq!(events, [log("x", None)]);
}

#[test]
fn errors_say_what_is_wrong() {
    assert_eq!(
        StreamError::LineTooLong.to_string(),
        "a line is longer than 65536 bytes"
    );
    assert_eq!(
        StreamError::EventTooLarge.to_string(),
        "an event is larger than 65536 bytes"
    );
    assert_eq!(StreamError::NotUtf8.to_string(), "a line is not UTF-8");
    assert_eq!(
        StreamError::BareCr.to_string(),
        "a line ends with a bare CR"
    );
    assert_eq!(
        StreamError::InvalidId.to_string(),
        "an event id is not visible ASCII"
    );
}
