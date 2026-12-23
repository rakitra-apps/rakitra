//! TLS handshakes with visitors (ADR 0018): the name a visitor asks for
//! picks the certificate, and a visitor who asks for none of the proxy's
//! domains is turned away before anything is said about them.

use std::io;
use std::sync::Arc;

use rakitra_core::{DomainHost, Hostname};
use rustls::server::Acceptor;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio_rustls::LazyConfigAcceptor;
use tokio_rustls::server::TlsStream;

use crate::certs::Certificates;
use crate::challenges::ALPN_PROTOCOL;

/// Shakes hands with the visitor on `stream`. Returns the encrypted stream
/// and the domain of the certificate it was made with. A TLS-ALPN-01
/// validation of an ACME challenge in force (ADR 0019) is answered with its
/// certificate and ended: the result is `None` then.
///
/// # Errors
///
/// When the visitor breaks off or does not speak TLS the proxy accepts, or
/// asks for a name without a certificate, or for no name at all. The
/// visitor was then told with a TLS alert, if that could be sent.
pub(crate) async fn shake_hands<S>(
    stream: S,
    certificates: &Arc<Certificates>,
) -> io::Result<Option<(TlsStream<S>, DomainHost)>>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let hello = LazyConfigAcceptor::new(Acceptor::default(), stream).await?;
    let name = hello
        .client_hello()
        .server_name()
        .and_then(|name| name.parse::<Hostname>().ok());
    if let Some(name) = &name
        && hello
            .client_hello()
            .alpn()
            .is_some_and(|mut offered| offered.any(|protocol| protocol == ALPN_PROTOCOL))
        && let Some(config) = certificates.challenges().config(name)
    {
        let mut stream = hello.into_stream(config).await?;
        // All the CA wants is the certificate; a failure to say goodbye
        // changes nothing.
        let _ = stream.shutdown().await;
        return Ok(None);
    }
    let ready = match name {
        Some(name) => certificates.find(&name).await,
        None => None,
    };
    let Some(ready) = ready else {
        // Without a certificate this always fails, and sends the alert.
        return Err(hello
            .into_stream(certificates.none())
            .await
            .err()
            .unwrap_or_else(|| io::ErrorKind::ConnectionRefused.into()));
    };
    let host = ready.host.clone();
    let stream = hello.into_stream(Arc::clone(&ready.config)).await?;
    Ok(Some((stream, host)))
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::net::{IpAddr, Ipv4Addr};
    use std::time::Duration;

    use hyper::client::conn::http2;
    use hyper_util::rt::{TokioExecutor, TokioIo};
    use rakitra_ipc::proxy::{PutCertificate, RouteTable};
    use rustls::crypto::CryptoProvider;
    use rustls::pki_types::ServerName;
    use rustls::{AlertDescription, ClientConfig, HandshakeKind, NamedGroup};
    use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader, DuplexStream, duplex};
    use tokio::net::TcpStream;
    use tokio::sync::watch;
    use tokio::task::JoinHandle;
    use tokio::time::Instant;
    use tokio_rustls::TlsConnector;
    use tokio_rustls::client;

    use rakitra_ipc::proxy::Challenge;

    use super::*;
    use crate::certs::Put;
    use crate::certs::tests::{Fixture, certificate, expired, visitor, visitor_with};
    use crate::challenges::tests as challenges_tests;
    use crate::conn::{Limits, Listener, tls_connection};
    use crate::forward::Forwarder;
    use crate::forward::tests::{
        Answer, App, OK, Proxy, app, eventually, proxy_for, proxy_on, read_answer, soon, values,
    };
    use crate::route::tests::{redirecting, table_of};
    use crate::table::Routes;

    const REQUEST: &[u8] = b"GET / HTTP/1.1\r\nHost: example.com\r\n\r\n";

    fn fixture(puts: &[&PutCertificate]) -> Fixture {
        let f = Fixture::new();
        for put in puts {
            assert_eq!(f.certificates.put(put), Put::Stored);
        }
        f
    }

    /// Serves `hosts` from one app over TLS with the certificates of `f`.
    async fn serve(f: &Fixture, app: &App, hosts: &[&str]) -> Proxy {
        let port = [app.port];
        let specs: Vec<_> = hosts
            .iter()
            .map(|host| (*host, "/", false, &port[..]))
            .collect();
        serve_table(f, table_of(&specs)).await
    }

    /// Serves `table` over TLS with the certificates of `f`.
    async fn serve_table(f: &Fixture, table: RouteTable) -> Proxy {
        let certificates = Arc::clone(&f.certificates);
        let https = Some(Arc::clone(&f.certificates));
        proxy_on(Some(table), https, Limits::STANDARD, |socket| {
            Listener::tls(socket, certificates)
        })
        .await
    }

    /// Connects to `proxy` and asks for `name`.
    async fn connect(
        proxy: &Proxy,
        config: &Arc<ClientConfig>,
        name: &str,
    ) -> io::Result<BufReader<client::TlsStream<TcpStream>>> {
        let stream = TcpStream::connect(proxy.address).await.unwrap();
        let name = ServerName::try_from(name.to_owned()).unwrap();
        soon(TlsConnector::from(Arc::clone(config)).connect(name, stream))
            .await
            .map(BufReader::new)
    }

    fn alert(error: &io::Error) -> Option<AlertDescription> {
        match error.get_ref()?.downcast_ref::<rustls::Error>()? {
            rustls::Error::AlertReceived(alert) => Some(*alert),
            _ => None,
        }
    }

    #[tokio::test]
    async fn the_name_asked_for_picks_the_certificate() {
        let exact = certificate("app.example.com");
        let wildcard = certificate("*.example.com");
        let f = fixture(&[&exact, &wildcard]);
        let mut app = app(OK).await;
        let proxy = serve(&f, &app, &["app.example.com", "*.example.com"]).await;

        // Each visitor trusts one certificate only, so a wrong one fails.
        for (name, put) in [
            ("app.example.com", &exact),
            ("other.example.com", &wildcard),
        ] {
            for versions in [&[&rustls::version::TLS12][..], &[&rustls::version::TLS13]] {
                let config = Arc::new(visitor(&[put], 2026, versions));
                let mut stream = connect(&proxy, &config, name).await.unwrap();
                let request = format!("GET /a HTTP/1.1\r\nHost: {name}\r\n\r\n");
                stream.write_all(request.as_bytes()).await.unwrap();

                let answer = read_answer(&mut stream).await;

                assert_eq!((answer.status, answer.body.as_str()), (200, "ok"));
                let seen = app.request().await;
                assert_eq!(values(&seen, "x-forwarded-proto"), ["https"]);
                assert_eq!(values(&seen, "x-forwarded-for"), ["127.0.0.1"]);
            }
        }
        proxy.stop().await;
    }

    /// A visitor that trusts `put` and asks for the ACME protocol only.
    fn validator(put: &PutCertificate) -> Arc<ClientConfig> {
        let mut config = visitor(&[put], 2026, rustls::DEFAULT_VERSIONS);
        config.alpn_protocols = vec![ALPN_PROTOCOL.to_vec()];
        Arc::new(config)
    }

    /// Puts `entries` in force, as rakitrad does.
    fn challenge(f: &Fixture, entries: Vec<Challenge>) {
        f.certificates
            .challenges()
            .replace(&challenges_tests::list(entries))
            .unwrap();
    }

    #[tokio::test]
    async fn a_tls_alpn_validation_gets_the_challenge_certificate_then_is_closed() {
        // The name has no certificate of its own yet: that is the point.
        let f = fixture(&[]);
        let app = app(OK).await;
        let proxy = serve(&f, &app, &["new.example.com"]).await;
        let put = certificate("new.example.com");
        challenge(&f, vec![challenges_tests::alpn_with(&put)]);

        let mut stream = connect(&proxy, &validator(&put), "new.example.com")
            .await
            .unwrap();

        assert_eq!(
            stream.get_ref().get_ref().1.alpn_protocol(),
            Some(ALPN_PROTOCOL)
        );
        let mut rest = Vec::new();
        soon(stream.read_to_end(&mut rest)).await.unwrap();
        assert_eq!(rest, Vec::<u8>::new());
        proxy.stop().await;
    }

    #[tokio::test]
    async fn a_validation_without_a_challenge_is_refused() {
        let put = certificate("example.com");
        let f = fixture(&[&put]);
        let app = app(OK).await;
        let proxy = serve(&f, &app, &["example.com"]).await;
        let other = certificate("other.example");

        // The name has a certificate, but no protocol the visitor offers.
        let none = connect(&proxy, &validator(&put), "example.com").await;
        assert_eq!(
            alert(&none.err().unwrap()),
            Some(AlertDescription::NoApplicationProtocol)
        );

        // A challenge for another name does not answer this one.
        challenge(&f, vec![challenges_tests::alpn_with(&other)]);
        let none = connect(&proxy, &validator(&put), "example.com").await;
        assert!(none.is_err());
        proxy.stop().await;
    }

    #[tokio::test]
    async fn a_challenge_does_not_change_what_other_visitors_get() {
        let put = certificate("example.com");
        let f = fixture(&[&put]);
        let mut app = app(OK).await;
        let proxy = serve(&f, &app, &["example.com"]).await;
        challenge(&f, vec![challenges_tests::alpn_with(&put)]);

        let config = Arc::new(visitor(&[&put], 2026, rustls::DEFAULT_VERSIONS));
        let mut stream = connect(&proxy, &config, "example.com").await.unwrap();
        stream.write_all(REQUEST).await.unwrap();

        assert_eq!(read_answer(&mut stream).await.status, 200);
        assert_ne!(
            stream.get_ref().get_ref().1.alpn_protocol(),
            Some(ALPN_PROTOCOL)
        );
        app.request().await;
        proxy.stop().await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_validation_after_the_challenges_expired_is_refused() {
        let f = fixture(&[]);
        let app = app(OK).await;
        let proxy = serve(&f, &app, &["new.example.com"]).await;
        let put = certificate("new.example.com");
        challenge(&f, vec![challenges_tests::alpn_with(&put)]);
        tokio::time::advance(crate::challenges::LIFETIME).await;

        let refused = connect(&proxy, &validator(&put), "new.example.com").await;

        assert!(refused.is_err());
        proxy.stop().await;
    }

    #[tokio::test]
    async fn a_name_without_a_certificate_is_refused_with_an_alert() {
        let put = certificate("example.com");
        let f = fixture(&[&put]);
        let app = app(OK).await;
        let proxy = serve(&f, &app, &["example.com"]).await;
        let known = visitor(&[&put], 2026, rustls::DEFAULT_VERSIONS);
        let mut nameless = known.clone();
        nameless.enable_sni = false;

        for (config, name) in [
            (known.clone(), "other.example"),
            (known.clone(), "www.example.com"),
            // An IP address is never sent as a name.
            (known, "127.0.0.1"),
            (nameless, "example.com"),
        ] {
            let error = connect(&proxy, &Arc::new(config), name).await.unwrap_err();

            assert_eq!(
                alert(&error),
                Some(AlertDescription::AccessDenied),
                "{name}: {error}"
            );
        }
        proxy.stop().await;
    }

    #[tokio::test]
    async fn plain_http_and_old_tls_are_turned_away() {
        let f = fixture(&[&certificate("example.com")]);
        let app = app(OK).await;
        let proxy = serve(&f, &app, &["example.com"]).await;
        // A ClientHello of TLS 1.0 without extensions.
        let mut old = vec![22, 3, 1, 0, 45, 1, 0, 0, 41, 3, 1];
        old.extend([7; 32]);
        old.extend([0, 0, 2, 0, 47, 1, 0]);

        for bytes in [REQUEST, &old] {
            let mut stream = TcpStream::connect(proxy.address).await.unwrap();
            stream.write_all(bytes).await.unwrap();
            let mut answer = Vec::new();
            soon(stream.read_to_end(&mut answer)).await.unwrap();

            // One alert record, and nothing like HTTP.
            assert_eq!(answer.first(), Some(&21), "{answer:?}");
            assert_eq!(answer.len(), 7, "{answer:?}");
        }
        proxy.stop().await;
    }

    #[tokio::test]
    async fn a_host_the_certificate_does_not_cover_is_misdirected() {
        let one = certificate("example.com");
        let wildcard = certificate("*.example.org");
        let f = fixture(&[&one, &wildcard, &certificate("other.example")]);
        let mut app = app(OK).await;
        let hosts = ["example.com", "*.example.org", "other.example"];
        let proxy = serve(&f, &app, &hosts).await;
        let config = Arc::new(visitor(&[&one, &wildcard], 2026, rustls::DEFAULT_VERSIONS));

        for (name, host, status) in [
            ("example.com", "other.example", 421),
            ("example.com", "nowhere.example", 421),
            ("example.com", "127.0.0.1", 421),
            ("example.com", "EXAMPLE.com:443", 200),
            ("a.example.org", "b.example.org", 200),
            ("a.example.org", "example.org", 421),
            ("a.example.org", "c.b.example.org", 421),
        ] {
            let mut stream = connect(&proxy, &config, name).await.unwrap();
            let request = format!("GET / HTTP/1.1\r\nHost: {host}\r\n\r\n");
            stream.write_all(request.as_bytes()).await.unwrap();

            let answer = read_answer(&mut stream).await;

            assert_eq!(answer.status, status, "{host} on {name}");
            if status == 421 {
                assert_eq!(answer.body, "421 Misdirected Request\n");
            } else {
                app.request().await;
            }
        }
        proxy.stop().await;
    }

    #[tokio::test]
    async fn a_visitor_that_knows_http_2_gets_it_and_others_do_not() {
        let put = certificate("example.com");
        let f = fixture(&[&put]);
        let mut app = app(OK).await;
        let proxy = serve(&f, &app, &["example.com", "other.example"]).await;
        let mut config = visitor(&[&put], 2026, rustls::DEFAULT_VERSIONS);
        for (offered, agreed) in [
            (&[&b"http/1.1"[..]][..], Some(&b"http/1.1"[..])),
            (&[b"http/1.1", b"h2"], Some(b"h2")),
        ] {
            config.alpn_protocols = offered.iter().map(|name| name.to_vec()).collect();
            let config = Arc::new(config.clone());
            let stream = connect(&proxy, &config, "example.com").await.unwrap();
            assert_eq!(stream.get_ref().get_ref().1.alpn_protocol(), agreed);
            if agreed != Some(b"h2") {
                continue;
            }

            let (mut requests, connection) = http2::Builder::new(TokioExecutor::new())
                .handshake(TokioIo::new(stream))
                .await
                .unwrap();
            tokio::spawn(connection);
            for (host, status) in [("example.com", 200), ("other.example", 421)] {
                let request = hyper::Request::get(format!("https://{host}/"))
                    .body(String::new())
                    .unwrap();
                let answer = soon(requests.send_request(request)).await.unwrap();
                assert_eq!(answer.status(), status, "{host}");
                let hsts = answer.headers().get("strict-transport-security");
                assert_eq!(hsts.is_some(), status == 200, "{host}");
                assert_eq!(answer.headers()["x-content-type-options"], "nosniff");
            }
            let seen = app.request().await;
            assert_eq!(values(&seen, "x-forwarded-proto"), ["https"]);
        }
        proxy.stop().await;
    }

    /// What `proxy` answers to a request for `target` of `host`, on a
    /// connection for `name` in `year`.
    async fn visit(
        proxy: &Proxy,
        put: &PutCertificate,
        year: i32,
        (name, host, target): (&str, &str, &str),
    ) -> Answer {
        let config = Arc::new(visitor(&[put], year, rustls::DEFAULT_VERSIONS));
        let mut stream = connect(proxy, &config, name).await.unwrap();
        let request = format!("GET {target} HTTP/1.1\r\nHost: {host}\r\n\r\n");
        stream.write_all(request.as_bytes()).await.unwrap();
        read_answer(&mut stream).await
    }

    #[tokio::test]
    async fn only_a_host_with_a_valid_certificate_is_to_stay_on_https() {
        const YEAR: &str = "max-age=31536000";
        let valid = certificate("example.com");
        let wildcard = certificate("*.example.org");
        let old = expired("old.example");
        let f = fixture(&[&valid, &wildcard, &old]);
        let app = app(OK).await;
        let proxy = serve(&f, &app, &["example.com", "*.example.org", "old.example"]).await;

        for (put, year, name, host, status, expected) in [
            (&valid, 2026, "example.com", "example.com", 200, &[YEAR][..]),
            (
                &wildcard,
                2026,
                "a.example.org",
                "b.example.org",
                200,
                &[YEAR],
            ),
            // A browser that stays on HTTPS could not open it any more.
            (&old, 2000, "old.example", "old.example", 200, &[]),
            (&valid, 2026, "example.com", "a.example.org", 421, &[]),
            (&valid, 2026, "example.com", "127.0.0.1", 421, &[]),
        ] {
            let answer = visit(&proxy, put, year, (name, host, "/")).await;

            assert_eq!(answer.status, status, "{host} on {name}");
            let hsts = values(&answer.head, "strict-transport-security");
            assert_eq!(hsts, expected, "{host} on {name}");
            assert_eq!(values(&answer.head, "x-content-type-options"), ["nosniff"]);
        }
        proxy.stop().await;
    }

    #[tokio::test]
    async fn an_app_decides_itself_how_long_its_host_stays_on_https() {
        let put = certificate("example.com");
        let f = fixture(&[&put]);
        let app = app(
            "HTTP/1.1 200 OK\r\nStrict-Transport-Security: max-age=0\r\n\
             Content-Length: 0\r\n\r\n",
        )
        .await;
        let proxy = serve(&f, &app, &["example.com"]).await;

        let answer = visit(&proxy, &put, 2026, ("example.com", "example.com", "/")).await;

        let hsts = values(&answer.head, "strict-transport-security");
        assert_eq!(hsts, ["max-age=0"]);
        proxy.stop().await;
    }

    #[tokio::test]
    async fn an_unchanged_page_keeps_how_long_its_host_stays_on_https() {
        let put = certificate("example.com");
        let f = fixture(&[&put]);
        let app = app("HTTP/1.1 304 Not Modified\r\nETag: \"a\"\r\n\r\n").await;
        let proxy = serve(&f, &app, &["example.com"]).await;

        let answer = visit(&proxy, &put, 2026, ("example.com", "example.com", "/")).await;

        assert_eq!(answer.status, 304);
        let hsts = values(&answer.head, "strict-transport-security");
        assert_eq!(hsts.len(), 0);
        proxy.stop().await;
    }

    #[tokio::test]
    async fn a_redirecting_host_never_leaves_https() {
        let www = certificate("www.example.com");
        let f = fixture(&[&www]);
        let app = app(OK).await;
        let port = [app.port];
        let table = redirecting(
            &[
                ("www.example.com", "/", false, &port),
                ("example.com", "/", false, &port),
            ],
            &[(0, 1)],
        );
        let proxy = serve_table(&f, table).await;
        let asked = ("www.example.com", "www.example.com", "/a?b");

        // The other host cannot be opened over HTTPS, so this one answers.
        assert_eq!(visit(&proxy, &www, 2026, asked).await.status, 200);
        assert_eq!(f.certificates.put(&expired("example.com")), Put::Stored);
        assert_eq!(visit(&proxy, &www, 2026, asked).await.status, 200);

        let target = certificate("example.com");
        assert_eq!(f.certificates.put(&target), Put::Stored);
        let answer = visit(&proxy, &www, 2026, asked).await;
        assert_eq!(answer.status, 308);
        assert_eq!(
            values(&answer.head, "location"),
            ["https://example.com/a?b"]
        );
        assert_eq!(
            values(&answer.head, "strict-transport-security"),
            ["max-age=31536000"]
        );
        // And there the visitor is done.
        let there = ("example.com", "example.com", "/a?b");
        assert_eq!(visit(&proxy, &target, 2026, there).await.status, 200);
        // A host of another certificate is refused before it redirects.
        let wrong = ("example.com", "www.example.com", "/");
        assert_eq!(visit(&proxy, &target, 2026, wrong).await.status, 421);
        proxy.stop().await;
    }

    #[tokio::test]
    async fn an_expired_certificate_is_still_served() {
        let put = expired("example.com");
        let f = fixture(&[&put]);
        let app = app(OK).await;
        let proxy = serve(&f, &app, &["example.com"]).await;

        // Good for a visitor whose clock is in its time; another judges for
        // itself that it expired.
        let then = Arc::new(visitor(&[&put], 2000, rustls::DEFAULT_VERSIONS));
        connect(&proxy, &then, "example.com").await.unwrap();
        let now = Arc::new(visitor(&[&put], 2026, rustls::DEFAULT_VERSIONS));
        let error = connect(&proxy, &now, "example.com").await.unwrap_err();
        assert!(error.to_string().contains("expired"), "{error}");
        proxy.stop().await;
    }

    #[tokio::test]
    async fn a_replaced_certificate_is_used_at_once_and_drops_no_connection() {
        let (old, new) = (certificate("example.com"), certificate("example.com"));
        let f = fixture(&[&old]);
        let app = app(OK).await;
        let proxy = serve(&f, &app, &["example.com"]).await;
        let trusts_old = Arc::new(visitor(&[&old], 2026, rustls::DEFAULT_VERSIONS));
        let mut open = connect(&proxy, &trusts_old, "example.com").await.unwrap();
        open.write_all(REQUEST).await.unwrap();
        assert_eq!(read_answer(&mut open).await.status, 200);

        assert_eq!(f.certificates.put(&new), Put::Stored);

        let trusts_new = Arc::new(visitor(&[&new], 2026, rustls::DEFAULT_VERSIONS));
        connect(&proxy, &trusts_new, "example.com").await.unwrap();
        open.write_all(REQUEST).await.unwrap();
        assert_eq!(read_answer(&mut open).await.status, 200);
        proxy.stop().await;
    }

    #[tokio::test]
    async fn a_session_is_resumed_until_its_domain_is_dropped() {
        let put = certificate("example.com");
        let f = fixture(&[&put]);
        let app = app(OK).await;
        let proxy = serve(&f, &app, &["example.com"]).await;
        let config = Arc::new(visitor(&[&put], 2026, rustls::DEFAULT_VERSIONS));
        for expected in [HandshakeKind::Full, HandshakeKind::Resumed] {
            let mut stream = connect(&proxy, &config, "example.com").await.unwrap();
            // The ticket comes with the first answer.
            stream.write_all(REQUEST).await.unwrap();
            assert_eq!(read_answer(&mut stream).await.status, 200);
            let (_, session) = stream.get_ref().get_ref();
            assert_eq!(session.handshake_kind(), Some(expected));
        }

        f.certificates.keep(&crate::certs::tests::list(&[]));

        let error = connect(&proxy, &config, "example.com").await.unwrap_err();
        assert_eq!(alert(&error), Some(AlertDescription::AccessDenied));
        proxy.stop().await;
    }

    #[tokio::test]
    async fn keys_are_agreed_on_so_that_a_quantum_computer_cannot_find_them() {
        let put = certificate("example.com");
        let f = fixture(&[&put]);
        let app = app(OK).await;
        let proxy = serve(&f, &app, &["example.com"]).await;
        let group = |stream: &BufReader<client::TlsStream<TcpStream>>| {
            let (_, session) = stream.get_ref().get_ref();
            session.negotiated_key_exchange_group().unwrap().name()
        };

        let config = Arc::new(visitor(&[&put], 2026, rustls::DEFAULT_VERSIONS));
        let stream = connect(&proxy, &config, "example.com").await.unwrap();
        assert_eq!(group(&stream), NamedGroup::X25519MLKEM768);

        // A browser that does not know the hybrid group still gets in.
        let mut older = CryptoProvider::clone(config.crypto_provider());
        older
            .kx_groups
            .retain(|group| group.name() == NamedGroup::X25519);
        let older = visitor_with(older, &[&put], 2026, rustls::DEFAULT_VERSIONS);
        let stream = connect(&proxy, &Arc::new(older), "example.com")
            .await
            .unwrap();
        assert_eq!(group(&stream), NamedGroup::X25519);
    }

    /// Serves one TLS connection over an in-memory stream.
    async fn open(f: &Fixture, stopping: watch::Receiver<bool>) -> (DuplexStream, JoinHandle<()>) {
        let (client, server) = duplex(64 * 1024);
        let forwarder = Forwarder::new(Arc::new(Routes::new(None)), None, Limits::STANDARD);
        let task = tokio::spawn(tls_connection(
            server,
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            Arc::clone(&f.certificates),
            Arc::new(forwarder),
            Limits::STANDARD,
            stopping,
        ));
        // Let the connection start, so its time starts now.
        tokio::task::yield_now().await;
        (client, task)
    }

    #[tokio::test(start_paused = true)]
    async fn a_handshake_that_stalls_is_closed_on_the_header_time() {
        let f = fixture(&[&certificate("example.com")]);
        let (_stop, stopping) = watch::channel(false);
        // Nothing at all, or the start of a record that never ends.
        for sent in [&[][..], &[22, 3, 1, 2, 0, 1]] {
            let (mut client, task) = open(&f, stopping.clone()).await;
            let start = Instant::now();
            client.write_all(sent).await.unwrap();

            let mut answer = Vec::new();
            eventually(client.read_to_end(&mut answer)).await.unwrap();

            assert!(answer.is_empty(), "{answer:?}");
            assert_eq!(start.elapsed().as_secs(), 10);
            eventually(task).await.unwrap();
        }
    }

    #[tokio::test(start_paused = true)]
    async fn the_first_head_has_its_own_time_after_the_handshake() {
        let put = certificate("example.com");
        let f = fixture(&[&put]);
        let (_stop, stopping) = watch::channel(false);
        let (client, _task) = open(&f, stopping).await;
        tokio::time::advance(Duration::from_secs(8)).await;
        let config = Arc::new(visitor(&[&put], 2026, rustls::DEFAULT_VERSIONS));
        // Made ready first: a paused clock runs ahead while a thread works.
        f.certificates
            .find(&"example.com".parse().unwrap())
            .await
            .unwrap();
        let name = ServerName::try_from("example.com").unwrap();
        let mut stream = TlsConnector::from(config)
            .connect(name, client)
            .await
            .unwrap();
        let start = Instant::now();

        // Silent from here on.
        let mut answer = Vec::new();
        let _ = eventually(stream.read_to_end(&mut answer)).await;

        assert!(answer.is_empty(), "{answer:?}");
        assert_eq!(start.elapsed().as_secs(), 10);
    }

    #[tokio::test(start_paused = true)]
    async fn shutdown_ends_a_handshake_at_once() {
        let f = fixture(&[]);
        let (stop, stopping) = watch::channel(false);
        let (_client, task) = open(&f, stopping).await;
        let start = Instant::now();

        stop.send(true).unwrap();

        eventually(task).await.unwrap();
        assert_eq!(start.elapsed(), Duration::ZERO);
    }

    #[tokio::test]
    async fn a_websocket_runs_over_tls() {
        let put = certificate("example.com");
        let f = fixture(&[&put]);
        let app = app(
            "HTTP/1.1 101 Switching Protocols\r\nConnection: upgrade\r\n\
             Upgrade: websocket\r\n\r\nhello",
        )
        .await;
        let proxy = serve(&f, &app, &["example.com"]).await;
        let config = Arc::new(visitor(&[&put], 2026, rustls::DEFAULT_VERSIONS));
        let mut stream = connect(&proxy, &config, "example.com").await.unwrap();

        stream
            .write_all(
                b"GET / HTTP/1.1\r\nHost: example.com\r\nConnection: upgrade\r\n\
                  Upgrade: websocket\r\n\r\n",
            )
            .await
            .unwrap();

        assert_eq!(read_answer(&mut stream).await.status, 101);
        let mut hello = [0; 5];
        soon(stream.read_exact(&mut hello)).await.unwrap();
        assert_eq!(&hello, b"hello");
        drop(stream);
        proxy.stop().await;
    }

    /// A table with the panel's route alone, for `panel.example`.
    fn panel_table() -> RouteTable {
        serde_json::from_str(
            r#"{"revision":1,"routes":[{"host":"panel.example","path_prefix":"/","strip_prefix":false,"upstreams":["panel"]}]}"#,
        )
        .unwrap()
    }

    /// Serves the panel's table over TLS; `socket` is where its requests go.
    async fn serve_panel(f: &Fixture, socket: Option<std::path::PathBuf>) -> Proxy {
        let certificates = Arc::clone(&f.certificates);
        let mut forwarder = Forwarder::new(
            Arc::new(Routes::new(Some(panel_table()))),
            Some(Arc::clone(&f.certificates)),
            Limits::STANDARD,
        );
        if let Some(socket) = socket {
            forwarder = forwarder.with_panel(socket);
        }
        proxy_for(forwarder, Limits::STANDARD, |socket| {
            Listener::tls(socket, certificates)
        })
        .await
    }

    /// Answers each connection on `listener` once: `ok` after reading the
    /// head, which is sent on `heads`; the connection then closes.
    fn panel_answers(
        listener: tokio::net::UnixListener,
        heads: tokio::sync::mpsc::Sender<String>,
    ) -> JoinHandle<()> {
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut head = Vec::new();
                let mut byte = [0; 1];
                while !head.ends_with(b"\r\n\r\n") {
                    if stream.read_exact(&mut byte).await.is_err() {
                        break;
                    }
                    head.push(byte[0]);
                }
                let _ = heads
                    .send(String::from_utf8_lossy(&head).into_owned())
                    .await;
                let _ = stream
                    .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nok")
                    .await;
            }
        })
    }

    #[tokio::test]
    async fn the_panel_is_reached_on_its_socket_with_the_visitors_address_and_never_kept() {
        let put = certificate("panel.example");
        let f = fixture(&[&put]);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("panel.sock");
        let (heads, mut seen) = tokio::sync::mpsc::channel(4);
        let server = panel_answers(tokio::net::UnixListener::bind(&path).unwrap(), heads);
        let proxy = serve_panel(&f, Some(path)).await;
        let config = Arc::new(visitor(&[&put], 2026, rustls::DEFAULT_VERSIONS));
        let mut stream = connect(&proxy, &config, "panel.example").await.unwrap();

        for _ in 0..2 {
            stream
                .write_all(
                    b"GET /v1/health HTTP/1.1\r\nHost: panel.example\r\nX-Real-IP: 6.6.6.6\r\n\r\n",
                )
                .await
                .unwrap();
            let answer = read_answer(&mut stream).await;
            assert_eq!((answer.status, answer.body.as_str()), (200, "ok"));
        }

        // Two requests, two connections: `rakitrad` answers one on each.
        for _ in 0..2 {
            let head = soon(seen.recv()).await.unwrap().to_lowercase();
            assert!(head.starts_with("get /v1/health http/1.1"), "{head}");
            assert!(head.contains("x-real-ip: 127.0.0.1\r\n"), "{head}");
            assert!(!head.contains("6.6.6.6"), "{head}");
        }
        server.abort();
        proxy.stop().await;
    }

    #[tokio::test]
    async fn a_panel_that_does_not_answer_is_a_bad_gateway() {
        let put = certificate("panel.example");
        let f = fixture(&[&put]);
        let dir = tempfile::tempdir().unwrap();
        // One without a socket, one whose socket nobody listens on.
        for socket in [None, Some(dir.path().join("none.sock"))] {
            let proxy = serve_panel(&f, socket).await;
            let config = Arc::new(visitor(&[&put], 2026, rustls::DEFAULT_VERSIONS));
            let mut stream = connect(&proxy, &config, "panel.example").await.unwrap();
            stream
                .write_all(b"GET / HTTP/1.1\r\nHost: panel.example\r\n\r\n")
                .await
                .unwrap();

            assert_eq!(read_answer(&mut stream).await.status, 502);
            proxy.stop().await;
        }
    }
}
