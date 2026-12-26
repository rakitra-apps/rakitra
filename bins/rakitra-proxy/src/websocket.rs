//! WebSocket: a visitor's upgrade goes to the app, and once the app
//! switches protocols, a tunnel copies bytes both ways (ADR 0017,
//! "Penerusan"). Any other upgrade, `h2c` included, is a plain request.

use hyper::body::Body;
use hyper::header::{self, HeaderMap, HeaderName, HeaderValue};
use hyper::upgrade::OnUpgrade;
use hyper::{Method, Request, Version};
use hyper_util::rt::TokioIo;
use tokio::sync::OwnedSemaphorePermit;
use tracing::debug;

use crate::upstream::Lease;

/// Whether `request` asks for a WebSocket: a `GET` over HTTP/1.1 without
/// a body, with `Connection: upgrade` and `Upgrade: websocket`. A body
/// would leave unclear which bytes belong to the tunnel.
pub(crate) fn requested<B: Body>(request: &Request<B>) -> bool {
    request.method() == Method::GET
        && request.version() == Version::HTTP_11
        && request.body().is_end_stream()
        && has_token(request.headers(), &header::CONNECTION, "upgrade")
        && has_token(request.headers(), &header::UPGRADE, "websocket")
}

/// Whether the app's `101` switches to WebSocket.
pub(crate) fn accepted(headers: &HeaderMap) -> bool {
    has_token(headers, &header::UPGRADE, "websocket")
}

/// Marks a head stripped of its hop-by-hop headers as a WebSocket
/// upgrade again.
pub(crate) fn mark(headers: &mut HeaderMap) {
    headers.insert(header::CONNECTION, HeaderValue::from_static("upgrade"));
    headers.insert(header::UPGRADE, HeaderValue::from_static("websocket"));
}

/// Whether a comma-separated `name` header lists `token`, case ignored.
fn has_token(headers: &HeaderMap, name: &HeaderName, token: &str) -> bool {
    headers
        .get_all(name)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|listed| listed.trim().eq_ignore_ascii_case(token))
}

/// The copy buffer each way of a tunnel: small, since up to every
/// connection may be a quiet WebSocket, and WebSocket messages are short.
const BUFFER: usize = 2048;

/// Copies bytes between the visitor and the app once both connections
/// switched, until both sides are done. The lease is never marked done,
/// so the app's connection is closed, never kept. `place` counts the
/// tunnel against the WebSocket limit until it ends.
pub(crate) async fn tunnel(
    visitor: OnUpgrade,
    app: OnUpgrade,
    lease: Lease,
    place: OwnedSemaphorePermit,
) {
    let (visitor, app) = match tokio::try_join!(visitor, app) {
        Ok(both) => both,
        Err(error) => {
            debug!(%error, "a WebSocket did not switch");
            return;
        }
    };
    let (mut visitor, mut app) = (TokioIo::new(visitor), TokioIo::new(app));
    if let Err(error) =
        tokio::io::copy_bidirectional_with_sizes(&mut visitor, &mut app, BUFFER, BUFFER).await
    {
        debug!(%error, "a WebSocket ended with an error");
    }
    drop(place);
    drop(lease);
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::time::Duration;

    use http_body_util::{Empty, Full};
    use hyper::body::Bytes;
    use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpStream;
    use tokio::sync::mpsc;
    use tokio::time::Instant;

    use super::*;
    use crate::conn::Limits;
    use crate::forward::tests::{
        App, OK, Proxy, app, proxy_with, read_answer, read_head, serve_app, soon, values,
    };
    use crate::route::tests::table_of;

    /// A visitor's WebSocket handshake.
    const UPGRADE: &str = "GET /chat HTTP/1.1\r\nHost: example.com\r\n\
        Connection: keep-alive, Upgrade\r\nUpgrade: websocket\r\n\
        Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n";

    /// The app's switch to WebSocket.
    const SWITCH: &str = "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\n\
        Upgrade: websocket\r\nSec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n\
        Keep-Alive: timeout=5\r\nX-Extra: kept\r\n\r\n";

    /// A fake app that answers a request asking for a WebSocket with
    /// `reply`, and echoes every byte after it when that is a `101`; any
    /// other request gets `OK`.
    async fn websocket_app(reply: &'static str) -> App {
        serve_app(move |stream, requests| async move {
            let mut stream = BufReader::new(stream);
            while let Some(head) = read_head(&mut stream).await {
                let asked = head.to_ascii_lowercase().contains("upgrade: websocket");
                let _ = requests.send(head).await;
                let answer = if asked { reply } else { OK };
                if stream.get_mut().write_all(answer.as_bytes()).await.is_err() {
                    return;
                }
                if asked && answer.starts_with("HTTP/1.1 101") {
                    let (mut reading, mut writing) = tokio::io::split(stream);
                    let _ = tokio::io::copy(&mut reading, &mut writing).await;
                    let _ = writing.shutdown().await;
                    return;
                }
            }
        })
        .await
    }

    async fn proxy_to(app: &App, limits: Limits) -> Proxy {
        proxy_with(
            Some(table_of(&[("example.com", "/", false, &[app.port])])),
            limits,
        )
        .await
    }

    /// A visitor's connection that sent `raw`, and the answer it read.
    async fn visit(
        proxy: &Proxy,
        raw: &str,
    ) -> (BufReader<TcpStream>, crate::forward::tests::Answer) {
        let mut stream = BufReader::new(TcpStream::connect(proxy.address).await.unwrap());
        stream.get_mut().write_all(raw.as_bytes()).await.unwrap();
        let answer = read_answer(&mut stream).await;
        (stream, answer)
    }

    /// Sends `bytes` and reads as many back.
    async fn echoed(stream: &mut BufReader<TcpStream>, bytes: &[u8]) -> Vec<u8> {
        stream.get_mut().write_all(bytes).await.unwrap();
        let mut back = vec![0; bytes.len()];
        soon(stream.read_exact(&mut back)).await.unwrap();
        back
    }

    /// Reads until the proxy closes the connection.
    async fn closed(stream: &mut BufReader<TcpStream>) -> Vec<u8> {
        let mut rest = Vec::new();
        soon(stream.read_to_end(&mut rest)).await.unwrap();
        rest
    }

    fn request(
        method: Method,
        version: Version,
        headers: &[(&str, &str)],
    ) -> Request<Empty<Bytes>> {
        let mut request = Request::builder().method(method).version(version);
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        request.body(Empty::new()).unwrap()
    }

    #[test]
    fn only_a_get_asking_to_upgrade_to_websocket_is_a_websocket() {
        let asking = [("connection", "Upgrade"), ("upgrade", "websocket")];
        for (method, version, headers, websocket) in [
            (Method::GET, Version::HTTP_11, &asking[..], true),
            (
                Method::GET,
                Version::HTTP_11,
                &[
                    ("connection", "keep-alive , UPGRADE"),
                    ("upgrade", "WebSocket"),
                ][..],
                true,
            ),
            (
                Method::GET,
                Version::HTTP_11,
                &[
                    ("connection", "keep-alive"),
                    ("connection", "upgrade"),
                    ("upgrade", "h2c, websocket"),
                ][..],
                true,
            ),
            (Method::POST, Version::HTTP_11, &asking[..], false),
            (Method::GET, Version::HTTP_10, &asking[..], false),
            (
                Method::GET,
                Version::HTTP_11,
                &[("upgrade", "websocket")][..],
                false,
            ),
            (
                Method::GET,
                Version::HTTP_11,
                &[("connection", "keep-alive"), ("upgrade", "websocket")][..],
                false,
            ),
            (
                Method::GET,
                Version::HTTP_11,
                &[("connection", "upgrade")][..],
                false,
            ),
            (
                Method::GET,
                Version::HTTP_11,
                &[("connection", "upgrade"), ("upgrade", "h2c")][..],
                false,
            ),
            (
                Method::GET,
                Version::HTTP_11,
                &[("connection", "upgrade"), ("upgrade", "websocketx")][..],
                false,
            ),
            (
                Method::GET,
                Version::HTTP_11,
                &[("connection", "upgraded"), ("upgrade", "websocket")][..],
                false,
            ),
        ] {
            assert_eq!(
                requested(&request(method.clone(), version, headers)),
                websocket,
                "{method} {version:?} {headers:?}"
            );
        }
    }

    #[test]
    fn a_websocket_request_with_a_body_is_a_plain_request() {
        let (parts, _) = request(
            Method::GET,
            Version::HTTP_11,
            &[("connection", "upgrade"), ("upgrade", "websocket")],
        )
        .into_parts();
        assert!(requested(&Request::from_parts(
            parts.clone(),
            Empty::<Bytes>::new()
        )));
        assert!(!requested(&Request::from_parts(
            parts,
            Full::new(Bytes::from_static(b"x"))
        )));
    }

    #[tokio::test]
    async fn a_websocket_handshake_with_a_body_reaches_the_app_as_a_plain_request() {
        let mut app = websocket_app(SWITCH).await;
        let proxy = proxy_to(&app, Limits::STANDARD).await;

        let answer = proxy
            .ask(
                b"GET / HTTP/1.1\r\nHost: example.com\r\nConnection: upgrade\r\n\
                Upgrade: websocket\r\nContent-Length: 5\r\n\r\nhello",
            )
            .await;

        assert_eq!((answer.status, answer.body.as_str()), (200, "ok"));
        let request = app.request().await;
        for name in ["connection", "upgrade"] {
            assert!(values(&request, name).is_empty(), "{request}");
        }
        assert_eq!(values(&request, "content-length"), ["5"]);
        proxy.stop().await;
    }

    #[test]
    fn a_header_that_is_not_text_lists_no_token() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::UPGRADE,
            HeaderValue::from_bytes(b"websocket\xff").unwrap(),
        );
        assert!(!accepted(&headers));
        headers.append(header::UPGRADE, HeaderValue::from_static("websocket"));
        assert!(accepted(&headers));
    }

    #[tokio::test]
    async fn a_websocket_reaches_the_app_and_carries_bytes_both_ways() {
        let mut app = websocket_app(SWITCH).await;
        let proxy = proxy_to(&app, Limits::STANDARD).await;

        let (mut visitor, answer) = visit(&proxy, UPGRADE).await;

        let request = app.request().await;
        assert!(request.starts_with("GET /chat HTTP/1.1\r\n"), "{request}");
        assert_eq!(values(&request, "connection"), ["upgrade"]);
        assert_eq!(values(&request, "upgrade"), ["websocket"]);
        assert_eq!(
            values(&request, "sec-websocket-key"),
            ["dGhlIHNhbXBsZSBub25jZQ=="]
        );
        assert_eq!(values(&request, "sec-websocket-version"), ["13"]);
        assert_eq!(answer.status, 101, "{}", answer.head);
        assert_eq!(values(&answer.head, "connection"), ["upgrade"]);
        assert_eq!(values(&answer.head, "upgrade"), ["websocket"]);
        assert_eq!(
            values(&answer.head, "sec-websocket-accept"),
            ["s3pPLMBiTxaQ9kYGzzhZRbK+xOo="]
        );
        assert_eq!(values(&answer.head, "x-extra"), ["kept"]);
        // What a page may do says nothing about a tunnel.
        for name in [
            "keep-alive",
            "content-length",
            "transfer-encoding",
            "x-content-type-options",
            "referrer-policy",
        ] {
            assert!(values(&answer.head, name).is_empty(), "{}", answer.head);
        }
        assert_eq!(echoed(&mut visitor, b"ping").await, b"ping");
        assert_eq!(
            echoed(&mut visitor, &[0x81, 0, 0xff]).await,
            [0x81, 0, 0xff]
        );

        // The visitor is done: the app sees the end, and the tunnel closes.
        visitor.get_mut().shutdown().await.unwrap();
        assert_eq!(closed(&mut visitor).await, b"");
        // The switched connection is never kept for another request.
        assert_eq!(proxy.get("example.com", "/").await.status, 200);
        assert_eq!(app.connections(), 2);
        proxy.stop().await;
    }

    #[tokio::test]
    async fn other_upgrades_reach_the_app_as_plain_requests() {
        let mut app = websocket_app(SWITCH).await;
        let proxy = proxy_to(&app, Limits::STANDARD).await;
        let h2c = "GET / HTTP/1.1\r\nHost: example.com\r\n\
            Connection: Upgrade, HTTP2-Settings\r\nUpgrade: h2c\r\n\
            HTTP2-Settings: AAMAAABkAAQAAP__\r\n\r\n";

        for raw in [
            h2c,
            "GET / HTTP/1.1\r\nHost: example.com\r\nConnection: keep-alive\r\nUpgrade: websocket\r\n\r\n",
            "GET / HTTP/1.1\r\nHost: example.com\r\nUpgrade: websocket\r\n\r\n",
            "POST / HTTP/1.1\r\nHost: example.com\r\nConnection: upgrade\r\nUpgrade: websocket\r\nContent-Length: 0\r\n\r\n",
            "GET / HTTP/1.0\r\nHost: example.com\r\nConnection: upgrade\r\nUpgrade: websocket\r\n\r\n",
        ] {
            let answer = proxy.ask(raw.as_bytes()).await;

            assert_eq!((answer.status, answer.body.as_str()), (200, "ok"), "{raw}");
            let request = app.request().await;
            for name in ["connection", "upgrade", "http2-settings"] {
                assert!(values(&request, name).is_empty(), "{request}");
            }
        }

        // The connection that asked for h2c goes on as HTTP/1.1.
        let (mut visitor, answer) = visit(&proxy, h2c).await;
        assert_eq!(answer.status, 200);
        visitor
            .get_mut()
            .write_all(b"GET / HTTP/1.1\r\nHost: example.com\r\n\r\n")
            .await
            .unwrap();
        assert_eq!(read_answer(&mut visitor).await.status, 200);
        proxy.stop().await;
    }

    #[tokio::test]
    async fn an_app_that_turns_a_websocket_down_answers_as_usual() {
        let mut app = websocket_app("HTTP/1.1 403 Forbidden\r\nContent-Length: 2\r\n\r\nno").await;
        let proxy = proxy_to(&app, Limits::STANDARD).await;

        let (mut visitor, answer) = visit(&proxy, UPGRADE).await;

        assert_eq!((answer.status, answer.body.as_str()), (403, "no"));
        app.request().await;
        // The visitor's connection is still HTTP.
        visitor
            .get_mut()
            .write_all(b"GET / HTTP/1.1\r\nHost: example.com\r\n\r\n")
            .await
            .unwrap();
        let answer = read_answer(&mut visitor).await;
        assert_eq!((answer.status, answer.body.as_str()), (200, "ok"));
        proxy.stop().await;
    }

    #[tokio::test]
    async fn an_app_that_switches_to_anything_but_the_websocket_asked_for_is_a_bad_gateway() {
        let unasked = app(SWITCH).await;
        let proxy = proxy_to(&unasked, Limits::STANDARD).await;
        assert_eq!(proxy.get("example.com", "/").await.status, 502);
        proxy.stop().await;

        let other = websocket_app(
            "HTTP/1.1 101 Switching Protocols\r\nConnection: upgrade\r\nUpgrade: h2c\r\n\r\n",
        )
        .await;
        let proxy = proxy_to(&other, Limits::STANDARD).await;
        let (_visitor, answer) = visit(&proxy, UPGRADE).await;
        assert_eq!(answer.status, 502);
        proxy.stop().await;
    }

    #[tokio::test]
    async fn a_quiet_websocket_is_closed_after_the_tunnel_time() {
        let app = websocket_app(SWITCH).await;
        let limits = Limits {
            tunnel: Duration::from_millis(100),
            ..Limits::STANDARD
        };
        let proxy = proxy_to(&app, limits).await;
        let (mut visitor, answer) = visit(&proxy, UPGRADE).await;
        assert_eq!(answer.status, 101);
        let start = Instant::now();

        assert_eq!(closed(&mut visitor).await, b"");

        assert!(start.elapsed() >= Duration::from_millis(90));
        proxy.stop().await;
    }

    #[tokio::test]
    async fn shutdown_closes_a_websocket_at_once() {
        let app = websocket_app(SWITCH).await;
        let proxy = proxy_to(&app, Limits::STANDARD).await;
        let (mut visitor, _) = visit(&proxy, UPGRADE).await;
        assert_eq!(echoed(&mut visitor, b"ping").await, b"ping");

        // Well within the drain time.
        proxy.stop().await;

        assert_eq!(closed(&mut visitor).await, b"");
    }

    #[tokio::test]
    async fn a_websocket_holds_its_place_under_the_connection_limit() {
        let app = websocket_app(SWITCH).await;
        let limits = Limits {
            connections: 1,
            ..Limits::STANDARD
        };
        let proxy = proxy_to(&app, limits).await;
        let (mut visitor, _) = visit(&proxy, UPGRADE).await;
        assert_eq!(echoed(&mut visitor, b"ping").await, b"ping");
        let mut second = BufReader::new(TcpStream::connect(proxy.address).await.unwrap());
        second
            .get_mut()
            .write_all(b"GET / HTTP/1.1\r\nHost: example.com\r\n\r\n")
            .await
            .unwrap();

        let mut byte = [0; 1];
        let waiting =
            tokio::time::timeout(Duration::from_millis(200), second.get_mut().peek(&mut byte))
                .await;
        assert!(waiting.is_err(), "served while the WebSocket was open");

        visitor.get_mut().shutdown().await.unwrap();
        closed(&mut visitor).await;
        assert_eq!(read_answer(&mut second).await.status, 200);
        proxy.stop().await;
    }

    #[tokio::test]
    async fn a_websocket_over_the_limit_is_refused_and_plain_requests_still_pass() {
        let log = rakitra_testkit::log::capture();
        let mut app = websocket_app(SWITCH).await;
        let limits = Limits {
            tunnels: 1,
            ..Limits::STANDARD
        };
        let proxy = proxy_to(&app, limits).await;
        let (mut first, answer) = visit(&proxy, UPGRADE).await;
        assert_eq!(answer.status, 101);
        app.request().await;

        let (_, refused) = visit(&proxy, UPGRADE).await;
        let (_, again) = visit(&proxy, UPGRADE).await;
        let (_, plain) = visit(&proxy, "GET / HTTP/1.1\r\nHost: example.com\r\n\r\n").await;

        assert_eq!(refused.status, 503);
        assert_eq!(again.status, 503);
        assert_eq!(plain.status, 200);
        // Full twice, but it warned a moment ago.
        assert_eq!(log.text().matches("WebSocket limit reached;").count(), 2);
        assert_eq!(log.text().matches("new WebSockets are refused").count(), 1);
        assert!(
            !app.request().await.contains("pgrade"),
            "a refused WebSocket reached the app"
        );
        assert_eq!(echoed(&mut first, b"still").await, b"still");
        proxy.stop().await;
    }

    #[tokio::test]
    async fn a_websocket_gives_its_place_back_when_it_ends() {
        let app = websocket_app(SWITCH).await;
        let limits = Limits {
            tunnels: 1,
            ..Limits::STANDARD
        };
        let proxy = proxy_to(&app, limits).await;
        let (mut first, _) = visit(&proxy, UPGRADE).await;
        assert_eq!(echoed(&mut first, b"one").await, b"one");
        first.get_mut().shutdown().await.unwrap();
        closed(&mut first).await;

        let (mut second, answer) = visit(&proxy, UPGRADE).await;

        assert_eq!(answer.status, 101);
        assert_eq!(echoed(&mut second, b"two").await, b"two");
        proxy.stop().await;
    }

    #[tokio::test]
    async fn a_websocket_the_app_refuses_gives_its_place_back() {
        let app = websocket_app(OK).await;
        let limits = Limits {
            tunnels: 1,
            ..Limits::STANDARD
        };
        let proxy = proxy_to(&app, limits).await;

        let (_, first) = visit(&proxy, UPGRADE).await;
        let (_, second) = visit(&proxy, UPGRADE).await;

        assert_eq!((first.status, second.status), (200, 200));
        proxy.stop().await;
    }

    #[tokio::test]
    async fn a_websocket_whose_visitor_vanishes_ends() {
        let (sender, mut ended) = mpsc::channel(1);
        let app = serve_app(move |stream, requests| {
            let ended = sender.clone();
            async move {
                let mut stream = BufReader::new(stream);
                let head = read_head(&mut stream).await.unwrap();
                let _ = requests.send(head).await;
                stream.get_mut().write_all(SWITCH.as_bytes()).await.unwrap();
                let mut rest = Vec::new();
                let _ = stream.read_to_end(&mut rest).await;
                let _ = ended.send(rest).await;
            }
        })
        .await;
        let proxy = proxy_to(&app, Limits::STANDARD).await;
        let (mut visitor, _) = visit(&proxy, UPGRADE).await;
        visitor.get_mut().write_all(b"last").await.unwrap();

        drop(visitor);

        assert_eq!(soon(ended.recv()).await.unwrap(), b"last");
        proxy.stop().await;
    }
}
