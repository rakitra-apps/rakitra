use std::io::{Cursor, ErrorKind};
use std::os::unix::net::UnixListener;
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::Duration;

use rakitra_testkit::{PrivateDir, private_dir};

use super::*;

/// How long a test waits for the other side before it fails.
const PATIENCE: Duration = Duration::from_secs(10);

/// A socket in a fresh directory whose one connection is handed to `serve`.
fn server<T: Send + 'static>(
    serve: impl FnOnce(UnixStream) -> T + Send + 'static,
) -> (PrivateDir, JoinHandle<T>) {
    let dir = private_dir().unwrap();
    let listener = UnixListener::bind(dir.path().join("api.sock")).unwrap();
    let handle = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        serve(stream)
    });
    (dir, handle)
}

fn socket(dir: &PrivateDir) -> std::path::PathBuf {
    dir.path().join("api.sock")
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

#[test]
fn bytes_go_both_ways_unchanged() {
    let (dir, server) = server(|mut stream| {
        let mut request = Vec::new();
        stream.read_to_end(&mut request).unwrap();
        stream.write_all(&request).unwrap();
        request
    });
    let mut output = Vec::new();
    bridge(&socket(&dir), Cursor::new(noise()), &mut output).unwrap();
    assert_eq!(output, noise());
    assert_eq!(server.join().unwrap(), noise());
}

#[test]
fn the_end_of_stdin_ends_the_requests_but_not_the_answer() {
    // The server only answers once it has seen the end of the requests.
    let (dir, server) = server(|mut stream| {
        let mut request = Vec::new();
        stream.read_to_end(&mut request).unwrap();
        stream.write_all(b"answer").unwrap();
        request
    });
    let mut output = Vec::new();
    bridge(&socket(&dir), Cursor::new(b"GET".to_vec()), &mut output).unwrap();
    assert_eq!(output, b"answer");
    assert_eq!(server.join().unwrap(), b"GET");
}

#[test]
fn empty_stdin_still_gets_the_answer() {
    let (dir, server) = server(|mut stream| {
        let mut request = Vec::new();
        stream.read_to_end(&mut request).unwrap();
        stream.write_all(b"bye").unwrap();
        request
    });
    let mut output = Vec::new();
    bridge(&socket(&dir), io::empty(), &mut output).unwrap();
    assert_eq!(output, b"bye");
    assert_eq!(server.join().unwrap(), b"");
}

#[test]
fn rakitrad_closing_with_requests_unread_still_ends_cleanly() {
    // rakitrad may answer early (401, 413) and close without reading the
    // whole request; Linux then resets the bridge's reads after the answer.
    let (dir, server) = server(|mut stream| {
        let mut first = [0; 1];
        stream.read_exact(&mut first).unwrap();
        stream.write_all(b"HTTP/1.1 413").unwrap();
        first
    });
    let mut output = Vec::new();
    bridge(&socket(&dir), Cursor::new(b"ab".to_vec()), &mut output).unwrap();
    assert_eq!(output, b"HTTP/1.1 413");
    assert_eq!(server.join().unwrap(), *b"a");
}

#[test]
fn rakitrad_closing_ends_the_bridge_while_stdin_stays_open() {
    let (dir, server) = server(|mut stream| stream.write_all(b"closing"));
    // The far end of `input` stays open, so stdin never ends.
    let (input, _keep_open) = UnixStream::pair().unwrap();
    let mut output = Vec::new();
    bridge(&socket(&dir), input, &mut output).unwrap();
    assert_eq!(output, b"closing");
    server.join().unwrap().unwrap();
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
    let (dir, server) = server(move |mut stream| {
        stream.write_all(b"event: log\n\n").unwrap();
        let first = flushed.recv_timeout(PATIENCE).unwrap();
        stream.write_all(b": keep-alive\n").unwrap();
        first
    });
    let (input, _keep_open) = UnixStream::pair().unwrap();
    let mut output = Flushes {
        held: Vec::new(),
        notes,
    };
    bridge(&socket(&dir), input, &mut output).unwrap();
    assert_eq!(output.held, b"event: log\n\n: keep-alive\n");
    assert_eq!(server.join().unwrap(), b"event: log\n\n");
}

#[test]
fn a_missing_socket_is_a_connect_error() {
    let dir = private_dir().unwrap();
    let error = bridge(&socket(&dir), io::empty(), &mut Vec::new()).unwrap_err();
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
    let (dir, server) = server(|mut stream| stream.write_all(b"lost"));
    let (input, _keep_open) = UnixStream::pair().unwrap();
    let error = bridge(&socket(&dir), input, &mut Closed).unwrap_err();
    server.join().unwrap().unwrap();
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
    pump(
        &mut Steps(vec![
            Ok(b"a"),
            Err(io::Error::from(ErrorKind::Interrupted)),
            Ok(b"b"),
        ]),
        &mut output,
    )
    .unwrap();
    assert_eq!(output, b"ab");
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
}

#[test]
fn each_read_from_rakitrad_asks_for_16_kib() {
    // The bridge's one buffer: big enough for a log page, small for the
    // 4 MiB bridge budget.
    let mut asks = Asks(Vec::new());
    pump(&mut asks, &mut Vec::new()).unwrap();
    assert_eq!(asks.0, [16 * 1024]);
}
