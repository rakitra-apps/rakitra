//! The app the `deploy` scenario deploys, and the client it checks the app
//! with through `rakitra-proxy`: the `rakitra-vm-app` binary.
//!
//! - `rakitra-vm-app serve` listens on `127.0.0.1:$PORT`, as Rakitra starts
//!   an app, and answers every request with `200` and [`BODY`].
//! - `rakitra-vm-app get ADDR HOST [PATH [ENCODING]]` sends `GET PATH` (`/`
//!   by default) with `Host: HOST` to `ADDR`, and `Accept-Encoding: ENCODING`
//!   when given, and prints the status code on the first line, then the body.
//!
//! Both are std only, so the image needs neither curl nor a toolchain.

use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::process::ExitCode;
use std::time::Duration;

/// What the app answers to every request.
pub const BODY: &str = "hello from the deployed app\n";

/// The longest request or response head read, in bytes.
pub const MAX_HEAD: usize = 8 * 1024;

/// The longest response `get` reads, in bytes.
pub const MAX_RESPONSE: u64 = 64 * 1024;

/// How long one read, write or connect may take.
pub const IO_TIMEOUT: Duration = Duration::from_secs(5);

/// What the binary was asked to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mode {
    /// Serve on `127.0.0.1` at this port.
    Serve(u16),
    /// Request `path` from `addr` with this `Host`.
    Get {
        /// Where to connect.
        addr: SocketAddr,
        /// The `Host` header.
        host: String,
        /// The request target, sent as it is.
        path: String,
        /// The `Accept-Encoding` header, if any.
        encoding: Option<String>,
    },
}

/// The mode `args` (without the program name) ask for; `port` is `$PORT`.
///
/// # Errors
///
/// The usage line, or what is wrong with `$PORT` or the address.
pub fn mode(args: &[String], port: Option<&str>) -> Result<Mode, String> {
    match args {
        [serve] if serve == "serve" => {
            let port = port.ok_or("PORT is not set")?;
            port.parse::<u16>()
                .ok()
                .filter(|port| *port != 0)
                .map(Mode::Serve)
                .ok_or_else(|| format!("PORT {port:?} is not a port"))
        }
        [get, addr, host, rest @ ..] if get == "get" && rest.len() <= 2 => {
            let addr = addr
                .parse()
                .map_err(|_| format!("{addr:?} is not an address such as 127.0.0.1:8080"))?;
            let plain = |text: &str| !text.bytes().any(|b| b.is_ascii_control() || b == b' ');
            if host.is_empty() || !plain(host) {
                return Err(format!("{host:?} is not a host"));
            }
            let path = rest.first().map_or("/", String::as_str);
            if !path.starts_with('/') || !plain(path) {
                return Err(format!("{path:?} is not a request target"));
            }
            let encoding = rest.get(1).cloned();
            if let Some(encoding) = &encoding
                && (encoding.is_empty() || encoding.bytes().any(|b| b.is_ascii_control()))
            {
                return Err(format!("{encoding:?} is not an encoding list"));
            }
            Ok(Mode::Get {
                addr,
                host: host.clone(),
                path: path.to_owned(),
                encoding,
            })
        }
        _ => Err(
            "usage: rakitra-vm-app serve | rakitra-vm-app get ADDR HOST [PATH [ENCODING]]"
                .to_owned(),
        ),
    }
}

/// Reads up to the end of a head (`\r\n\r\n`), [`MAX_HEAD`] bytes or the
/// end of the stream, whichever comes first.
fn read_head(stream: &mut impl Read) -> io::Result<Vec<u8>> {
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while head.len() < MAX_HEAD && !head.ends_with(b"\r\n\r\n") {
        if stream.read(&mut byte)? == 0 {
            break;
        }
        head.push(byte[0]);
    }
    Ok(head)
}

/// Answers one request on `stream` with `200` and [`BODY`].
///
/// # Errors
///
/// When the request cannot be read or the answer written.
pub fn answer(stream: &mut (impl Read + Write)) -> io::Result<()> {
    read_head(stream)?;
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{BODY}",
        BODY.len()
    )?;
    stream.flush()
}

/// Answers every connection to `listener`, one at a time, for ever. A
/// connection that fails is dropped; the next one is served.
pub fn serve(listener: &TcpListener) -> ! {
    loop {
        if let Ok((mut stream, _)) = listener.accept() {
            // A client that stalls or goes away only loses its own answer.
            let _ = stream
                .set_read_timeout(Some(IO_TIMEOUT))
                .and_then(|()| stream.set_write_timeout(Some(IO_TIMEOUT)))
                .and_then(|()| answer(&mut stream));
        }
    }
}

/// Sends `GET path` with `Host: host` to `addr`, with `Accept-Encoding`
/// when `encoding` is given; the status code on the first line, then the
/// body.
///
/// # Errors
///
/// When the connection fails or times out, or the answer is not HTTP.
pub fn get(addr: SocketAddr, host: &str, path: &str, encoding: Option<&str>) -> io::Result<String> {
    let mut stream = TcpStream::connect_timeout(&addr, IO_TIMEOUT)?;
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    stream.set_write_timeout(Some(IO_TIMEOUT))?;
    let accept = encoding.map_or_else(String::new, |list| format!("Accept-Encoding: {list}\r\n"));
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: {host}\r\n{accept}Connection: close\r\n\r\n"
    )?;
    let mut response = Vec::new();
    stream.take(MAX_RESPONSE).read_to_end(&mut response)?;
    parse(&response)
}

/// The status code and body of `response`, as [`get`] prints them.
fn parse(response: &[u8]) -> io::Result<String> {
    let not_http = || io::Error::new(io::ErrorKind::InvalidData, "the answer is not HTTP/1.1");
    let text = String::from_utf8_lossy(response);
    let (head, body) = text.split_once("\r\n\r\n").ok_or_else(not_http)?;
    let status = head
        .strip_prefix("HTTP/1.1 ")
        .and_then(|rest| rest.get(..3))
        .filter(|code| code.bytes().all(|b| b.is_ascii_digit()))
        .ok_or_else(not_http)?;
    Ok(format!("{status}\n{body}"))
}

/// The whole program: `args` without the program name, `port` from
/// `$PORT`; `get` prints to `out`.
pub fn main_with_args(args: &[String], port: Option<&str>, out: &mut dyn Write) -> ExitCode {
    let result = match mode(args, port) {
        Ok(Mode::Serve(port)) => match TcpListener::bind(("127.0.0.1", port)) {
            Ok(listener) => serve(&listener),
            Err(error) => Err(format!("cannot listen on 127.0.0.1:{port}: {error}")),
        },
        Ok(Mode::Get {
            addr,
            host,
            path,
            encoding,
        }) => get(addr, &host, &path, encoding.as_deref())
            .map_err(|error| format!("GET http://{host}{path} through {addr}: {error}"))
            .and_then(|text| {
                out.write_all(text.as_bytes())
                    .map_err(|error| format!("cannot print the answer: {error}"))
            }),
        Err(usage) => Err(usage),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            let _ = writeln!(out, "error: {message}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::thread;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|arg| (*arg).to_owned()).collect()
    }

    /// A stream that reads `input` and records what is written.
    struct Duplex {
        input: Cursor<Vec<u8>>,
        output: Vec<u8>,
    }

    impl Read for Duplex {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.input.read(buf)
        }
    }

    impl Write for Duplex {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.output.write(buf)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn duplex(input: &[u8]) -> Duplex {
        Duplex {
            input: Cursor::new(input.to_vec()),
            output: Vec::new(),
        }
    }

    /// An app serving on a free port, for as long as the test runs.
    fn app() -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        thread::spawn(move || serve(&listener));
        addr
    }

    #[test]
    fn mode_reads_serve_with_its_port() {
        assert_eq!(mode(&args(&["serve"]), Some("8080")), Ok(Mode::Serve(8080)));
        assert_eq!(mode(&args(&["serve"]), Some("1")), Ok(Mode::Serve(1)));
        assert_eq!(
            mode(&args(&["serve"]), Some("65535")),
            Ok(Mode::Serve(65535))
        );
    }

    #[test]
    fn mode_refuses_a_missing_or_bad_port() {
        assert_eq!(
            mode(&args(&["serve"]), None),
            Err("PORT is not set".to_owned())
        );
        for port in ["0", "65536", "-1", "", " 80", "http", "8080\n"] {
            assert_eq!(
                mode(&args(&["serve"]), Some(port)),
                Err(format!("PORT {port:?} is not a port")),
                "{port:?}"
            );
        }
    }

    #[test]
    fn mode_reads_get_with_its_address_and_host() {
        assert_eq!(
            mode(&args(&["get", "127.0.0.1:8080", "web.test"]), None),
            Ok(Mode::Get {
                addr: "127.0.0.1:8080".parse().unwrap(),
                host: "web.test".to_owned(),
                path: "/".to_owned(),
                encoding: None,
            })
        );
    }

    #[test]
    fn mode_reads_get_with_a_path_and_an_encoding() {
        let list = [
            "get",
            "127.0.0.1:8080",
            "web.test",
            "/a/../b?c=d",
            "br, gzip",
        ];
        assert_eq!(
            mode(&args(&list[..4]), None),
            Ok(Mode::Get {
                addr: "127.0.0.1:8080".parse().unwrap(),
                host: "web.test".to_owned(),
                path: "/a/../b?c=d".to_owned(),
                encoding: None,
            })
        );
        assert_eq!(
            mode(&args(&list), None),
            Ok(Mode::Get {
                addr: "127.0.0.1:8080".parse().unwrap(),
                host: "web.test".to_owned(),
                path: "/a/../b?c=d".to_owned(),
                encoding: Some("br, gzip".to_owned()),
            })
        );
    }

    #[test]
    fn mode_refuses_a_bad_path_or_encoding() {
        for path in ["", "a", "/a b", "/a\r\nX: y", "/a\0"] {
            assert_eq!(
                mode(&args(&["get", "127.0.0.1:80", "a", path]), None),
                Err(format!("{path:?} is not a request target")),
                "{path:?}"
            );
        }
        for encoding in ["", "gzip\r\nX: y", "\0"] {
            assert_eq!(
                mode(&args(&["get", "127.0.0.1:80", "a", "/", encoding]), None),
                Err(format!("{encoding:?} is not an encoding list")),
                "{encoding:?}"
            );
        }
    }

    #[test]
    fn mode_refuses_a_bad_address_or_host() {
        assert!(
            mode(&args(&["get", "localhost:80", "web.test"]), None)
                .unwrap_err()
                .contains("is not an address")
        );
        for host in ["", "web test", "web\r\nX: y", "web\0"] {
            assert_eq!(
                mode(&args(&["get", "127.0.0.1:80", host]), None),
                Err(format!("{host:?} is not a host")),
                "{host:?}"
            );
        }
    }

    #[test]
    fn mode_refuses_anything_else() {
        for list in [
            &[][..],
            &["serve", "extra"],
            &["get", "127.0.0.1:80"],
            &["get", "127.0.0.1:80", "a", "/", "gzip", "extra"],
            &["post", "127.0.0.1:80", "a"],
            &["Serve"],
        ] {
            assert!(
                mode(&args(list), Some("80"))
                    .unwrap_err()
                    .starts_with("usage:"),
                "{list:?}"
            );
        }
    }

    #[test]
    fn answer_replies_200_with_the_body() {
        let mut stream = duplex(b"GET / HTTP/1.1\r\nHost: web.test\r\n\r\n");
        answer(&mut stream).unwrap();
        assert_eq!(
            String::from_utf8(stream.output).unwrap(),
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{BODY}",
                BODY.len()
            )
        );
    }

    #[test]
    fn read_head_stops_at_the_end_of_the_head() {
        let mut input = Cursor::new(b"GET / HTTP/1.1\r\n\r\nbody".to_vec());
        assert_eq!(read_head(&mut input).unwrap(), b"GET / HTTP/1.1\r\n\r\n");
        let mut rest = Vec::new();
        input.read_to_end(&mut rest).unwrap();
        assert_eq!(rest, b"body");
    }

    #[test]
    fn read_head_stops_at_the_limit_and_at_the_end_of_the_stream() {
        let long = vec![b'a'; MAX_HEAD + 10];
        assert_eq!(read_head(&mut Cursor::new(long)).unwrap().len(), MAX_HEAD);
        assert_eq!(
            read_head(&mut Cursor::new(b"GET".to_vec())).unwrap(),
            b"GET"
        );
        assert_eq!(read_head(&mut Cursor::new(Vec::new())).unwrap(), b"");
    }

    #[test]
    fn parse_reads_the_status_and_the_body() {
        assert_eq!(
            parse(b"HTTP/1.1 404 Not Found\r\nA: b\r\n\r\nno route\n").unwrap(),
            "404\nno route\n"
        );
        assert_eq!(parse(b"HTTP/1.1 200 OK\r\n\r\n").unwrap(), "200\n");
    }

    #[test]
    fn parse_refuses_what_is_not_http() {
        for response in [
            &b""[..],
            b"HTTP/1.1 200 OK\r\n",
            b"HTTP/1.0 200 OK\r\n\r\n",
            b"HTTP/1.1 2x0 OK\r\n\r\n",
            b"HTTP/1.1 20\r\n\r\n",
            b"SSH-2.0-OpenSSH\r\n\r\n",
        ] {
            assert_eq!(
                parse(response).unwrap_err().kind(),
                io::ErrorKind::InvalidData,
                "{response:?}"
            );
        }
    }

    #[test]
    fn get_reads_the_app_answer() {
        assert_eq!(
            get(app(), "web.test", "/", None).unwrap(),
            format!("200\n{BODY}")
        );
    }

    #[test]
    fn serve_goes_on_after_a_client_leaves_early() {
        let addr = app();
        drop(TcpStream::connect(addr).unwrap());
        assert_eq!(
            get(addr, "web.test", "/", None).unwrap(),
            format!("200\n{BODY}")
        );
    }

    #[test]
    fn get_sends_the_path_and_the_encoding_as_given() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let head = read_head(&mut stream).unwrap();
            stream
                .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 4\r\n\r\ngone")
                .unwrap();
            String::from_utf8(head).unwrap()
        });

        let answer = get(addr, "web.test", "/../etc/passwd", Some("gzip")).unwrap();

        assert_eq!(answer, "404\ngone");
        assert_eq!(
            server.join().unwrap(),
            "GET /../etc/passwd HTTP/1.1\r\nHost: web.test\r\nAccept-Encoding: gzip\r\nConnection: close\r\n\r\n"
        );
    }

    #[test]
    fn get_fails_when_nothing_listens() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        assert!(get(addr, "web.test", "/", None).is_err());
    }

    #[test]
    fn main_prints_the_answer_of_get() {
        let addr = app().to_string();
        let mut out = Vec::new();
        let code = main_with_args(&args(&["get", &addr, "web.test"]), None, &mut out);
        assert_eq!(code, ExitCode::SUCCESS);
        assert_eq!(String::from_utf8(out).unwrap(), format!("200\n{BODY}"));
    }

    #[test]
    fn main_reports_a_failed_get() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        drop(listener);
        let mut out = Vec::new();
        let code = main_with_args(&args(&["get", &addr, "web.test", "/x"]), None, &mut out);
        assert_eq!(code, ExitCode::FAILURE);
        let text = String::from_utf8(out).unwrap();
        assert!(
            text.starts_with(&format!("error: GET http://web.test/x through {addr}: ")),
            "{text}"
        );
    }

    #[test]
    fn the_limits_are_8_kib_of_head_and_64_kib_of_response() {
        assert_eq!(MAX_HEAD, 8192);
        assert_eq!(MAX_RESPONSE, 65_536);
    }

    #[test]
    fn main_reports_a_port_it_cannot_listen_on() {
        let taken = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = taken.local_addr().unwrap().port().to_string();
        let mut out = Vec::new();
        let code = main_with_args(&args(&["serve"]), Some(&port), &mut out);
        assert_eq!(code, ExitCode::FAILURE);
        let text = String::from_utf8(out).unwrap();
        assert!(
            text.starts_with(&format!("error: cannot listen on 127.0.0.1:{port}: ")),
            "{text}"
        );
    }

    #[test]
    fn main_reports_bad_usage() {
        let mut out = Vec::new();
        assert_eq!(main_with_args(&[], None, &mut out), ExitCode::FAILURE);
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "error: usage: rakitra-vm-app serve | rakitra-vm-app get ADDR HOST [PATH [ENCODING]]\n"
        );
    }

    #[test]
    fn main_reports_an_answer_it_cannot_print() {
        struct Broken;
        impl Write for Broken {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::Error::other("closed"))
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let addr = app().to_string();
        let code = main_with_args(&args(&["get", &addr, "web.test"]), None, &mut Broken);
        assert_eq!(code, ExitCode::FAILURE);
    }
}
