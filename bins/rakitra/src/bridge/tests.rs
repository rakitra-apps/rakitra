use std::io::{BufReader, Cursor, ErrorKind};
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use rakitra_testkit::{PrivateDir, private_dir};

use super::*;

/// How long a test waits for the other side before it fails: all of it
/// is local, so a bridge that goes wrong fails well before cargo-mutants
/// gives up on the tests.
const PATIENCE: Duration = Duration::from_secs(5);

/// Runs [`bridge`] on a thread of its own, so that a bridge that goes
/// wrong fails the test instead of holding it: what it returned, and its
/// output.
fn bridged<R, W>(socket: PathBuf, input: R, mut output: W) -> (Result<(), BridgeError>, W)
where
    R: Read + Send + 'static,
    W: Write + Send + 'static,
{
    let (done, ended) = mpsc::channel();
    std::thread::spawn(move || {
        let result = bridge(&socket, input, &mut output);
        let _ = done.send((result, output));
    });
    ended
        .recv_timeout(PATIENCE)
        .expect("the bridge ends in time")
}

/// A fake rakitrad: a socket in a fresh directory whose first `count`
/// connections are handed to `serve` in turn.
struct Server<T> {
    dir: PrivateDir,
    count: usize,
    stop: Arc<AtomicBool>,
    /// What each served connection gave, and how many more came.
    handle: JoinHandle<(Vec<T>, usize)>,
}

fn server<T: Send + 'static>(
    count: usize,
    serve: impl Fn(UnixStream) -> T + Send + 'static,
) -> Server<T> {
    let dir = private_dir().unwrap();
    let listener = UnixListener::bind(socket(&dir)).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stopped = Arc::clone(&stop);
    let handle = std::thread::spawn(move || {
        let mut served = Vec::new();
        let mut more = 0;
        for stream in listener.incoming() {
            if stopped.load(Ordering::Acquire) {
                break;
            }
            let stream = stream.unwrap();
            // A bridge that goes wrong fails the test instead of holding it.
            stream.set_read_timeout(Some(PATIENCE)).unwrap();
            stream.set_write_timeout(Some(PATIENCE)).unwrap();
            if served.len() < count {
                served.push(serve(stream));
            } else {
                // Closed at once, as rakitrad does with what it will not
                // serve.
                more = usize::saturating_add(more, 1);
            }
        }
        (served, more)
    });
    Server {
        dir,
        count,
        stop,
        handle,
    }
}

impl<T> Server<T> {
    fn path(&self) -> PathBuf {
        socket(&self.dir)
    }

    /// Stops serving and gives what each connection gave; fails unless the
    /// bridge made exactly `count` connections.
    fn join(self) -> Vec<T> {
        self.stop.store(true, Ordering::Release);
        // Wakes the server, which takes this connection as its sign to stop.
        UnixStream::connect(self.path()).unwrap();
        let (served, more) = self.handle.join().unwrap();
        assert_eq!((served.len(), more), (self.count, 0), "connections made");
        served
    }
}

fn socket(dir: &PrivateDir) -> PathBuf {
    dir.path().join("api.sock")
}

/// One request from `stream`, as it came.
fn read_request(stream: &UnixStream) -> Vec<u8> {
    let mut reader = BufReader::new(stream);
    let head = framing::read_head(&mut reader).unwrap().unwrap();
    let mut request = head.bytes;
    framing::copy_body(&mut reader, head.body, &mut request).unwrap();
    request
}

/// Answers one request with `answer` and closes, as rakitrad does.
fn answer_with(answer: &'static [u8]) -> impl Fn(UnixStream) -> Vec<u8> {
    move |mut stream| {
        let request = read_request(&stream);
        stream.write_all(answer).unwrap();
        request
    }
}

/// A reader that records how much each read asks for, then ends.
struct Asks(Vec<usize>);

impl Read for Asks {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.0.push(buffer.len());
        Ok(0)
    }
}

/// Every byte value, many times over: more than one read's worth.
fn noise() -> Vec<u8> {
    (0..=u8::MAX).cycle().take(CHUNK * 5 + 7).collect()
}

const GET: &[u8] = b"GET /v1/version HTTP/1.1\r\nhost: rakitra\r\n\r\n";

/// A `PUT` with `body`, framed by its length.
fn put(body: &[u8]) -> Vec<u8> {
    let mut request = format!(
        "PUT /v1/x HTTP/1.1\r\ncontent-length: {}\r\n\r\n",
        body.len()
    )
    .into_bytes();
    request.extend_from_slice(body);
    request
}

const CHUNKED: &[u8] =
    b"POST /v1/y HTTP/1.1\r\ntransfer-encoding: chunked\r\n\r\n3;x\r\nabc\r\n0\r\nt: 1\r\n\r\n";

#[test]
fn each_request_goes_over_a_connection_of_its_own() {
    let server = server(3, |mut stream| {
        let request = read_request(&stream);
        let mut answer = b"answer to ".to_vec();
        answer.extend_from_slice(&request[..4]);
        stream.write_all(&answer).unwrap();
        request
    });
    let mut input = GET.to_vec();
    input.extend_from_slice(&put(&noise()));
    input.extend_from_slice(CHUNKED);
    let (result, output) = bridged(server.path(), Cursor::new(input), Vec::new());
    result.unwrap();

    assert_eq!(output, b"answer to GET answer to PUT answer to POST");
    let seen = server.join();
    assert_eq!(seen[0], GET);
    assert_eq!(seen[1], put(&noise()));
    assert_eq!(seen[2], CHUNKED);
}

#[test]
fn empty_stdin_ends_the_bridge_without_connecting() {
    let dir = private_dir().unwrap();
    let mut output = Vec::new();
    bridge(&socket(&dir), io::empty(), &mut output).unwrap();
    assert_eq!(output, b"");
}

#[test]
fn the_rest_of_a_request_rakitrad_did_not_read_is_dropped() {
    // rakitrad may answer early (401, 413) and close without reading the
    // whole request; Linux then resets the bridge's reads after the answer.
    let server = server(2, |mut stream| {
        let mut first = [0; 4];
        stream.read_exact(&mut first).unwrap();
        stream.write_all(b"HTTP/1.1 413").unwrap();
        first
    });
    let mut input = put(&noise());
    input.extend_from_slice(GET);
    let (result, output) = bridged(server.path(), Cursor::new(input), Vec::new());
    result.unwrap();

    assert_eq!(output, b"HTTP/1.1 413HTTP/1.1 413");
    assert_eq!(server.join(), [*b"PUT ", *b"GET "]);
}

#[test]
fn stdin_that_ends_in_a_request_rakitrad_answered_ends_the_bridge_quietly() {
    // The client read the early answer and went away, mid-upload: nothing
    // is wrong, and nobody is left to hear about it.
    let (notes, answered) = mpsc::channel();
    let server = server(1, |mut stream| {
        let mut first = [0; 4];
        stream.read_exact(&mut first).unwrap();
        stream.write_all(b"HTTP/1.1 401").unwrap();
        first
    });
    let (input, mut far) = UnixStream::pair().unwrap();
    let mut request = put(&noise());
    request.truncate(request.len() - 1);
    far.write_all(&request).unwrap();
    let output = Flushes {
        held: Vec::new(),
        notes,
    };
    let path = server.path();
    let running = std::thread::spawn(move || {
        let (result, output) = bridged(path, input, output);
        result.map(|()| output.held)
    });

    // The client goes once it has the answer.
    assert_eq!(answered.recv_timeout(PATIENCE).unwrap(), b"HTTP/1.1 401");
    drop(far);
    assert_eq!(running.join().unwrap().unwrap(), b"HTTP/1.1 401");
    assert_eq!(server.join(), [*b"PUT "]);
}

#[test]
fn a_request_that_cannot_be_read_ends_the_bridge_before_connecting() {
    use std::error::Error as _;
    let dir = private_dir().unwrap();
    let error = bridge(
        &socket(&dir),
        Cursor::new(b"GET / HTTP/1.1\n\n".to_vec()),
        &mut Vec::new(),
    )
    .unwrap_err();
    assert!(matches!(
        error,
        BridgeError::Request(FramingError::Invalid(_))
    ));
    assert_eq!(error.to_string(), "cannot read a request from stdin");
    assert_eq!(
        error.source().unwrap().to_string(),
        "the request is malformed: a line does not end with its one CRLF"
    );
}

/// Reads what comes over `stream` until the bridge shuts it.
fn read_all(mut stream: UnixStream) -> Vec<u8> {
    let mut request = Vec::new();
    stream.read_to_end(&mut request).unwrap();
    request
}

#[test]
fn a_body_that_cannot_be_read_ends_its_connection_and_the_bridge() {
    // rakitrad sees the request end, and its answer still comes through.
    let server = server(1, |stream| {
        let request = read_all(stream.try_clone().unwrap());
        // With the read side shut, the answer may have nowhere to go.
        let _ = (&stream).write_all(b"HTTP/1.1 400");
        request
    });
    let input = b"POST / HTTP/1.1\r\ntransfer-encoding: chunked\r\n\r\n1\r\nxy\r\n".to_vec();
    let (result, output) = bridged(server.path(), Cursor::new(input.clone()), Vec::new());
    let error = result.unwrap_err();

    let BridgeError::Request(error) = error else {
        panic!("{error:?}");
    };
    assert_eq!(
        error.to_string(),
        "the request is malformed: a chunk is longer than its size"
    );
    assert_eq!(output, b"HTTP/1.1 400");
    // What went on is the start of the request.
    let seen = server.join().remove(0);
    assert_eq!(seen, input[..seen.len()]);
}

#[test]
fn stdin_that_ends_in_an_unanswered_request_ends_the_bridge_quietly() {
    // The client went away: its own deadline, or an upload it could not
    // finish. Its error is its own to tell, not the bridge's.
    let server = server(1, read_all);
    let input = b"POST / HTTP/1.1\r\ntransfer-encoding: chunked\r\n\r\n5\r\nab".to_vec();
    let (result, output) = bridged(server.path(), Cursor::new(input.clone()), Vec::new());
    result.unwrap();

    assert_eq!(output, b"");
    assert_eq!(server.join(), [input]);
}

#[test]
fn stdin_that_ends_in_a_request_head_ends_the_bridge_quietly() {
    let dir = private_dir().unwrap();
    bridge(
        &socket(&dir),
        Cursor::new(b"GET / HTTP/1.1\r\nhost: r".to_vec()),
        &mut Vec::new(),
    )
    .unwrap();
}

#[test]
fn a_connection_rakitrad_closes_without_an_answer_ends_the_bridge() {
    // rakitrad closes at once what it will not serve (too many
    // connections); the client must see its end, not wait for an answer.
    for body in [Vec::new(), noise()] {
        let server = server(1, |stream| {
            let mut first = [0; 4];
            (&stream).read_exact(&mut first).unwrap();
            first
        });
        let mut input = put(&body);
        input.extend_from_slice(GET);

        let error = bridged(server.path(), Cursor::new(input), Vec::new())
            .0
            .unwrap_err();

        assert!(matches!(error, BridgeError::Unanswered), "{error:?}");
        assert_eq!(
            error.to_string(),
            "rakitrad closed the connection without an answer"
        );
        assert_eq!(server.join(), [*b"PUT "]);
    }
}

#[test]
fn stdin_that_stays_open_after_a_request_does_not_hold_back_its_answer() {
    let (notes, answered) = mpsc::channel();
    let server = server(1, answer_with(b"answer"));
    // The far end of `input` stays open, so stdin does not end.
    let (input, mut far) = UnixStream::pair().unwrap();
    far.write_all(GET).unwrap();
    let output = Flushes {
        held: Vec::new(),
        notes,
    };
    let path = server.path();
    let running = std::thread::spawn(move || {
        let (result, output) = bridged(path, input, output);
        result.map(|()| output.held)
    });

    assert_eq!(answered.recv_timeout(PATIENCE).unwrap(), b"answer");
    drop(far);
    assert_eq!(running.join().unwrap().unwrap(), b"answer");
    assert_eq!(server.join(), [GET]);
}

/// Sends a note each time it is flushed, with what it holds by then.
struct Flushes {
    held: Vec<u8>,
    notes: mpsc::Sender<Vec<u8>>,
}

impl Write for Flushes {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.held.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        // The test may have stopped listening; that is its own failure.
        let _ = self.notes.send(self.held.clone());
        Ok(())
    }
}

#[test]
fn each_piece_of_an_answer_is_flushed_before_the_next_arrives() {
    let (notes, flushed) = mpsc::channel();
    // The second event is only sent once the first reached the output, as
    // a log stream sends its next event only after a poll.
    let server = server(1, move |mut stream| {
        read_request(&stream);
        stream.write_all(b"event: log\n\n").unwrap();
        let first = flushed.recv_timeout(PATIENCE).unwrap();
        stream.write_all(b": keep-alive\n").unwrap();
        first
    });
    let output = Flushes {
        held: Vec::new(),
        notes,
    };
    let (result, output) = bridged(server.path(), Cursor::new(GET.to_vec()), output);
    result.unwrap();
    assert_eq!(output.held, b"event: log\n\n: keep-alive\n");
    assert_eq!(server.join(), [b"event: log\n\n"]);
}

#[test]
fn a_missing_socket_is_a_connect_error() {
    let dir = private_dir().unwrap();
    let error = bridge(&socket(&dir), Cursor::new(GET.to_vec()), &mut Vec::new()).unwrap_err();
    assert!(matches!(&error, BridgeError::Connect(source) if source.kind() == ErrorKind::NotFound));
    assert_eq!(error.to_string(), "cannot connect to rakitrad");
}

/// An output that cannot be written: ssh went away.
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
fn an_output_that_cannot_be_written_ends_the_bridge() {
    let server = server(1, answer_with(b"lost"));
    let error = bridged(server.path(), Cursor::new(GET.to_vec()), Closed)
        .0
        .unwrap_err();
    assert_eq!(server.join(), [GET]);
    assert!(
        matches!(&error, BridgeError::Output(source) if source.kind() == ErrorKind::BrokenPipe)
    );
    assert_eq!(error.to_string(), "cannot write to stdout");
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
    let mut output = Vec::new();
    let copied = pump(
        &mut Steps(vec![
            Ok(b"a"),
            Err(io::Error::from(ErrorKind::Interrupted)),
            Ok(b"b"),
        ]),
        &mut output,
    );
    assert!(copied.unwrap());
    assert_eq!(output, b"ab");
}

#[test]
fn pump_says_whether_rakitrad_sent_anything_before_its_end() {
    let reset = || Err(io::Error::from(ErrorKind::ConnectionReset));
    for (steps, sent) in [
        (vec![], false),
        (vec![reset()], false),
        (vec![Ok(&b"answer"[..])], true),
        (vec![Ok(&b"answer"[..]), reset()], true),
    ] {
        assert_eq!(pump(&mut Steps(steps), &mut Vec::new()).unwrap(), sent);
    }
}

#[test]
fn a_failed_read_from_rakitrad_is_a_socket_error() {
    let mut output = Vec::new();
    let error = pump(
        &mut Steps(vec![
            Ok(b"partial"),
            Err(io::Error::from(ErrorKind::TimedOut)),
        ]),
        &mut output,
    )
    .unwrap_err();
    assert!(matches!(&error, BridgeError::Socket(source) if source.kind() == ErrorKind::TimedOut));
    assert_eq!(error.to_string(), "the connection to rakitrad failed");
    assert_eq!(output, b"partial");
}

#[test]
fn errors_name_their_cause_as_source() {
    use std::error::Error as _;
    let error = BridgeError::Connect(io::Error::from(ErrorKind::PermissionDenied));
    assert_eq!(
        error.source().unwrap().to_string(),
        io::Error::from(ErrorKind::PermissionDenied).to_string()
    );
    assert!(
        BridgeError::Output(io::Error::from(ErrorKind::BrokenPipe))
            .source()
            .is_some()
    );
    assert!(
        BridgeError::Socket(io::Error::from(ErrorKind::BrokenPipe))
            .source()
            .is_some()
    );
    assert!(
        BridgeError::Request(FramingError::Truncated)
            .source()
            .is_some()
    );
    assert!(BridgeError::Unanswered.source().is_none());
}

#[test]
fn each_read_from_rakitrad_asks_for_16_kib() {
    // The bridge's one buffer: big enough for a log page, small for the
    // 4 MiB bridge budget.
    let mut asks = Asks(Vec::new());
    assert!(!pump(&mut asks, &mut Vec::new()).unwrap());
    assert_eq!(asks.0, [16 * 1024]);
}

const UPGRADE: &[u8] = b"GET /t HTTP/1.1\r\nConnection: upgrade\r\nUpgrade: websocket\r\n\r\n";

#[test]
fn after_a_switch_the_bytes_go_both_ways_until_rakitrad_closes() {
    let daemon = server(1, |mut stream| {
        let request = read_request(&stream);
        stream
            .write_all(b"HTTP/1.1 101 Switching Protocols\r\n\r\nhello")
            .unwrap();
        let mut typed = [0; 4];
        stream.read_exact(&mut typed).unwrap();
        stream.write_all(&typed).unwrap();
        request
    });
    let input = [UPGRADE, b"ping"].concat();

    let (result, output) = bridged(daemon.path(), Cursor::new(input), Vec::new());

    result.unwrap();
    assert_eq!(output, b"HTTP/1.1 101 Switching Protocols\r\n\r\nhelloping");
    assert_eq!(daemon.join(), [UPGRADE.to_vec()]);
}

#[test]
fn a_refused_switch_leaves_the_bridge_taking_requests() {
    let daemon = server(2, answer_with(b"HTTP/1.1 403 Forbidden\r\n\r\n"));
    let input = [UPGRADE, UPGRADE].concat();

    let (result, output) = bridged(daemon.path(), Cursor::new(input), Vec::new());

    result.unwrap();
    assert_eq!(
        output,
        b"HTTP/1.1 403 Forbidden\r\n\r\nHTTP/1.1 403 Forbidden\r\n\r\n"
    );
    assert_eq!(daemon.join().len(), 2);
}

#[test]
fn a_switch_rakitrad_does_not_answer_is_an_error() {
    let daemon = server(1, |stream| read_request(&stream));

    let (result, output) = bridged(daemon.path(), Cursor::new(UPGRADE), Vec::new());

    assert!(matches!(result, Err(BridgeError::Unanswered)));
    assert_eq!(output.len(), 0);
    daemon.join();
}
