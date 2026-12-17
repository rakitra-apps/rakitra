use std::io::{BufReader, Cursor, ErrorKind, Read};
use std::sync::mpsc;
use std::time::Duration;

use super::*;

/// The requests read, each with its body as passed on, and how reading
/// them ended.
type Requests = (Vec<(Head, Vec<u8>)>, Result<(), FramingError>);

/// Every request in `input`, each as its head and body as passed on, and
/// how reading them ended.
fn requests(input: &mut dyn BufRead) -> Requests {
    let mut seen = Vec::new();
    loop {
        let head = match read_head(input) {
            Ok(Some(head)) => head,
            Ok(None) => return (seen, Ok(())),
            Err(error) => return (seen, Err(error)),
        };
        // A reader that goes wrong fails the test instead of filling memory.
        assert!(seen.len() < 64, "more requests than any test has");
        let mut body = Vec::new();
        let outcome = copy_body(input, head.body, &mut body);
        seen.push((head, body));
        if let Err(error) = outcome {
            return (seen, Err(error));
        }
    }
}

/// [`requests`] of `bytes`, read whole and one byte at a time, which must
/// agree. Each is read on a thread of its own, so that a reader that goes
/// wrong fails the test instead of holding it.
fn parse(bytes: &[u8]) -> Requests {
    let within = |reader: fn(Vec<u8>) -> Requests| {
        let (done, read) = mpsc::channel();
        let bytes = bytes.to_vec();
        std::thread::spawn(move || {
            let _ = done.send(reader(bytes));
        });
        read.recv_timeout(Duration::from_secs(5))
            .expect("the requests are read in time")
    };
    let whole = within(|bytes| requests(&mut Cursor::new(bytes)));
    let byte_by_byte =
        within(|bytes| requests(&mut BufReader::with_capacity(1, Cursor::new(bytes))));
    assert_eq!(whole.0, byte_by_byte.0);
    assert_eq!(
        whole.1.as_ref().map_err(ToString::to_string),
        byte_by_byte.1.as_ref().map_err(ToString::to_string)
    );
    whole
}

/// The error of `bytes` as text.
fn error_of(bytes: &[u8]) -> String {
    parse(bytes).1.unwrap_err().to_string()
}

const GET: &[u8] = b"GET /v1/version HTTP/1.1\r\nhost: rakitra\r\n\r\n";

#[test]
fn a_request_without_a_body_is_its_head() {
    let (seen, outcome) = parse(GET);
    outcome.unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].0.bytes, GET);
    assert_eq!(seen[0].0.body, Body::Empty);
    assert_eq!(seen[0].1, b"");
}

#[test]
fn no_requests_at_all_is_a_clean_end() {
    let (seen, outcome) = parse(b"");
    outcome.unwrap();
    assert_eq!(seen, []);
}

#[test]
fn a_body_of_content_length_bytes_is_passed_on_whole() {
    let mut input = b"PUT /v1/x HTTP/1.1\r\nContent-Length: 5\r\n\r\n\0\r\n\xffz".to_vec();
    input.extend_from_slice(GET);
    let (seen, outcome) = parse(&input);
    outcome.unwrap();
    assert_eq!(seen[0].0.body, Body::Length(5));
    assert_eq!(seen[0].1, b"\0\r\n\xffz");
    assert_eq!(seen[1].0.bytes, GET);
}

#[test]
fn a_content_length_of_zero_has_no_body() {
    let (seen, outcome) = parse(b"POST /x HTTP/1.1\r\ncontent-length: 0\r\n\r\n");
    outcome.unwrap();
    assert_eq!(seen[0].0.body, Body::Empty);
}

#[test]
fn spaces_and_tabs_around_a_value_and_the_case_of_names_do_not_matter() {
    let (seen, outcome) =
        parse(b"POST /x HTTP/1.1\r\nCONTENT-length:\t 2 \t\r\ntransfer-ENCODING-x: y\r\n\r\nab");
    outcome.unwrap();
    assert_eq!(seen[0].0.body, Body::Length(2));
    let (seen, outcome) =
        parse(b"POST /x HTTP/1.1\r\nTransfer-Encoding:  CHUNKED\r\n\r\n0\r\n\r\n");
    outcome.unwrap();
    assert_eq!(seen[0].0.body, Body::Chunked);
}

#[test]
fn chunks_with_extensions_and_trailers_are_passed_on_as_they_came() {
    let body = b"5;name=value\r\nhello\r\nA\r\n0123456789\r\n0;last\r\nx-sum: 1\r\n\r\n";
    let mut input =
        b"POST /v1/apps/a/deployments HTTP/1.1\r\ntransfer-encoding: chunked\r\n\r\n".to_vec();
    input.extend_from_slice(body);
    input.extend_from_slice(GET);
    let (seen, outcome) = parse(&input);
    outcome.unwrap();
    assert_eq!(seen[0].0.body, Body::Chunked);
    assert_eq!(seen[0].1, body);
    assert_eq!(seen[1].0.bytes, GET);
}

#[test]
fn the_largest_chunk_size_and_content_length_are_read() {
    let head = b"POST /x HTTP/1.1\r\ncontent-length: 18446744073709551615\r\n\r\n";
    let mut input = Cursor::new(&head[..]);
    assert_eq!(
        read_head(&mut input).unwrap().unwrap().body,
        Body::Length(u64::MAX)
    );
    assert_eq!(chunk_size(b"ffffffffffffffff\r\n").unwrap(), u64::MAX);
    assert_eq!(chunk_size(b"0000000000000001;x\r\n").unwrap(), 1);
}

#[test]
fn a_head_of_16_kib_is_read_and_one_byte_more_is_too_long() {
    let head = |size: usize| {
        let start = b"GET / HTTP/1.1\r\nx: ";
        let mut head = start.to_vec();
        head.resize(size - 4, b'a');
        head.extend_from_slice(b"\r\n\r\n");
        head
    };
    // rakitrad's own limit (ADR 0004), written out so the constant is
    // checked against it.
    let limit = 16 * 1024;
    let (seen, outcome) = parse(&head(limit));
    outcome.unwrap();
    assert_eq!(seen[0].0.bytes.len(), limit);
    assert_eq!(
        error_of(&head(limit + 1)),
        "a line of the request is too long"
    );
    // A request line alone longer than the limit.
    let mut long = vec![b'G'; limit + 1];
    long.extend_from_slice(b"\r\n\r\n");
    assert_eq!(error_of(&long), "a line of the request is too long");
}

#[test]
fn a_chunk_line_of_1_kib_is_read_and_one_byte_more_is_too_long() {
    let chunked = |line: usize| {
        let mut input = b"POST /x HTTP/1.1\r\ntransfer-encoding: chunked\r\n\r\n0;".to_vec();
        input.resize(input.len() + line - 4, b'e');
        input.extend_from_slice(b"\r\n\r\n");
        input
    };
    parse(&chunked(1024)).1.unwrap();
    assert_eq!(
        error_of(&chunked(1024 + 1)),
        "a line of the request is too long"
    );
}

#[test]
fn trailers_of_16_kib_are_read_and_one_byte_more_is_too_long() {
    let chunked = |size: usize| {
        let mut input = b"POST /x HTTP/1.1\r\ntransfer-encoding: chunked\r\n\r\n0\r\nx: ".to_vec();
        let start = input.len() - 3;
        input.resize(start + size - 2, b't');
        input.extend_from_slice(b"\r\n\r\n");
        input
    };
    let limit = 16 * 1024;
    parse(&chunked(limit - 2)).1.unwrap();
    assert_eq!(
        error_of(&chunked(limit - 1)),
        "a line of the request is too long"
    );
}

#[test]
fn framing_that_could_be_read_two_ways_is_refused() {
    let cases: [(&[u8], &str); 8] = [
        (
            b"POST /x HTTP/1.1\r\ncontent-length: 1\r\ntransfer-encoding: chunked\r\n\r\n",
            "Content-Length and Transfer-Encoding are both given",
        ),
        (
            b"POST /x HTTP/1.1\r\ncontent-length: 1\r\ncontent-length: 1\r\n\r\n",
            "Content-Length is given twice",
        ),
        (
            b"POST /x HTTP/1.1\r\ntransfer-encoding: chunked\r\ntransfer-encoding: chunked\r\n\r\n",
            "Transfer-Encoding is given twice",
        ),
        (
            b"POST /x HTTP/1.1\r\ntransfer-encoding: gzip, chunked\r\n\r\n",
            "Transfer-Encoding is other than chunked",
        ),
        (
            b"POST /x HTTP/1.1\r\ncontent-length: +1\r\n\r\n",
            "Content-Length is not a number",
        ),
        (
            b"POST /x HTTP/1.1\r\ncontent-length: 1, 1\r\n\r\n",
            "Content-Length is not a number",
        ),
        (
            b"POST /x HTTP/1.1\r\ncontent-length:\r\n\r\n",
            "Content-Length is not a number",
        ),
        (
            // One more than `u64::MAX`, and 21 digits.
            b"POST /x HTTP/1.1\r\ncontent-length: 18446744073709551616\r\n\r\n",
            "Content-Length is not a number",
        ),
    ];
    for (input, what) in cases {
        assert_eq!(
            error_of(input),
            format!("the request is malformed: {what}"),
            "{}",
            String::from_utf8_lossy(input)
        );
    }
    assert_eq!(
        error_of(b"POST /x HTTP/1.1\r\ncontent-length: 000000000000000000001\r\n\r\n"),
        "the request is malformed: Content-Length is not a number"
    );
}

#[test]
fn malformed_lines_are_refused() {
    let cases: [(&[u8], &str); 9] = [
        (b"\r\nGET / HTTP/1.1\r\n\r\n", "the request line is empty"),
        (
            b"GET / HTTP/1.1\n\n",
            "a line does not end with its one CRLF",
        ),
        (
            b"GET / HTTP/1.1\r\nx: a\rb\r\n\r\n",
            "a line does not end with its one CRLF",
        ),
        (
            b"GET / HTTP/1.1\r\nx: a\r\r\n\r\n",
            "a line does not end with its one CRLF",
        ),
        (
            b"GET / HTTP/1.1\r\nx: a\r\n fold: ed\r\n\r\n",
            "a header line is folded",
        ),
        (
            b"GET / HTTP/1.1\r\nx: a\r\n\tfold: ed\r\n\r\n",
            "a header line is folded",
        ),
        (
            b"GET / HTTP/1.1\r\nno colon\r\n\r\n",
            "a header line has no colon",
        ),
        (
            b"GET / HTTP/1.1\r\n: empty\r\n\r\n",
            "a header name is not a token",
        ),
        (
            b"GET / HTTP/1.1\r\nna\xffme: v\r\n\r\n",
            "a header name is not a token",
        ),
    ];
    for (input, what) in cases {
        assert_eq!(
            error_of(input),
            format!("the request is malformed: {what}"),
            "{}",
            String::from_utf8_lossy(input)
        );
    }
}

#[test]
fn malformed_chunks_are_refused() {
    let chunked = |body: &[u8]| {
        let mut input = b"POST /x HTTP/1.1\r\ntransfer-encoding: chunked\r\n\r\n".to_vec();
        input.extend_from_slice(body);
        input
    };
    let cases: [(&[u8], &str); 7] = [
        (b"g\r\n", "a chunk size is not hex digits"),
        // More than 16 digits, even when the size fits a `u64`.
        (b"00000000000000001\r\n", "a chunk size is not hex digits"),
        (b"\r\n", "a chunk size is not hex digits"),
        (b";x\r\n", "a chunk size is not hex digits"),
        (b" 1\r\nx\r\n0\r\n\r\n", "a chunk size is not hex digits"),
        (b"10000000000000000\r\n", "a chunk size is not hex digits"),
        (b"1\r\nxy\r\n0\r\n\r\n", "a chunk is longer than its size"),
    ];
    for (body, what) in cases {
        assert_eq!(
            error_of(&chunked(body)),
            format!("the request is malformed: {what}"),
            "{}",
            String::from_utf8_lossy(body)
        );
    }
    assert_eq!(
        error_of(&chunked(b"0\r\nno colon\r\n\r\n")),
        "the request is malformed: a header line has no colon"
    );
}

#[test]
fn requests_that_end_early_are_truncated() {
    let cases: [&[u8]; 9] = [
        b"GET / HTTP/1.1",
        b"GET / HTTP/1.1\r\n",
        b"GET / HTTP/1.1\r\nx: y\r\n",
        b"POST / HTTP/1.1\r\ncontent-length: 3\r\n\r\nab",
        b"POST / HTTP/1.1\r\ntransfer-encoding: chunked\r\n\r\n",
        b"POST / HTTP/1.1\r\ntransfer-encoding: chunked\r\n\r\n3\r\nab",
        b"POST / HTTP/1.1\r\ntransfer-encoding: chunked\r\n\r\n3\r\nabc\r",
        b"POST / HTTP/1.1\r\ntransfer-encoding: chunked\r\n\r\n0\r\n",
        b"POST / HTTP/1.1\r\ntransfer-encoding: chunked\r\n\r\n0\r\nx: y\r\n",
    ];
    for input in cases {
        assert_eq!(
            error_of(input),
            "the request ended early",
            "{}",
            String::from_utf8_lossy(input)
        );
    }
}

#[test]
fn what_was_passed_on_before_a_failure_is_the_start_of_the_input() {
    let input = b"POST / HTTP/1.1\r\ntransfer-encoding: chunked\r\n\r\n2\r\nab\r\n1\r\nxyz";
    let (seen, outcome) = parse(input);
    assert_eq!(
        outcome.unwrap_err().to_string(),
        "the request is malformed: a chunk is longer than its size"
    );
    let head = &seen[0].0.bytes;
    let mut forwarded = head.clone();
    forwarded.extend_from_slice(&seen[0].1);
    assert_eq!(forwarded, input[..forwarded.len()]);
    assert_eq!(seen[0].1, b"2\r\nab\r\n1\r\nx");
}

/// Reads `steps` in turn, then the end.
struct Steps(Vec<io::Result<&'static [u8]>>);

impl Read for Steps {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.0.is_empty() {
            return Ok(0);
        }
        let bytes = self.0.remove(0)?;
        buffer[..bytes.len()].copy_from_slice(bytes);
        Ok(bytes.len())
    }
}

#[test]
fn an_interrupted_read_is_retried() {
    let mut input = BufReader::new(Steps(vec![
        Ok(b"POST / HTTP/1.1\r\ncontent-length: 2\r\n"),
        Err(io::Error::from(ErrorKind::Interrupted)),
        Ok(b"\r\na"),
        Err(io::Error::from(ErrorKind::Interrupted)),
        Ok(b"b"),
    ]));
    let (seen, outcome) = requests(&mut input);
    outcome.unwrap();
    assert_eq!(seen[0].1, b"ab");
}

#[test]
fn a_failed_read_is_a_read_error() {
    use std::error::Error as _;
    for steps in [
        vec![Ok(&b"GET"[..]), Err(io::Error::from(ErrorKind::TimedOut))],
        vec![
            Ok(&b"POST / HTTP/1.1\r\ncontent-length: 2\r\n\r\n"[..]),
            Err(io::Error::from(ErrorKind::TimedOut)),
        ],
    ] {
        let (_, outcome) = requests(&mut BufReader::new(Steps(steps)));
        let error = outcome.unwrap_err();
        assert!(
            matches!(&error, FramingError::Read(source) if source.kind() == ErrorKind::TimedOut)
        );
        assert_eq!(error.to_string(), "cannot read the request");
        assert!(error.source().is_some());
    }
}

/// An output that cannot be written.
struct Closed;

impl Write for Closed {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        Err(io::Error::from(ErrorKind::BrokenPipe))
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn an_output_that_cannot_be_written_is_a_write_error() {
    use std::error::Error as _;
    for (body, input) in [
        (Body::Length(1), &b"x"[..]),
        (Body::Chunked, &b"0\r\n\r\n"[..]),
        (Body::Chunked, &b"1\r\nx\r\n0\r\n\r\n"[..]),
    ] {
        let error = copy_body(&mut Cursor::new(input), body, &mut Closed).unwrap_err();
        assert!(
            matches!(&error, FramingError::Write(source) if source.kind() == ErrorKind::BrokenPipe)
        );
        assert_eq!(error.to_string(), "cannot pass the request on");
        assert!(error.source().is_some());
    }
    assert!(FramingError::Truncated.source().is_none());
}
