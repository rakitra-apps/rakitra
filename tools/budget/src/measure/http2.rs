//! A visitor over HTTP/2, with just the frames the budget needs (RFC 9113).

use std::io::{self, Read, Write};
use std::sync::Arc;

use super::{APP_BODY, APP_HOST, Fault, Tally, Visitors};

/// Requests a visitor has open at once on its connection: 64 for all
/// visitors together. The budget holds for that many (docs/02-runtime.md),
/// not for all the proxy accepts.
pub(super) const STREAMS: u32 = 2;

/// How many times a visitor opens that many requests.
pub(super) const ROUNDS: u32 = 12;

/// What opens a connection, before the client's first frame.
const PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";

/// The most bytes a frame may carry, as no larger size was agreed to.
const MAX_PAYLOAD: usize = 16_384;

const DATA: u8 = 0;
const HEADERS: u8 = 1;
const RST_STREAM: u8 = 3;
const SETTINGS: u8 = 4;
const GOAWAY: u8 = 7;
const WINDOW_UPDATE: u8 = 8;

const ACK: u8 = 1;
const END_STREAM: u8 = 1;
/// `END_STREAM` and `END_HEADERS` (4): a request that is its head alone.
const WHOLE: u8 = 5;

/// `:status: 200` in HPACK's static table, which an answer starts with.
const STATUS_200: u8 = 0x88;

/// What a visitor adds to the connection's window, so that only each
/// stream's own window paces its answer.
const WINDOW: u32 = 1 << 30;

/// One visitor: opens [`STREAMS`] requests at once, [`ROUNDS`] times over on
/// one connection. `visitors` must reach the proxy over TLS.
pub(super) fn visit(visitors: &Visitors) -> Result<Tally, Fault> {
    let mut stream = visitors
        .connect(APP_HOST)
        .map_err(Fault::io("connecting to the proxy"))?;
    converse(stream.get_mut())
}

/// The same visitors, who now ask for HTTP/2.
pub(super) fn asking(visitors: &Visitors) -> Visitors {
    Visitors {
        tls: visitors.tls.as_deref().map(|tls| {
            let mut tls = tls.clone();
            tls.alpn_protocols = vec![b"h2".to_vec()];
            Arc::new(tls)
        }),
        ..*visitors
    }
}

fn converse(stream: &mut (impl Read + Write + ?Sized)) -> Result<Tally, Fault> {
    let sending = || Fault::io("sending through the proxy over HTTP/2");
    let mut opening = PREFACE.to_vec();
    opening.extend(frame(SETTINGS, 0, 0, &[]));
    opening.extend(frame(WINDOW_UPDATE, 0, 0, &WINDOW.to_be_bytes()));
    send(stream, &opening).map_err(sending())?;
    let first = read_frame(stream).map_err(reading())?;
    if first.kind != SETTINGS {
        return Err(wrong(&first));
    }
    send(stream, &frame(SETTINGS, ACK, 0, &[])).map_err(sending())?;

    let mut tally = Tally::default();
    // Clients number their streams with odd numbers.
    let mut ids = (1_u32..).step_by(2);
    for _ in 0..ROUNDS {
        let mut requests = Vec::new();
        for id in ids.by_ref().take(usize::try_from(STREAMS).unwrap_or(1)) {
            requests.extend(frame(HEADERS, WHOLE, id, &request()));
        }
        send(stream, &requests).map_err(sending())?;
        read_round(stream)?;
        tally.multiplexed = tally.multiplexed.saturating_add(u64::from(STREAMS));
    }
    Ok(tally)
}

/// Reads until each of [`STREAMS`] requests is answered by the app: a 200
/// with its whole body.
fn read_round(stream: &mut (impl Read + ?Sized)) -> Result<(), Fault> {
    let (mut open, mut heads, mut body) = (STREAMS, 0_u32, 0_usize);
    while open > 0 {
        let frame = read_frame(stream).map_err(reading())?;
        match frame.kind {
            HEADERS if frame.payload.first() == Some(&STATUS_200) => {
                heads = heads.saturating_add(1);
            }
            DATA => body = body.saturating_add(frame.payload.len()),
            HEADERS | RST_STREAM | GOAWAY => return Err(wrong(&frame)),
            // Settings, windows and pings need no answer in so short a visit.
            _ => continue,
        }
        if frame.flags & END_STREAM != 0 {
            open = open.saturating_sub(1);
        }
    }
    let whole = usize::try_from(STREAMS)
        .unwrap_or(usize::MAX)
        .saturating_mul(APP_BODY);
    if (heads, body) == (STREAMS, whole) {
        Ok(())
    } else {
        Err(Fault::WrongAnswer {
            who: "proxy",
            detail: format!("{heads} answers over HTTP/2 with {body} bytes in all"),
        })
    }
}

/// A `GET https://app.example/` in HPACK: three fields of the static table,
/// and `:authority` written out.
fn request() -> Vec<u8> {
    let mut block = vec![0x82, 0x87, 0x84, 0x01];
    block.push(u8::try_from(APP_HOST.len()).unwrap_or(u8::MAX));
    block.extend_from_slice(APP_HOST.as_bytes());
    block
}

/// One frame read from the proxy.
struct Frame {
    kind: u8,
    flags: u8,
    payload: Vec<u8>,
}

/// A frame to send; every payload sent here is a few bytes long.
fn frame(kind: u8, flags: u8, stream: u32, payload: &[u8]) -> Vec<u8> {
    let len = u8::try_from(payload.len()).unwrap_or(u8::MAX);
    let mut frame = vec![0, 0, len, kind, flags];
    frame.extend_from_slice(&stream.to_be_bytes());
    frame.extend_from_slice(payload);
    frame
}

fn read_frame(stream: &mut (impl Read + ?Sized)) -> io::Result<Frame> {
    let mut head = [0; 9];
    stream.read_exact(&mut head)?;
    let [high, middle, low, kind, flags, ..] = head;
    let len = usize::try_from(u32::from_be_bytes([0, high, middle, low])).unwrap_or(usize::MAX);
    if len > MAX_PAYLOAD {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut payload = vec![0; len];
    stream.read_exact(&mut payload)?;
    Ok(Frame {
        kind,
        flags,
        payload,
    })
}

fn send(stream: &mut (impl Write + ?Sized), bytes: &[u8]) -> io::Result<()> {
    stream.write_all(bytes)?;
    stream.flush()
}

fn reading() -> impl FnOnce(io::Error) -> Fault {
    Fault::io("reading an answer over HTTP/2")
}

fn wrong(frame: &Frame) -> Fault {
    let start: Vec<u8> = frame.payload.iter().copied().take(16).collect();
    Fault::WrongAnswer {
        who: "proxy",
        detail: format!("an HTTP/2 frame of kind {} with {start:?}", frame.kind),
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    const END_HEADERS: u8 = 4;

    /// A proxy that has said all of `says` from the start, and keeps what it
    /// is told.
    struct Told {
        says: io::Cursor<Vec<u8>>,
        heard: Vec<u8>,
        /// How many times it can be written to.
        writes: usize,
    }

    impl Read for Told {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            self.says.read(buffer)
        }
    }

    impl Write for Told {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.writes = self
                .writes
                .checked_sub(1)
                .ok_or(io::ErrorKind::BrokenPipe)?;
            self.heard.extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn told(frames: &[Vec<u8>], writes: usize) -> Told {
        Told {
            says: io::Cursor::new(frames.concat()),
            heard: Vec::new(),
            writes,
        }
    }

    /// The frame of a whole body, with a length `frame` cannot write.
    fn data(len: usize, flags: u8) -> Vec<u8> {
        let [_, length @ ..] = u32::try_from(len).unwrap().to_be_bytes();
        let mut data = length.to_vec();
        data.extend([DATA, flags, 0, 0, 0, 1]);
        data.extend(vec![b'a'; len]);
        data
    }

    fn head(flags: u8) -> Vec<u8> {
        frame(HEADERS, END_HEADERS | flags, 1, &[STATUS_200])
    }

    fn round() -> Vec<Vec<u8>> {
        (0..STREAMS)
            .flat_map(|_| [head(0), data(APP_BODY, 0), data(0, END_STREAM)])
            .collect()
    }

    fn detail(result: Result<impl Sized, Fault>) -> String {
        match result.map(|_| ()) {
            Err(Fault::WrongAnswer { detail, .. }) => detail,
            other => panic!("{other:?}"),
        }
    }

    fn failed_at(result: Result<Tally, Fault>) -> String {
        match result {
            Err(Fault::Io { action, .. }) => action,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_visit_opens_its_requests_at_once_and_counts_the_answers() {
        let mut says = vec![frame(SETTINGS, 0, 0, &[])];
        for _ in 0..ROUNDS {
            says.push(frame(WINDOW_UPDATE, 0, 0, &[0, 0, 0, 1]));
            says.extend(round());
        }
        let mut proxy = told(&says, usize::MAX);

        let tally = converse(&mut proxy).unwrap();

        assert_eq!(tally.multiplexed, u64::from(STREAMS * ROUNDS));
        let mut heard = proxy.heard.strip_prefix(PREFACE).unwrap();
        let mut frames = Vec::new();
        while !heard.is_empty() {
            let id = u32::from_be_bytes(heard[5..9].try_into().unwrap());
            let frame = read_frame(&mut heard).unwrap();
            frames.push((frame.kind, frame.flags, id, frame.payload));
        }
        assert_eq!(
            frames[..3],
            [
                (SETTINGS, 0, 0, vec![]),
                (WINDOW_UPDATE, 0, 0, vec![0x40, 0, 0, 0]),
                (SETTINGS, 1, 0, vec![]),
            ]
        );
        let requests: Vec<_> = (0..STREAMS * ROUNDS)
            .map(|at| {
                (
                    HEADERS,
                    5,
                    at * 2 + 1,
                    b"\x82\x87\x84\x01\x0bapp.example".to_vec(),
                )
            })
            .collect();
        assert_eq!(frames[3..], requests);
    }

    #[test]
    fn a_proxy_that_does_not_open_with_its_settings_is_a_wrong_answer() {
        let goaway = frame(GOAWAY, 0, 0, &[9]);
        assert_eq!(
            detail(converse(&mut told(&[goaway], usize::MAX))),
            "an HTTP/2 frame of kind 7 with [9]"
        );
    }

    #[test]
    fn anything_but_a_200_is_a_wrong_answer() {
        for (kind, payload) in [(HEADERS, 0x8d), (RST_STREAM, 8), (GOAWAY, 11)] {
            let frames = [head(0), frame(kind, END_HEADERS, 1, &[payload])];
            assert_eq!(
                detail(read_round(&mut told(&frames, 0))),
                format!("an HTTP/2 frame of kind {kind} with [{payload}]")
            );
        }
    }

    #[test]
    fn answers_without_their_whole_body_are_wrong() {
        let mut short = round();
        short[1] = data(APP_BODY - 1, 0);
        assert_eq!(
            detail(read_round(&mut told(&short, 0))),
            "2 answers over HTTP/2 with 32767 bytes in all"
        );

        let empty: Vec<_> = (0..STREAMS).map(|_| head(END_STREAM)).collect();
        assert_eq!(
            detail(read_round(&mut told(&empty, 0))),
            "2 answers over HTTP/2 with 0 bytes in all"
        );

        let mut headless = round();
        headless.remove(0);
        assert_eq!(
            detail(read_round(&mut told(&headless, 0))),
            "1 answers over HTTP/2 with 32768 bytes in all"
        );
    }

    #[test]
    fn a_connection_that_ends_early_fails_where_it_ended() {
        let sending = "sending through the proxy over HTTP/2";
        let reading = "reading an answer over HTTP/2";
        let settings = || vec![frame(SETTINGS, 0, 0, &[])];
        for (says, writes, action) in [
            (vec![], 0, sending),
            (vec![], 1, reading),
            (settings(), 1, sending),
            (settings(), 2, sending),
            (settings(), 3, reading),
        ] {
            assert_eq!(
                failed_at(converse(&mut told(&says, writes))),
                action,
                "after {writes} writes"
            );
        }
    }

    #[test]
    fn a_frame_is_read_up_to_the_agreed_size() {
        let whole = data(MAX_PAYLOAD, 0);
        assert_eq!(
            read_frame(&mut &whole[..]).unwrap().payload.len(),
            MAX_PAYLOAD
        );

        let kind = |bytes: &[u8]| read_frame(&mut &bytes[..]).map(|_| ()).unwrap_err().kind();
        assert_eq!(kind(&data(MAX_PAYLOAD + 1, 0)), io::ErrorKind::InvalidData);
        assert_eq!(
            kind(&whole[..whole.len() - 1]),
            io::ErrorKind::UnexpectedEof
        );
    }
}
