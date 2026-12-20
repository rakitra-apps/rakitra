//! The entry point of the fuzz target `proxy_request`, also used by the
//! smuggling tests below. Compiled only for tests and with the `fuzzing`
//! feature, which no release build has (see lib.rs).

use std::io;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt, duplex, split};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

use crate::conn::{Limits, connection};
use crate::forward::Forwarder;
use crate::site::Lookup;
pub use crate::strict::Received;
use crate::strict::read;
use crate::table::Routes;

/// The place in a release that the target after a route's prefix names, as
/// the proxy would open it, or `None` when it names none (the fuzz target
/// `proxy_site_path`).
#[must_use]
pub fn site_place(rest: &str) -> Option<String> {
    Lookup::read(rest).map(|lookup| lookup.target())
}

/// How long the fuzzer waits for a visitor who has nothing left to send.
const QUIET: Duration = Duration::from_millis(5);

/// What passed for one visitor's connection.
#[derive(Debug)]
pub struct Exchange {
    /// Every byte the visitor got.
    pub answer: Vec<u8>,
    /// What the app got, for each connection it accepted: the requests, or
    /// why one of them is not a request the proxy may send.
    pub connections: Vec<Result<Vec<Received>, String>>,
}

/// Sends `input` on one visitor's connection, served exactly like one on
/// port 80, and has an app on `listener` answer what the proxy forwards.
/// `example.com` is routed to the app whole, and below `/cut` without that
/// prefix. At most `window` bytes are on their way at once, so a small one
/// hands the input to the proxy in pieces.
///
/// Only the limits differ from production: a visitor with nothing left to
/// send is dropped after milliseconds.
///
/// # Errors
///
/// When the listener fails or its port is not one for apps.
pub async fn exchange(listener: TcpListener, window: usize, input: &[u8]) -> io::Result<Exchange> {
    let limits = Limits {
        header: QUIET,
        idle: QUIET,
        upload: QUIET,
        ..Limits::STANDARD
    };
    exchange_within(limits, listener, window, input).await
}

async fn exchange_within(
    limits: Limits,
    listener: TcpListener,
    window: usize,
    input: &[u8],
) -> io::Result<Exchange> {
    let port = listener.local_addr()?.port();
    let route = |id: u8, prefix: &str| {
        serde_json::json!({
            "app_id": format!("01890a5d-ac96-774b-bcce-b302099a000{id}"),
            "host": "example.com",
            "path_prefix": prefix,
            "strip_prefix": prefix != "/",
            "upstreams": [{ "loopback": port }],
        })
    };
    let table = serde_json::json!({
        "revision": 1,
        "routes": [route(1, "/"), route(2, "/cut")],
    });
    let table = serde_json::from_str(&table.to_string())?;
    let routes = Arc::new(Routes::new(Some(table)));
    let forwarder = Arc::new(Forwarder::new(routes, None, limits));
    // Kept until the end: a dropped sender would start a shutdown.
    let (_stop, stopping) = watch::channel(false);
    let (visitor, server) = duplex(window);
    let (mut reader, mut writer) = split(visitor);
    let visit = async move {
        // The visitor's side stays open after its last byte, as a closed
        // one would cancel the request. The proxy may close before it has
        // read everything, which ends the writing.
        let writing = async { drop(writer.write_all(input).await) };
        let mut answer = Vec::new();
        let reading = async { drop(reader.read_to_end(&mut answer).await) };
        let peer = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let serving = connection(server, peer, forwarder, limits, stopping);
        tokio::join!(writing, reading, serving);
        answer
    };
    tokio::pin!(visit);
    let mut apps = Vec::new();
    let answer = loop {
        tokio::select! {
            biased;
            accepted = listener.accept() => apps.push(tokio::spawn(app(accepted?.0))),
            answer = &mut visit => break answer,
        }
    };
    // With the visitor gone the proxy's connections to the app close.
    let mut connections = Vec::with_capacity(apps.len());
    for app in apps {
        connections.push(app.await?);
    }
    Ok(Exchange {
        answer,
        connections,
    })
}

/// Answers every request on one connection to the app until the proxy
/// closes it, or until one is not a request the proxy may send.
async fn app(mut stream: TcpStream) -> Result<Vec<Received>, String> {
    let mut requests = Vec::new();
    let mut unread = Vec::new();
    loop {
        while let Some((request, rest)) = read(&unread)? {
            unread = rest.to_vec();
            requests.push(request);
            // A proxy that closed is seen by the next read.
            let _ = stream.write_all(b"HTTP/1.1 204 No Content\r\n\r\n").await;
        }
        if stream.read_buf(&mut unread).await.unwrap_or(0) == 0 {
            break;
        }
    }
    // A request may break off in its body, with the visitor's, but the
    // proxy sends a head whole.
    if unread.is_empty() || unread.windows(4).any(|end| end == b"\r\n\r\n") {
        Ok(requests)
    } else {
        Err(format!("stray bytes after {requests:?}: {unread:?}"))
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use crate::forward::tests::{app_listener, soon};

    /// Sent after every hostile request: two parsers that disagree on where
    /// that one ends disagree on this one too.
    const NEXT: &str = "GET /next HTTP/1.1\r\nHost: example.com\r\nConnection: close\r\n\r\n";
    const GOT_NEXT: &str = "GET /next ";
    const CHUNKED: &str = "Transfer-Encoding: chunked";

    #[test]
    fn a_site_place_is_the_file_asked_for() {
        assert_eq!(site_place("/a/b.css?x=1").as_deref(), Some("a/b.css"));
        assert_eq!(site_place("/a/").as_deref(), Some("a/index.html"));
        assert_eq!(site_place("/../x"), None);
    }

    /// The statuses in an answer.
    fn statuses(answer: &[u8]) -> Vec<String> {
        String::from_utf8_lossy(answer)
            .split("HTTP/1.")
            .skip(1)
            .map(|answer| answer.get(2..5).unwrap().to_owned())
            .collect()
    }

    /// The requests the app got, as `METHOD target body`.
    fn requests(connections: Vec<Result<Vec<Received>, String>>) -> Vec<String> {
        connections
            .into_iter()
            .flat_map(Result::unwrap)
            .map(|request| {
                let line = request.line.strip_suffix(" HTTP/1.1").unwrap();
                format!("{line} {}", String::from_utf8(request.body).unwrap())
            })
            .collect()
    }

    /// What the visitor and the app get for `raw` then [`NEXT`], which must
    /// not depend on whether it arrives whole or byte by byte.
    async fn passed(raw: &str) -> (Vec<String>, Vec<String>) {
        let input = format!("{raw}{NEXT}");
        let mut results = Vec::new();
        for window in [64 * 1024, 1] {
            let (listener, _) = app_listener().await;
            let work = exchange_within(Limits::STANDARD, listener, window, input.as_bytes());
            let exchange = soon(work).await.unwrap();
            results.push((statuses(&exchange.answer), requests(exchange.connections)));
        }
        let pieces = results.pop().unwrap();
        assert_eq!(results.pop().unwrap(), pieces, "{raw:?}");
        pieces
    }

    /// `raw` is answered 400, closes the connection, and is never whole at
    /// the app; neither is what follows it.
    async fn refused(raw: &str) {
        let (statuses, requests) = passed(raw).await;
        assert_eq!(statuses, ["400"], "{raw:?}");
        assert!(requests.is_empty(), "{raw:?}: {requests:?}");
    }

    /// The app gets exactly `request` for `raw`, then the next request.
    async fn forwarded(raw: &str, request: &str) {
        let (statuses, requests) = passed(raw).await;
        assert_eq!(statuses, ["204", "204"], "{raw:?}");
        assert_eq!(requests, [request, GOT_NEXT], "{raw:?}");
    }

    fn post(headers: &str, body: &str) -> String {
        format!("POST /a HTTP/1.1\r\nHost: example.com\r\n{headers}\r\n\r\n{body}")
    }

    #[tokio::test]
    async fn a_disguised_transfer_encoding_is_refused() {
        for headers in [
            "Transfer-Encoding : chunked",
            " Transfer-Encoding: chunked",
            "Transfer-Encoding: \x0bchunked",
            "Transfer-Encoding: xchunked",
            "Transfer-Encoding: identity",
            "Transfer-Encoding: chunked, identity",
            "Transfer-Encoding: ,chunked",
            "Transfer-Encoding: \"chunked\"",
            "Transfer-Encoding: chunked\0",
            "Transfer-Encoding:\r\n chunked",
            "X: x\r\n Transfer-Encoding: chunked",
            "X: x\rTransfer-Encoding: chunked",
        ] {
            refused(&post(headers, "0\r\n\r\n")).await;
            refused(&post(
                &format!("Content-Length: 5\r\n{headers}"),
                "0\r\n\r\n",
            ))
            .await;
        }
        refused(&format!(
            "POST /a HTTP/1.0\r\nHost: example.com\r\nConnection: keep-alive\r\n{CHUNKED}\r\n\r\n0\r\n\r\n"
        ))
        .await;
    }

    #[tokio::test]
    async fn a_content_length_parsers_disagree_on_is_refused() {
        for headers in [
            "Content-Length: 5\r\nContent-Length: 0",
            "Content-Length: 5, 5",
            "Content-Length: +5",
            "Content-Length: -5",
            "Content-Length: 0x5",
            "Content-Length: ",
            "Content-Length: 5 0",
            // 2^64 + 5.
            "Content-Length: 18446744073709551621",
            "Connection: Content-Length\r\nContent-Length: 5",
        ] {
            refused(&post(headers, "hello")).await;
        }
    }

    #[tokio::test]
    async fn a_chunk_parsers_disagree_on_is_refused() {
        for body in [
            "1;\nx\r\n0\r\n\r\n",
            "1;\rx\r\n0\r\n\r\n",
            "1\nx\r\n0\r\n\r\n",
            "1\r\nx\n0\r\n\r\n",
            "1\r\nxyz\r\n0\r\n\r\n",
            "0x1\r\nx\r\n0\r\n\r\n",
            "+1\r\nx\r\n0\r\n\r\n",
            "-1\r\nx\r\n0\r\n\r\n",
            " 1\r\nx\r\n0\r\n\r\n",
            "\r\nx\r\n0\r\n\r\n",
            // 2^64 + 1.
            "10000000000000001\r\nx\r\n0\r\n\r\n",
            "0\r\n\n",
        ] {
            refused(&post(CHUNKED, body)).await;
        }
    }

    #[tokio::test]
    async fn a_request_line_parsers_disagree_on_is_refused() {
        for line in [
            "GET /a",
            "GET /a HTTP/1.2",
            "GET /a b HTTP/1.1",
            "GET  /a HTTP/1.1",
            "GET\t/a HTTP/1.1",
            "GET /a\rb HTTP/1.1",
        ] {
            refused(&format!("{line}\r\nHost: example.com\r\n\r\n")).await;
        }
        refused(&post("no colon", "")).await;
    }

    #[tokio::test]
    async fn two_framings_at_once_are_read_as_chunks_and_end_the_connection() {
        for headers in [
            format!("Content-Length: 5\r\n{CHUNKED}"),
            format!("{CHUNKED}\r\nContent-Length: 4"),
        ] {
            let (statuses, requests) = passed(&post(&headers, "0\r\n\r\n")).await;
            assert_eq!(statuses, ["204"], "{headers}");
            assert_eq!(requests, ["POST /a "], "{headers}");
        }
    }

    /// Odd but with one meaning only: the app gets it in a plain form.
    #[tokio::test]
    async fn an_odd_body_reaches_the_app_in_one_plain_form() {
        for (headers, body, got) in [
            (CHUNKED, "1\r\nx\r\n0\r\n\r\n", "x"),
            (CHUNKED, "1;a=b\r\nx\r\n0\r\n\r\n", "x"),
            (CHUNKED, "1 \r\nx\r\n0\r\n\r\n", "x"),
            (CHUNKED, "0000000000000000000001\r\nx\r\n000\r\n\r\n", "x"),
            (CHUNKED, "0\r\nContent-Length: 9\r\nX_A: b\r\n\r\n", ""),
            ("Transfer-Encoding:\tchunked\t", "0\r\n\r\n", ""),
            ("X: x\nTransfer-Encoding: chunked", "0\r\n\r\n", ""),
            (
                "Transfer_Encoding: chunked\r\nContent-Length: 5",
                "0\r\n\r\n",
                "0\r\n\r\n",
            ),
            ("Content_Length: 0\r\nContent-Length: 5", "hello", "hello"),
            ("Content-Length: 5\r\nContent-Length: 5", "hello", "hello"),
            ("Content-Length: 005", "hello", "hello"),
            (
                "Connection: Upgrade, HTTP2-Settings\r\nUpgrade: h2c\r\nHTTP2-Settings: AA\r\nContent-Length: 5",
                "hello",
                "hello",
            ),
            ("X: x", "", ""),
        ] {
            forwarded(&post(headers, body), &format!("POST /a {got}")).await;
        }
    }

    #[tokio::test]
    async fn a_request_hidden_in_a_body_stays_a_body() {
        let length = NEXT.len();
        for method in ["GET", "HEAD", "OPTIONS", "DELETE"] {
            let raw = format!(
                "{method} /a HTTP/1.1\r\nHost: example.com\r\nContent-Length: {length}\r\n\r\n{NEXT}"
            );
            forwarded(&raw, &format!("{method} /a {NEXT}")).await;
        }
    }

    #[tokio::test]
    async fn an_odd_target_reaches_the_app_in_one_plain_form() {
        for (target, got) in [
            ("/a%0d%0aX:%20y", "/a%0d%0aX:%20y"),
            ("http://example.com/a", "/a"),
            ("http://example.com", "/"),
            ("/cut//evil/b", "//evil/b"),
            ("/cut?x", "/?x"),
        ] {
            let raw = format!("GET {target} HTTP/1.1\r\nHost: example.com\r\n\r\n");
            forwarded(&raw, &format!("GET {got} ")).await;
        }
        forwarded(
            "GET /a HTTP/1.0\r\nHost: example.com\r\nConnection: keep-alive\r\n\r\n",
            "GET /a ",
        )
        .await;
    }

    #[tokio::test]
    async fn only_what_is_for_the_app_reaches_it() {
        let (statuses, requests) = passed("OPTIONS * HTTP/1.1\r\nHost: example.com\r\n\r\n").await;
        assert_eq!(statuses, ["404", "204"]);
        assert_eq!(requests, [GOT_NEXT]);

        // HTTP/2 without TLS: closed, with or without an answer.
        let (listener, _) = app_listener().await;
        let input = format!("PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n{NEXT}");
        let exchange = soon(exchange(listener, 64 * 1024, input.as_bytes()));
        assert_eq!(exchange.await.unwrap().connections.len(), 0);
    }

    /// Found by the fuzz target: hyper wrote its own 400 or 100 before the
    /// body of the answer still on its way out.
    #[tokio::test]
    async fn nothing_follows_an_answer_that_overtook_the_requests_body() {
        let unknown = format!(
            "POST / HTTP/1.1\r\nHost: other.example\r\nContent-Length: 60\r\n\r\n{:60}",
            ""
        );
        let expect = post("Expect: 100-continue\r\nContent-Length: 5", "hello");
        for next in ["BROKEN\r\n\r\n", &format!("{expect}{NEXT}")] {
            for window in 1..=200 {
                let (listener, _) = app_listener().await;
                let input = format!("{unknown}{next}");
                let work = exchange_within(Limits::STANDARD, listener, window, input.as_bytes());
                let answer = soon(work).await.unwrap().answer;

                let answer = String::from_utf8(answer).unwrap();
                let (head, rest) = answer.split_once("\r\n\r\n").unwrap();
                assert!(
                    head.starts_with("HTTP/1.1 404 "),
                    "window {window}: {answer}"
                );
                assert_eq!(rest, "404 Not Found\n", "window {window}: {answer}");
                assert!(
                    head.contains("connection: close"),
                    "window {window}: {answer}"
                );
            }
        }
    }

    /// The fuzzer's exchange for `input`, which must not take as long as
    /// the shortest limit in production.
    async fn quick(input: &str) -> (Vec<String>, Vec<String>) {
        let (listener, _) = app_listener().await;
        let exchange = exchange(listener, 64 * 1024, input.as_bytes());
        let exchange = tokio::time::timeout(Duration::from_secs(8), exchange)
            .await
            .expect("the visitor is dropped")
            .unwrap();
        (statuses(&exchange.answer), requests(exchange.connections))
    }

    #[tokio::test]
    async fn the_fuzzer_does_not_wait_for_a_silent_visitor() {
        let nothing: [&str; 0] = [];
        for (input, answered, got) in [
            ("", &nothing[..], &nothing[..]),
            ("GET /a HTTP/1.1\r\nHo", &nothing, &nothing),
            (
                "GET /a HTTP/1.1\r\nHost: example.com\r\n\r\n",
                &["204"],
                &["GET /a "],
            ),
            (
                "POST /a HTTP/1.1\r\nHost: example.com\r\nContent-Length: 5\r\n\r\nhell",
                &["408"],
                &nothing,
            ),
            (
                "POST * HTTP/1.1\r\nHost: example.com\r\nContent-Length: 5\r\n\r\nhell",
                &["404"],
                &nothing,
            ),
        ] {
            let (statuses, requests) = quick(input).await;
            assert_eq!(statuses, answered, "{input:?}");
            assert_eq!(requests, got, "{input:?}");
        }
    }

    #[tokio::test]
    async fn a_port_that_is_not_for_apps_is_an_error() {
        let listener = loop {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
            if !(20_000..30_000).contains(&listener.local_addr().unwrap().port()) {
                break listener;
            }
        };
        assert!(exchange(listener, 1, b"").await.is_err());
    }

    /// What [`app`] makes of `bytes`, and the answers it gives.
    async fn app_sees(bytes: &[u8]) -> (Result<Vec<Received>, String>, usize) {
        let (listener, port) = app_listener().await;
        let mut proxy = TcpStream::connect((Ipv4Addr::LOCALHOST, port))
            .await
            .unwrap();
        let (stream, _) = listener.accept().await.unwrap();
        proxy.write_all(bytes).await.unwrap();
        proxy.shutdown().await.unwrap();
        let seen = soon(app(stream)).await;
        let mut answer = Vec::new();
        soon(proxy.read_to_end(&mut answer)).await.unwrap();
        (seen, statuses(&answer).len())
    }

    #[tokio::test]
    async fn the_app_reports_what_the_proxy_may_not_send() {
        let whole = "POST /a HTTP/1.1\r\nHost: a\r\nX-Forwarded-Host: a\r\n\
                     X-Forwarded-For: 127.0.0.1\r\nX-Real-IP: 127.0.0.1\r\n\
                     X-Forwarded-Proto: http\r\nContent-Length: 2\r\n\r\nhi";
        let (seen, answers) = app_sees(format!("{whole}{whole}").as_bytes()).await;
        assert_eq!((seen.unwrap().len(), answers), (2, 2));
        // The proxy broke off in a head.
        let (head, _) = whole.split_once("\r\n\r\n").unwrap();
        let (seen, answers) = app_sees(format!("{whole}{head}").as_bytes()).await;
        assert!(seen.unwrap_err().starts_with("stray bytes after "));
        assert_eq!(answers, 1);
        // The visitor broke off in the body.
        let (seen, answers) = app_sees(whole.strip_suffix('i').unwrap().as_bytes()).await;
        assert_eq!((seen, answers), (Ok(Vec::new()), 0));
        // Bytes that were left over from a body.
        let (seen, _) = app_sees(format!("{whole}x").as_bytes()).await;
        assert!(seen.unwrap_err().contains("stray bytes"));
        // A request the proxy did not write.
        let (seen, _) = app_sees(NEXT.as_bytes()).await;
        assert!(seen.unwrap_err().contains("x-forwarded-for"));
    }
}
