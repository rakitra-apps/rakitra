//! The app the `deploy` scenario deploys, and the client it checks the app
//! with through `rakitra-proxy`: the `rakitra-vm-app` binary.
//!
//! - `rakitra-vm-app serve [VERSION]` listens on `127.0.0.1:$PORT`, as
//!   Rakitra starts an app, and answers every request with `200` and
//!   [`BODY`], followed by a `VERSION` line when given. `serve-public` does
//!   the same on every address, for the platforms the benchmark compares with
//!   (roadmap 10.8), whose proxy sits in another container.
//!   Both also answer `GET /reach/IP:PORT` with whether they can open a TCP
//!   connection there, for the `containers` and `connections` scenarios; a
//!   `RAKITRA_CONNECT_*` name stands for the address in that variable.
//! - `rakitra-vm-app registry ADDR DIR` serves the images in `DIR` as a
//!   read-only registry: `DIR/TAG` is an OCI image layout, pulled as
//!   `ADDR/NAME:TAG` under any name.
//! - `rakitra-vm-app get ADDR HOST [PATH [ENCODING]]` sends `GET PATH` (`/`
//!   by default) with `Host: HOST` to `ADDR`, and `Accept-Encoding: ENCODING`
//!   when given, and prints the status code on the first line, then the body.
//! - `rakitra-vm-app watch ADDR HOST FROM TO -- COMMAND...` runs `COMMAND`
//!   and requests `HOST` without pause while it takes effect: every answer
//!   must be version `FROM` until version `TO` answers, and `TO` from then
//!   on (`-` is the version without a name). It ends [`WINDOW`]`.settle`
//!   after `TO` first answered.
//!
//! All are std only, so the image needs neither curl nor a toolchain.

use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs as _};
use std::path::Path;
use std::process::{Command, ExitCode, Stdio};
use std::thread;
use std::time::{Duration, Instant};

/// What the app answers to every request.
pub const BODY: &str = "hello from the deployed app\n";

/// The longest request or response head read, in bytes.
pub const MAX_HEAD: usize = 8 * 1024;

/// The longest response `get` reads, in bytes.
pub const MAX_RESPONSE: u64 = 64 * 1024;

/// How long one read, write or connect may take.
pub const IO_TIMEOUT: Duration = Duration::from_secs(5);

/// The pause between two requests of `watch`.
const PAUSE: Duration = Duration::from_millis(20);

/// How long `watch` goes on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Window {
    /// After the new version first answered.
    pub settle: Duration,
    /// In total, before it gives up.
    pub limit: Duration,
}

/// The window of the binary: `settle` outlasts the drain of the old
/// instance and its removal.
pub const WINDOW: Window = Window {
    settle: Duration::from_secs(15),
    limit: Duration::from_mins(3),
};

/// What the app of version `version` answers.
#[must_use]
pub fn body(version: Option<&str>) -> String {
    version.map_or_else(|| BODY.to_owned(), |version| format!("{BODY}{version}\n"))
}

/// What the binary was asked to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mode {
    /// Print what the sandbox around this process looks like.
    Probe {
        /// The one directory it may write, besides `/tmp`.
        data: String,
        /// A file outside the sandbox's allowance that exists.
        other: String,
    },
    /// Serve on `127.0.0.1`.
    Serve {
        /// The port.
        port: u16,
        /// The version answered, if named.
        version: Option<String>,
        /// Listen on every address instead.
        public: bool,
    },
    /// Serve the images in a directory as a read-only registry.
    Registry {
        /// Where to listen.
        addr: SocketAddr,
        /// The directory with one OCI image layout per tag.
        dir: String,
    },
    /// Request `host` while `command` switches it to another version.
    Watch {
        /// Where to connect.
        addr: SocketAddr,
        /// The `Host` header.
        host: String,
        /// The version that answers before the switch.
        from: Option<String>,
        /// The version that answers after it.
        to: Option<String>,
        /// The program that asks for the switch.
        program: String,
        /// Its arguments.
        args: Vec<String>,
    },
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
        [probe, data, other]
            if probe == "probe" && data.starts_with('/') && other.starts_with('/') =>
        {
            Ok(Mode::Probe {
                data: data.clone(),
                other: other.clone(),
            })
        }
        [serve, rest @ ..] if (serve == "serve" || serve == "serve-public") && rest.len() <= 1 => {
            let port = port.ok_or("PORT is not set")?;
            let port = port
                .parse::<u16>()
                .ok()
                .filter(|port| *port != 0)
                .ok_or_else(|| format!("PORT {port:?} is not a port"))?;
            Ok(Mode::Serve {
                port,
                version: rest.first().cloned(),
                public: serve == "serve-public",
            })
        }
        [registry, addr, dir] if registry == "registry" && dir.starts_with('/') => {
            let addr = addr
                .parse()
                .map_err(|_| format!("{addr:?} is not an address such as 127.0.0.1:5000"))?;
            Ok(Mode::Registry {
                addr,
                dir: dir.clone(),
            })
        }
        [get, addr, host, rest @ ..] if get == "get" && rest.len() <= 2 => {
            let (addr, host) = target(addr, host)?;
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
                host,
                path: path.to_owned(),
                encoding,
            })
        }
        [watch, addr, host, from, to, dashes, program, rest @ ..]
            if watch == "watch" && dashes == "--" =>
        {
            let (addr, host) = target(addr, host)?;
            let version = |name: &String| (name != "-").then(|| name.clone());
            Ok(Mode::Watch {
                addr,
                host,
                from: version(from),
                to: version(to),
                program: program.clone(),
                args: rest.to_vec(),
            })
        }
        _ => Err(USAGE.to_owned()),
    }
}

/// The usage line.
const USAGE: &str = "usage: rakitra-vm-app serve [VERSION] | get ADDR HOST [PATH [ENCODING]] \
                     | watch ADDR HOST FROM TO -- COMMAND... | registry ADDR DIR | probe DATA_DIR OTHER_FILE";

/// Whether `text` fits in a request line or a header.
fn plain(text: &str) -> bool {
    !text.bytes().any(|b| b.is_ascii_control() || b == b' ')
}

/// The address and `Host` to request.
fn target(addr: &str, host: &str) -> Result<(SocketAddr, String), String> {
    let addr = addr
        .parse()
        .map_err(|_| format!("{addr:?} is not an address such as 127.0.0.1:8080"))?;
    if host.is_empty() || !plain(host) {
        return Err(format!("{host:?} is not a host"));
    }
    Ok((addr, host.to_owned()))
}

/// Runs `command` and calls `ask` without pause while it takes effect.
/// Every answer must be `from` until `to` comes, and `to` from then on.
/// Returns how many requests were made, `window.settle` after the first
/// `to` and once the command has ended.
///
/// # Errors
///
/// The first other answer; a command that cannot run or fails; or
/// `window.limit` passing first.
pub fn watch(
    ask: &mut dyn FnMut() -> io::Result<String>,
    from: &str,
    to: &str,
    window: Window,
    command: &mut Command,
) -> Result<u64, String> {
    let cannot_run = |error: io::Error| format!("cannot run the command: {error}");
    let mut child = command.stdout(Stdio::null()).spawn().map_err(cannot_run)?;
    let started = Instant::now();
    let mut switched: Option<Instant> = None;
    let mut requests = 0u64;
    let outcome = loop {
        requests = requests.saturating_add(1);
        let answer = ask().unwrap_or_else(|error| format!("no answer: {error}"));
        if answer == to {
            switched.get_or_insert_with(Instant::now);
        } else if answer != from || switched.is_some() {
            break Err(format!("request {requests} answered {answer:?}"));
        }
        let ended = match child.try_wait() {
            Ok(ended) => ended,
            Err(error) => break Err(cannot_run(error)),
        };
        if let Some(status) = ended
            && !status.success()
        {
            break Err(format!("the command failed: {status}"));
        }
        if ended.is_some() && switched.is_some_and(|at| at.elapsed() >= window.settle) {
            break Ok(requests);
        }
        if started.elapsed() >= window.limit {
            break Err(format!("the switch did not finish in {:?}", window.limit));
        }
        thread::sleep(PAUSE);
    };
    // Nothing is left behind when the watch gives up early.
    let _ = child.kill();
    let _ = child.wait();
    outcome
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

/// The first byte of a TLS connection: a handshake record.
const TLS_HANDSHAKE: u8 = 0x16;

/// The `Content-Length` of a request head, or zero.
fn content_length(head: &[u8]) -> u64 {
    String::from_utf8_lossy(head)
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, value)| value.trim().parse().ok())
        .unwrap_or(0)
}

/// The request target of a request head, or an empty string.
fn request_target(head: &[u8]) -> String {
    String::from_utf8_lossy(head)
        .split_whitespace()
        .nth(1)
        .unwrap_or_default()
        .to_owned()
}

/// Reads one request from `stream`, its body included: closing with it
/// unread would reset the connection. Returns the method and target.
fn request(stream: &mut impl Read) -> io::Result<(bool, String)> {
    let head = read_head(stream)?;
    io::copy(
        &mut Read::by_ref(stream).take(content_length(&head)),
        &mut io::sink(),
    )?;
    Ok((head.starts_with(b"HEAD "), request_target(&head)))
}

/// Writes a `200` answer with `body`.
fn respond(stream: &mut impl Write, body: &str) -> io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )?;
    stream.flush()
}

/// Answers one request on `stream` with `200` and `body`.
///
/// # Errors
///
/// When the request cannot be read or the answer written.
pub fn answer(stream: &mut (impl Read + Write), body: &str) -> io::Result<()> {
    request(stream)?;
    respond(stream, body)
}

/// What `GET /reach/HOST:PORT` answers; `None` for any other target.
fn reach(target: &str) -> Option<String> {
    let target = target.strip_prefix("/reach/")?;
    // A connection is named by the variable Rakitra sets for it.
    let target = if target.starts_with("RAKITRA_CONNECT_") {
        std::env::var(target).unwrap_or_default()
    } else {
        target.to_owned()
    };
    // A name, such as a service of a stack, is resolved first.
    let addr = target.to_socket_addrs().ok()?.next()?;
    let open = TcpStream::connect_timeout(&addr, IO_TIMEOUT).is_ok();
    Some(format!("{}\n", if open { "open" } else { "closed" }))
}

/// Answers every connection to `listener`, one at a time, for ever. A
/// connection that fails is dropped; the next one is served. With
/// `reaches`, `GET /reach/IP:PORT` is answered too.
pub fn serve(listener: &TcpListener, body: &str, reaches: bool) -> ! {
    loop {
        if let Ok((mut stream, _)) = listener.accept() {
            // A client that stalls or goes away only loses its own answer.
            let _ = stream
                .set_read_timeout(Some(IO_TIMEOUT))
                .and_then(|()| stream.set_write_timeout(Some(IO_TIMEOUT)))
                .and_then(|()| request(&mut stream))
                .and_then(|(_, wanted)| {
                    let other = reaches.then(|| reach(&wanted)).flatten();
                    respond(&mut stream, other.as_deref().unwrap_or(body))
                });
        }
    }
}

/// The media type of the manifests in an OCI image layout.
const MANIFEST_TYPE: &str = "application/vnd.oci.image.manifest.v1+json";

/// Whether `text` is the tag of an image layout: a plain file name.
fn is_tag(text: &str) -> bool {
    !text.is_empty()
        && !text.starts_with('.')
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

/// The hex part of a `sha256:` digest.
fn digest_hex(text: &str) -> Option<&str> {
    let hex = text.strip_prefix("sha256:")?;
    (hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit())).then_some(hex)
}

/// The digest of the manifest of the image layout in `layout`.
fn manifest_digest(layout: &Path) -> Option<String> {
    let index: String = std::fs::read_to_string(layout.join("index.json"))
        .ok()?
        .split_whitespace()
        .collect();
    let digest = index.split_once("\"digest\":\"")?.1.split_once('"')?.0;
    digest_hex(digest).map(|_| digest.to_owned())
}

/// The blob `digest` of any image layout in `dir`.
fn blob(dir: &Path, digest: &str) -> Option<Vec<u8>> {
    let hex = digest_hex(digest)?;
    std::fs::read_dir(dir).ok()?.find_map(|entry| {
        let path = entry.ok()?.path().join("blobs/sha256").join(hex);
        std::fs::read(path).ok()
    })
}

/// What the registry has at `target`: content type, digest and content.
/// `None` is `404`.
#[must_use]
pub fn registry_object(dir: &Path, target: &str) -> Option<(&'static str, String, Vec<u8>)> {
    let rest = target.strip_prefix("/v2/")?;
    if rest.is_empty() {
        return Some(("application/json", String::new(), b"{}".to_vec()));
    }
    if let Some((_, reference)) = rest.rsplit_once("/manifests/") {
        let digest = if is_tag(reference) {
            manifest_digest(&dir.join(reference))?
        } else {
            reference.to_owned()
        };
        let content = blob(dir, &digest)?;
        return Some((MANIFEST_TYPE, digest, content));
    }
    let (_, digest) = rest.rsplit_once("/blobs/")?;
    let content = blob(dir, digest)?;
    Some(("application/octet-stream", digest.to_owned(), content))
}

/// Answers one request of a registry client from the layouts in `dir`.
///
/// # Errors
///
/// When the request cannot be read or the answer written.
pub fn registry_answer(stream: &mut (impl Read + Write), dir: &Path) -> io::Result<()> {
    let mut first = [0u8; 1];
    let read = stream.read(&mut first)?;
    let first = first.get(..read).unwrap_or_default();
    // Docker tries TLS first, even on the loopback, and goes on in plain HTTP
    // only when the answer to it is HTTP.
    if first == [TLS_HANDSHAKE] {
        // The rest of the greeting: closing with it unread would reset.
        let mut hello = [0u8; MAX_HEAD];
        let _ = stream.read(&mut hello)?;
        stream.write_all(
            b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        )?;
        return stream.flush();
    }
    let (head_only, target) = request(&mut Read::chain(first, Read::by_ref(stream)))?;
    let Some((kind, digest, content)) = registry_object(dir, &target) else {
        stream.write_all(
            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        )?;
        return stream.flush();
    };
    let digest = if digest.is_empty() {
        String::new()
    } else {
        format!("Docker-Content-Digest: {digest}\r\n")
    };
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\n{digest}Content-Length: {}\r\nConnection: close\r\n\r\n",
        content.len()
    )?;
    if !head_only {
        stream.write_all(&content)?;
    }
    stream.flush()
}

/// Serves the layouts in `dir` for ever, one thread per connection: a
/// client that pulls layers holds several at once.
fn serve_registry(listener: &TcpListener, dir: &str) -> ! {
    loop {
        if let Ok((mut stream, _)) = listener.accept() {
            let dir = dir.to_owned();
            thread::spawn(move || {
                let _ = stream
                    .set_read_timeout(Some(IO_TIMEOUT))
                    .and_then(|()| stream.set_write_timeout(Some(IO_TIMEOUT)))
                    .and_then(|()| registry_answer(&mut stream, Path::new(&dir)));
            });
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

/// The value of `key` in the text of `/proc/self/status`, trimmed.
#[must_use]
pub fn status_field<'a>(status: &'a str, key: &str) -> Option<&'a str> {
    status
        .lines()
        .find_map(|line| line.strip_prefix(key)?.strip_prefix(':'))
        .map(str::trim)
}

/// Whether `path` can be created and written, and removes it again.
fn writable(path: &str) -> bool {
    let made = std::fs::write(path, b"probe").is_ok();
    let _ = std::fs::remove_file(path);
    made
}

/// What the sandbox around this process allows, one `key=value` per line
/// (the `isolation` scenario checks them, on every init system):
/// the real uid, `no_new_privs`, the effective capabilities, the seccomp
/// mode, the cgroup, and whether it can write the root, `/etc`, `/tmp`,
/// `data` and read `other`.
#[must_use]
pub fn probe(data: &str, other: &str) -> String {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let field = |key| status_field(&status, key).unwrap_or("?").to_owned();
    let uid = field("Uid")
        .split_whitespace()
        .next()
        .unwrap_or("?")
        .to_owned();
    let cgroup = std::fs::read_to_string("/proc/self/cgroup")
        .unwrap_or_default()
        .lines()
        .next_back()
        .unwrap_or("?")
        .to_owned();
    let yes = |value: bool| if value { "yes" } else { "no" };
    format!(
        "uid={uid}\nno_new_privs={}\ncap_eff={}\nseccomp={}\ncgroup={cgroup}\n\
         write_root={}\nwrite_etc={}\nwrite_tmp={}\nwrite_data={}\nread_other={}\n",
        field("NoNewPrivs"),
        field("CapEff"),
        field("Seccomp"),
        yes(writable("/rakitra-probe")),
        yes(writable("/etc/rakitra-probe")),
        yes(writable("/tmp/rakitra-probe")),
        yes(writable(&format!("{data}/rakitra-probe"))),
        yes(std::fs::read(other).is_ok()),
    )
}

/// The whole program: `args` without the program name, `port` from
/// `$PORT`; `get` and `watch` print to `out`.
pub fn main_with_args(args: &[String], port: Option<&str>, out: &mut dyn Write) -> ExitCode {
    let mut print = |text: &str| {
        out.write_all(text.as_bytes())
            .map_err(|error| format!("cannot print the answer: {error}"))
    };
    let result = match mode(args, port) {
        Ok(Mode::Serve {
            port,
            version,
            public,
        }) => {
            let host = if public { "0.0.0.0" } else { "127.0.0.1" };
            match TcpListener::bind((host, port)) {
                Ok(listener) => {
                    // What the scenario looks for in the app's logs.
                    let _ = writeln!(io::stderr(), "listening on {host}:{port}");
                    serve(&listener, &body(version.as_deref()), true)
                }
                Err(error) => Err(format!("cannot listen on {host}:{port}: {error}")),
            }
        }
        Ok(Mode::Registry { addr, dir }) => match TcpListener::bind(addr) {
            Ok(listener) => serve_registry(&listener, &dir),
            Err(error) => Err(format!("cannot listen on {addr}: {error}")),
        },
        Ok(Mode::Get {
            addr,
            host,
            path,
            encoding,
        }) => get(addr, &host, &path, encoding.as_deref())
            .map_err(|error| format!("GET http://{host}{path} through {addr}: {error}"))
            .and_then(|text| print(&text)),
        Ok(Mode::Watch {
            addr,
            host,
            from,
            to,
            program,
            args,
        }) => {
            let ok = |version: Option<String>| format!("200\n{}", body(version.as_deref()));
            watch(
                &mut || get(addr, &host, "/", None),
                &ok(from),
                &ok(to),
                WINDOW,
                Command::new(program).args(args),
            )
            .and_then(|requests| print(&format!("{requests} requests, none failed\n")))
        }
        Ok(Mode::Probe { data, other }) => print(&probe(&data, &other)),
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
        thread::spawn(move || serve(&listener, BODY, true));
        addr
    }

    #[test]
    fn only_serve_public_listens_on_every_address() {
        let public = |word| match mode(&args(&[word]), Some("80")) {
            Ok(Mode::Serve { public, .. }) => public,
            other => panic!("{other:?}"),
        };

        assert!(public("serve-public"));
        assert!(!public("serve"));
    }

    #[test]
    fn mode_reads_serve_with_its_port() {
        assert_eq!(
            mode(&args(&["serve"]), Some("8080")),
            Ok(serve_at(8080, None))
        );
        assert_eq!(mode(&args(&["serve"]), Some("1")), Ok(serve_at(1, None)));
        assert_eq!(
            mode(&args(&["serve"]), Some("65535")),
            Ok(serve_at(65535, None))
        );
        assert_eq!(
            mode(&args(&["serve", "v2"]), Some("80")),
            Ok(serve_at(80, Some("v2")))
        );
    }

    fn serve_at(port: u16, version: Option<&str>) -> Mode {
        Mode::Serve {
            port,
            version: version.map(str::to_owned),
            public: false,
        }
    }

    #[test]
    fn mode_reads_watch_with_its_versions_and_command() {
        let list = [
            "watch",
            "127.0.0.1:8080",
            "web.test",
            "-",
            "v2",
            "--",
            "rakitra",
            "deploy",
        ];
        assert_eq!(
            mode(&args(&list), None),
            Ok(Mode::Watch {
                addr: "127.0.0.1:8080".parse().unwrap(),
                host: "web.test".to_owned(),
                from: None,
                to: Some("v2".to_owned()),
                program: "rakitra".to_owned(),
                args: args(&["deploy"]),
            })
        );
    }

    #[test]
    fn mode_refuses_a_watch_without_a_command_or_target() {
        for list in [
            &["watch", "127.0.0.1:80", "a", "-", "v2", "--"][..],
            &["watch", "127.0.0.1:80", "a", "-", "v2", "true", "x"],
        ] {
            assert_eq!(mode(&args(list), None), Err(USAGE.to_owned()), "{list:?}");
        }
        assert_eq!(
            mode(
                &args(&["watch", "127.0.0.1:80", "a b", "-", "-", "--", "true"]),
                None
            ),
            Err("\"a b\" is not a host".to_owned())
        );
    }

    #[test]
    fn body_names_the_version_on_its_own_line() {
        assert_eq!(body(None), BODY);
        assert_eq!(body(Some("v2")), format!("{BODY}v2\n"));
    }

    const NOW: Window = Window {
        settle: Duration::ZERO,
        limit: Duration::from_secs(30),
    };

    /// Watches a switch whose requests get `answers`, the last one for ever.
    fn watched(answers: &[&str], window: Window, program: &str) -> Result<u64, String> {
        let mut asked = 0;
        let mut ask = || {
            let answer = answers.get(asked).or(answers.last()).unwrap();
            asked = asked.saturating_add(1);
            if *answer == "lost" {
                return Err(io::Error::other("reset"));
            }
            Ok((*answer).to_owned())
        };
        watch(&mut ask, "old", "new", window, &mut Command::new(program))
    }

    #[test]
    fn watch_counts_the_requests_of_a_switch() {
        // The command may still run after the first requests.
        let window = Window {
            settle: Duration::from_millis(200),
            ..NOW
        };
        let started = Instant::now();
        let requests = watched(&["old", "old", "new"], window, "true").unwrap();
        assert!(requests > 3, "{requests}");
        assert!(started.elapsed() >= window.settle);
    }

    #[test]
    fn watch_fails_on_the_first_other_answer() {
        for (answers, failed) in [
            (&["old", "502\n"][..], "request 2 answered \"502\\n\""),
            (&["lost"], "request 1 answered \"no answer: reset\""),
            (&["new", "old"], "request 2 answered \"old\""),
        ] {
            let window = Window {
                settle: Duration::from_secs(30),
                ..NOW
            };
            assert_eq!(
                watched(answers, window, "true"),
                Err(failed.to_owned()),
                "{answers:?}"
            );
        }
    }

    #[test]
    fn watch_fails_with_a_command_that_fails_or_cannot_run() {
        let failed = watched(&["old"], NOW, "false").unwrap_err();
        assert!(failed.starts_with("the command failed: "), "{failed}");
        let missing = watched(&["old"], NOW, "/nonexistent/command").unwrap_err();
        assert!(missing.starts_with("cannot run the command: "), "{missing}");
    }

    #[test]
    fn watch_gives_up_when_the_new_version_never_answers() {
        let window = Window {
            limit: Duration::from_millis(50),
            ..NOW
        };
        assert_eq!(
            watched(&["old"], window, "true"),
            Err("the switch did not finish in 50ms".to_owned())
        );
    }

    #[test]
    fn the_window_outlasts_the_drain() {
        assert!(WINDOW.settle > Duration::from_secs(10));
        assert!(WINDOW.limit > WINDOW.settle);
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
    fn mode_reads_probe_with_absolute_paths() {
        assert_eq!(
            mode(&args(&["probe", "/data", "/other"]), None),
            Ok(Mode::Probe {
                data: "/data".to_owned(),
                other: "/other".to_owned()
            })
        );
        for list in [
            &["probe"][..],
            &["probe", "/data"],
            &["probe", "data", "/other"],
            &["probe", "/data", "other"],
            &["probe", "/data", "/other", "/x"],
        ] {
            assert!(
                mode(&args(list), None).unwrap_err().starts_with("usage:"),
                "{list:?}"
            );
        }
    }

    #[test]
    fn status_field_finds_a_key_and_not_a_longer_one() {
        let status = "Name:\tx\nUid:\t1000\t1000\t1000\t1000\nNoNewPrivs:\t1\nSeccomp:\t2\nSeccomp_filters:\t1\n";
        assert_eq!(status_field(status, "Uid"), Some("1000\t1000\t1000\t1000"));
        assert_eq!(status_field(status, "Seccomp"), Some("2"));
        assert_eq!(status_field(status, "NoNewPrivs"), Some("1"));
        assert_eq!(status_field(status, "Missing"), None);
    }

    #[test]
    fn probe_reports_every_fact_once() {
        let dir = tempfile::tempdir().unwrap();
        let other = dir.path().join("other");
        std::fs::write(&other, "x").unwrap();
        let text = probe(dir.path().to_str().unwrap(), other.to_str().unwrap());
        for key in [
            "uid",
            "no_new_privs",
            "cap_eff",
            "seccomp",
            "cgroup",
            "write_root",
            "write_etc",
            "write_tmp",
            "write_data",
            "read_other",
        ] {
            assert_eq!(
                text.lines()
                    .filter(|line| line.starts_with(&format!("{key}=")))
                    .count(),
                1,
                "{key}"
            );
        }
        assert!(text.contains("write_data=yes\n"));
        assert!(text.contains("write_tmp=yes\n"));
        assert!(text.contains("read_other=yes\n"));
        assert!(probe("/nonexistent-dir", "/nonexistent-file").contains("write_data=no\n"));
    }

    #[test]
    fn mode_refuses_anything_else() {
        for list in [
            &[][..],
            &["serve", "v2", "extra"],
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
        answer(&mut stream, BODY).unwrap();
        assert_eq!(
            String::from_utf8(stream.output).unwrap(),
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{BODY}",
                BODY.len()
            )
        );
    }

    #[test]
    fn the_body_of_a_request_is_read_before_it_is_answered() {
        struct Both(io::Cursor<Vec<u8>>, Vec<u8>);
        impl Read for Both {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                self.0.read(buf)
            }
        }
        impl Write for Both {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.1.write(buf)
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        for (head, left) in [
            ("PUT / HTTP/1.1\r\ncontent-LENGTH: 4\r\n\r\n", 2),
            ("PUT / HTTP/1.1\r\nContent-Length: nope\r\n\r\n", 6),
            ("GET / HTTP/1.1\r\n\r\n", 6),
        ] {
            let request = format!("{head}abcdef").into_bytes();
            let mut stream = Both(io::Cursor::new(request), Vec::new());
            answer(&mut stream, "x").unwrap();
            assert_eq!(
                u64::try_from(stream.0.get_ref().len()).unwrap() - stream.0.position(),
                left,
                "{head}"
            );
            assert!(stream.1.starts_with(b"HTTP/1.1 200"));
        }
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
        assert_eq!(String::from_utf8(out).unwrap(), format!("error: {USAGE}\n"));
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

    /// An image layout with one tag, as `podman save --format oci-dir`
    /// writes it, cut to what the registry reads.
    fn layout() -> (rakitra_testkit::PrivateDir, String) {
        let dir = rakitra_testkit::private_dir().unwrap();
        let digest = format!("sha256:{}", "a".repeat(64));
        let blobs = dir.path().join("v1/blobs/sha256");
        std::fs::create_dir_all(&blobs).unwrap();
        std::fs::write(blobs.join("a".repeat(64)), "{\"layers\":[]}").unwrap();
        std::fs::write(
            dir.path().join("v1/index.json"),
            format!("{{\"manifests\": [{{\"digest\": \"{digest}\"}}]}}"),
        )
        .unwrap();
        (dir, digest)
    }

    #[test]
    fn the_registry_serves_a_manifest_by_tag_and_by_digest() {
        let (dir, digest) = layout();
        for target in [
            "/v2/app/manifests/v1".to_owned(),
            format!("/v2/app/manifests/{digest}"),
            format!("/v2/app/blobs/{digest}"),
        ] {
            let (_, found, content) = registry_object(dir.path(), &target).unwrap();
            assert_eq!(found, digest, "{target}");
            assert_eq!(content, b"{\"layers\":[]}", "{target}");
        }
        assert!(registry_object(dir.path(), "/v2/").is_some());
    }

    #[test]
    fn the_registry_has_nothing_else() {
        let (dir, _) = layout();
        for target in [
            "/",
            "/v2/app/manifests/v2",
            "/v2/app/manifests/..",
            "/v2/app/blobs/sha256:../../v1/index.json",
            "/v2/app/blobs/sha256:00",
            "/v2/app/tags/list",
        ] {
            assert!(registry_object(dir.path(), target).is_none(), "{target}");
        }
    }

    #[test]
    fn a_missing_manifest_is_answered_404_and_head_has_no_body() {
        let (dir, digest) = layout();
        let ask = |request: String| {
            let mut stream = duplex(request.as_bytes());
            registry_answer(&mut stream, dir.path()).unwrap();
            String::from_utf8(stream.output).unwrap()
        };
        let head = ask(format!("HEAD /v2/app/blobs/{digest} HTTP/1.1\r\n\r\n"));
        assert!(head.ends_with("\r\n\r\n"), "{head}");
        assert!(ask("GET /v2/no HTTP/1.1\r\n\r\n".to_owned()).starts_with("HTTP/1.1 404"));
    }

    #[test]
    fn a_tls_greeting_is_answered_in_plain_http() {
        let (dir, _) = layout();
        for greeting in [&[TLS_HANDSHAKE, 3, 1, 0, 0][..], &[TLS_HANDSHAKE]] {
            let mut stream = duplex(greeting);
            registry_answer(&mut stream, dir.path()).unwrap();
            let answer = String::from_utf8(stream.output).unwrap();
            assert!(answer.starts_with("HTTP/1.1 400"), "{answer}");
        }
    }

    #[test]
    fn only_a_public_server_says_what_it_can_reach() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let open = listener.local_addr().unwrap();
        assert_eq!(reach(&format!("/reach/{open}")).unwrap(), "open\n");
        assert_eq!(reach("/reach/127.0.0.1:1").unwrap(), "closed\n");
        assert_eq!(reach("/"), None);
        assert_eq!(reach("/reach/nowhere"), None);
    }

    fn run_main(list: &[&str], port: Option<&str>) -> (ExitCode, String) {
        let mut out = Vec::new();
        let code = main_with_args(&args(list), port, &mut out);
        (code, String::from_utf8(out).unwrap())
    }

    #[test]
    fn main_runs_a_probe_and_a_watch() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().to_str().unwrap();
        let (code, text) = run_main(&["probe", data, "/nonexistent"], None);
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(text.contains("write_data=yes\n"), "{text}");

        let addr = app().to_string();
        for version in ["-", "v2"] {
            let list = ["watch", &addr, "web.test", version, version, "--", "false"];
            let (code, text) = run_main(&list, None);
            assert_eq!(code, ExitCode::FAILURE);
            assert!(text.starts_with("error: "), "{text}");
        }
    }

    #[test]
    fn main_reports_addresses_it_cannot_serve_on() {
        let taken = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = taken.local_addr().unwrap();
        let port = addr.port().to_string();
        let (code, text) = run_main(&["serve-public"], Some(&port));
        assert_eq!(code, ExitCode::FAILURE);
        assert!(text.contains("cannot listen on 0.0.0.0:"), "{text}");
        let (code, text) = run_main(&["registry", &addr.to_string(), "/layouts"], None);
        assert_eq!(code, ExitCode::FAILURE);
        assert!(text.contains("cannot listen on "), "{text}");
    }

    #[test]
    fn mode_refuses_a_registry_without_an_address_and_an_absolute_dir() {
        assert!(
            mode(&args(&["registry", "here", "/layouts"]), None)
                .unwrap_err()
                .contains("is not an address")
        );
        assert_eq!(
            mode(&args(&["registry", "127.0.0.1:5000", "layouts"]), None),
            Err(USAGE.to_owned())
        );
    }

    #[test]
    fn the_registry_answers_each_client_on_its_own_thread() {
        let (dir, digest) = layout();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let path = dir.path().to_str().unwrap().to_owned();
        thread::spawn(move || serve_registry(&listener, &path));

        assert_eq!(get(addr, "registry", "/v2/", None).unwrap(), "200\n{}");
        let blob = get(addr, "registry", &format!("/v2/app/blobs/{digest}"), None).unwrap();
        assert_eq!(blob, "200\n{\"layers\":[]}");
    }

    #[test]
    fn a_layout_that_names_no_digest_has_no_manifest() {
        let (dir, _) = layout();
        for index in ["{}", "{\"digest\":\"sha256:1\"}", "{\"digest\":\""] {
            std::fs::write(dir.path().join("v1/index.json"), index).unwrap();
            assert!(registry_object(dir.path(), "/v2/app/manifests/v1").is_none());
        }
        let digest = format!("sha256:{}", "g".repeat(64));
        assert!(registry_object(dir.path(), &format!("/v2/app/blobs/{digest}")).is_none());
        assert!(registry_object(dir.path(), "/v2/app/manifests/.hidden").is_none());
    }

    #[test]
    fn a_connection_that_is_not_set_reaches_nothing() {
        assert_eq!(reach("/reach/RAKITRA_CONNECT_NEVER_SET"), None);
    }
}
