//! What the proxy refuses before routing (ADR 0017, "Amandemen 5.2a"): a
//! request that the proxy and the app behind it could read differently.
//!
//! hyper already settles the framing of a request: `Transfer-Encoding`
//! wins over `Content-Length`, and lengths that differ are refused. The
//! rules here cover what it lets through.

use hyper::header::{self, HeaderMap, HeaderName, HeaderValue};
use hyper::{Method, StatusCode, Uri};

/// Headers with one value by definition, where an app that takes the first
/// and one that takes the last would disagree. `Host` has its own check.
const SINGLE: [HeaderName; 2] = [header::AUTHORIZATION, header::CONTENT_TYPE];

/// Headers `Connection` may not name: dropping them would change where the
/// request goes or where it ends.
const END_TO_END: [HeaderName; 3] = [
    header::HOST,
    header::CONTENT_LENGTH,
    header::TRANSFER_ENCODING,
];

/// Why a request is refused, and the answer to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Refusal {
    pub(crate) status: StatusCode,
    pub(crate) reason: &'static str,
}

impl Refusal {
    const fn ambiguous(reason: &'static str) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            reason,
        }
    }
}

/// Checks a request's method, target, and headers, and gives its `Host`.
///
/// # Errors
///
/// When the method is `TRACE` or `CONNECT`, the transfer encoding is
/// anything but one `chunked`, a header that has one value is repeated,
/// `Connection` names a header that must reach the app, or there is not
/// one `Host` that agrees with the target.
pub(crate) fn check<'a>(
    method: &Method,
    target: &Uri,
    headers: &'a HeaderMap,
) -> Result<&'a HeaderValue, Refusal> {
    if *method == Method::TRACE || *method == Method::CONNECT {
        return Err(Refusal {
            status: StatusCode::NOT_IMPLEMENTED,
            reason: "the method is TRACE or CONNECT",
        });
    }
    // The proxy frames the body anew and passes no transfer encoding on,
    // so an app would take a compressed body for a plain one.
    let mut encodings = headers.get_all(header::TRANSFER_ENCODING).iter();
    if let Some(encoding) = encodings.next()
        && (encodings.next().is_some() || !encoding.as_bytes().eq_ignore_ascii_case(b"chunked"))
    {
        return Err(Refusal::ambiguous(
            "the transfer encoding is not one `chunked`",
        ));
    }
    if SINGLE
        .iter()
        .any(|name| headers.get_all(name).iter().nth(1).is_some())
    {
        return Err(Refusal::ambiguous("a header with one value is repeated"));
    }
    if connection_names(headers).any(|name| END_TO_END.contains(&name)) {
        return Err(Refusal::ambiguous(
            "Connection names a header the app needs",
        ));
    }
    host(target, headers)
}

/// Gives an HTTP/2 request the `Host` it names in `:authority`, unless it
/// has a `Host` of its own: [`check`] then compares the two.
pub(crate) fn name_host(target: &Uri, headers: &mut HeaderMap) {
    if let Some(authority) = target.authority()
        && let Ok(host) = HeaderValue::from_str(authority.as_str())
    {
        headers.entry(header::HOST).or_insert(host);
    }
}

/// The one `Host` header, which an absolute target must agree with.
fn host<'a>(target: &Uri, headers: &'a HeaderMap) -> Result<&'a HeaderValue, Refusal> {
    let mut hosts = headers.get_all(header::HOST).iter();
    let (Some(host), None) = (hosts.next(), hosts.next()) else {
        return Err(Refusal::ambiguous("there is not one Host"));
    };
    if let Some(authority) = target.authority()
        && !authority
            .as_str()
            .as_bytes()
            .eq_ignore_ascii_case(host.as_bytes())
    {
        return Err(Refusal::ambiguous("the target names another host"));
    }
    Ok(host)
}

/// The headers that `Connection` names.
pub(crate) fn connection_names(headers: &HeaderMap) -> impl Iterator<Item = HeaderName> {
    headers
        .get_all(header::CONNECTION)
        .iter()
        .flat_map(|value| value.as_bytes().split(|byte| *byte == b','))
        .filter_map(|name| HeaderName::from_bytes(name.trim_ascii()).ok())
}

/// Drops the headers a visitor could forge:
///
/// - the forwarding headers, which only the proxy may write;
/// - `Proxy`, which CGI hands over as the variable `HTTP_PROXY`, so an app
///   would send its own requests through the visitor's server;
/// - every name with an underscore: frameworks that hand headers over as
///   variables (CGI, WSGI, PHP) read `X_Forwarded_For` and
///   `X-Forwarded-For` as one name.
pub(crate) fn drop_forgeable(headers: &mut HeaderMap) {
    let forgeable: Vec<HeaderName> = headers
        .keys()
        .filter(|name| {
            let name = name.as_str();
            matches!(name, "forwarded" | "proxy" | "x-real-ip")
                || name.starts_with("x-forwarded-")
                || name.contains('_')
        })
        .cloned()
        .collect();
    for name in forgeable {
        headers.remove(name);
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use hyper::header::HeaderValue;

    use super::*;

    fn headers(lines: &[(&'static str, &[u8])]) -> HeaderMap {
        lines
            .iter()
            .map(|(name, value)| {
                (
                    HeaderName::from_static(name),
                    HeaderValue::from_bytes(value).unwrap(),
                )
            })
            .collect()
    }

    fn status(method: &Method, lines: &[(&'static str, &[u8])]) -> Option<u16> {
        let mut headers = headers(lines);
        headers.insert(header::HOST, HeaderValue::from_static("example.com"));
        check(method, &Uri::from_static("/"), &headers)
            .err()
            .map(|refusal| refusal.status.as_u16())
    }

    #[test]
    fn trace_and_connect_are_not_implemented_and_other_methods_pass() {
        for method in [Method::TRACE, Method::CONNECT] {
            assert_eq!(status(&method, &[]), Some(501), "{method}");
        }
        for method in [
            Method::GET,
            Method::HEAD,
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
            Method::OPTIONS,
            Method::from_bytes(b"PROPFIND").unwrap(),
            // Methods are case-sensitive: this one is the app's business.
            Method::from_bytes(b"trace").unwrap(),
        ] {
            assert_eq!(status(&method, &[]), None, "{method}");
        }
    }

    #[test]
    fn only_one_chunked_transfer_encoding_passes() {
        for value in ["chunked", "Chunked", "CHUNKED"] {
            let line = ("transfer-encoding", value.as_bytes());
            assert_eq!(status(&Method::POST, &[line]), None, "{value}");
        }
        for value in [
            "gzip, chunked",
            "chunked, chunked",
            "identity",
            "identity, chunked",
            "xchunked",
            "chunked;q=1",
            "\"chunked\"",
            ",chunked",
            "chunked,",
            "",
        ] {
            let line = ("transfer-encoding", value.as_bytes());
            assert_eq!(status(&Method::POST, &[line]), Some(400), "{value}");
        }
        assert_eq!(
            status(&Method::POST, &[("transfer-encoding", b"chunked\xff")]),
            Some(400)
        );
        let twice = [
            ("transfer-encoding", b"chunked".as_slice()),
            ("transfer-encoding", b"chunked".as_slice()),
        ];
        assert_eq!(status(&Method::POST, &twice), Some(400));
    }

    #[test]
    fn a_header_with_one_value_may_not_be_repeated() {
        for name in ["authorization", "content-type"] {
            let one = (name, b"a".as_slice());
            assert_eq!(status(&Method::GET, &[one]), None, "{name}");
            assert_eq!(status(&Method::GET, &[one, one]), Some(400), "{name}");
            let other = (name, b"b".as_slice());
            assert_eq!(status(&Method::GET, &[one, other]), Some(400), "{name}");
        }
        let cookies = [("cookie", b"a=1".as_slice()), ("cookie", b"b=2".as_slice())];
        assert_eq!(status(&Method::GET, &cookies), None);
    }

    #[test]
    fn connection_may_not_name_the_host_or_the_framing() {
        for value in [
            b"Host".as_slice(),
            b"close, host",
            b"keep-alive,\tContent-Length ,x-a",
            b"transfer-encoding",
            // A byte outside ASCII does not hide the names around it.
            b"\xff, Host",
        ] {
            assert_eq!(
                status(&Method::GET, &[("connection", value)]),
                Some(400),
                "{value:?}"
            );
        }
        let second = [
            ("connection", b"close".as_slice()),
            ("connection", b"host".as_slice()),
        ];
        assert_eq!(status(&Method::GET, &second), Some(400));
        for value in [
            b"close".as_slice(),
            b"keep-alive, Upgrade, TE",
            b"hosts",
            b"x-host",
            b"",
            b",,",
        ] {
            assert_eq!(
                status(&Method::GET, &[("connection", value)]),
                None,
                "{value:?}"
            );
        }
    }

    #[test]
    fn every_refusal_says_why() {
        let reason = |method: Method, target: &str, lines: &[(&'static str, &[u8])]| {
            check(&method, &target.parse().unwrap(), &headers(lines))
                .unwrap_err()
                .reason
        };
        let repeated = [("content-type", b"a".as_slice()), ("content-type", b"b")];

        let reasons = [
            reason(Method::TRACE, "/", &[]),
            reason(Method::GET, "/", &[("transfer-encoding", b"gzip")]),
            reason(Method::GET, "/", &repeated),
            reason(Method::GET, "/", &[("connection", b"host")]),
            reason(Method::GET, "/", &[]),
            reason(Method::GET, "http://b.example/", &[("host", b"a.example")]),
        ];

        assert_eq!(
            reasons,
            [
                "the method is TRACE or CONNECT",
                "the transfer encoding is not one `chunked`",
                "a header with one value is repeated",
                "Connection names a header the app needs",
                "there is not one Host",
                "the target names another host",
            ]
        );
    }

    #[test]
    fn the_one_host_comes_back_when_the_target_agrees() {
        let one = headers(&[("host", b"a.Example:80")]);
        for target in ["/", "http://a.example:80/", "http://A.EXAMPLE:80"] {
            let host = check(&Method::GET, &target.parse().unwrap(), &one).unwrap();
            assert_eq!(host, "a.Example:80", "{target}");
        }
        for target in [
            "http://a.example/",
            "http://b.example:80/",
            "http://u@a.example:80/",
        ] {
            let checked = check(&Method::GET, &target.parse().unwrap(), &one);
            assert_eq!(checked.unwrap_err().status, 400, "{target}");
        }
    }

    #[test]
    fn forgeable_headers_are_dropped_with_all_their_values() {
        let mut headers = headers(&[
            ("x_forwarded_for", b"6.6.6.6"),
            ("x_forwarded_for", b"7.7.7.7"),
            ("_", b"1"),
            ("content_length", b"5"),
            ("x-forwarded-for", b"6.6.6.6"),
            ("x-forwarded-prefix", b"/evil"),
            ("x-forwarded-", b"1"),
            ("x-real-ip", b"6.6.6.6"),
            ("forwarded", b"for=6.6.6.6"),
            ("proxy", b"http://evil.example"),
            ("x-forwarded", b"kept"),
            ("proxy-authorization", b"kept"),
            ("x-kept", b"a_b"),
            ("accept", b"*/*"),
        ]);

        drop_forgeable(&mut headers);

        let mut left: Vec<&str> = headers.keys().map(HeaderName::as_str).collect();
        left.sort_unstable();
        assert_eq!(
            left,
            ["accept", "proxy-authorization", "x-forwarded", "x-kept"]
        );
    }
}
