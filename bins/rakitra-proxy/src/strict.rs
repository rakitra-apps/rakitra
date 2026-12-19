//! A second reading of what the proxy sends to an app, for the smuggling
//! tests and the `proxy_request` fuzz target. It shares no code with hyper
//! and forgives nothing: a byte that another HTTP parser might read
//! differently is an error.

/// The characters of a method or header name besides letters and digits
/// (RFC 9110, 5.6.2).
const TOKEN_MARKS: &[u8] = b"!#$%&'*+-.^_`|~";

/// What the proxy writes into every request to an app, whatever the
/// visitor sent. A request hidden in a body does not have it.
const WRITTEN: [(&str, &str); 3] = [
    ("x-forwarded-for", "127.0.0.1"),
    ("x-real-ip", "127.0.0.1"),
    ("x-forwarded-proto", "http"),
];

/// A request as an app got it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Received {
    /// The request line.
    pub line: String,
    /// The headers in order, names in lowercase.
    pub headers: Vec<(String, String)>,
    /// The body, without its framing.
    pub body: Vec<u8>,
}

impl Received {
    /// Every value of the header `name`.
    pub(crate) fn values(&self, name: &str) -> Vec<&str> {
        self.headers
            .iter()
            .filter(|(header, _)| header == name)
            .map(|(_, value)| value.as_str())
            .collect()
    }
}

/// The first request in `bytes` and what follows it, or `None` while it is
/// not whole.
///
/// # Errors
///
/// Why the bytes are not a request the proxy may send.
pub(crate) fn read(bytes: &[u8]) -> Result<Option<(Received, &[u8])>, String> {
    let Some((head, rest)) = split(bytes, b"\r\n\r\n") else {
        return Ok(None);
    };
    let head = String::from_utf8_lossy(head);
    let mut lines = head.split("\r\n");
    let line = lines.next().unwrap_or_default();
    let parts: Vec<&str> = line.split(' ').collect();
    if !matches!(parts.as_slice(), [method, target, "HTTP/1.1"]
        if is_token(method) && is_target(target))
    {
        return Err(format!("the request line is {line:?}"));
    }
    let headers = lines.map(header).collect::<Result<_, _>>()?;
    let mut request = Received {
        line: line.to_owned(),
        headers,
        body: Vec::new(),
    };
    for (name, value) in WRITTEN {
        if request.values(name) != [value] {
            return Err(format!("{name} is not the proxy's: {request:?}"));
        }
    }
    let host = request.values("host");
    if host.len() != 1 || host != request.values("x-forwarded-host") {
        return Err(format!("there is not one host: {request:?}"));
    }
    let framed = match (
        request.values("content-length").as_slice(),
        request.values("transfer-encoding").as_slice(),
    ) {
        ([], []) => Some((Vec::new(), rest)),
        ([length], []) => {
            let length = number(length, 10).ok_or("the content length is not a number")?;
            rest.split_at_checked(length)
                .map(|(body, rest)| (body.to_vec(), rest))
        }
        ([], ["chunked"]) => chunked(rest)?,
        _ => return Err(format!("the body has two ends: {request:?}")),
    };
    Ok(framed.map(|(body, rest)| {
        request.body = body;
        (request, rest)
    }))
}

/// Whether `text` can be a method or a header's name.
fn is_token(text: &str) -> bool {
    let sound = |byte: u8| byte.is_ascii_alphanumeric() || TOKEN_MARKS.contains(&byte);
    !text.is_empty() && text.bytes().all(sound)
}

/// Whether `text` can be a target, which is always a path here.
fn is_target(text: &str) -> bool {
    text.starts_with('/') && !text.contains(|char: char| char.is_ascii_control())
}

/// Whether a header's value holds a control character other than a tab.
fn has_control(value: &str) -> bool {
    value.contains(|char: char| char.is_ascii_control() && char != '\t')
}

/// A header line's name, in lowercase, and value. The proxy drops names with
/// an underscore, as an app may read it as a hyphen.
fn header(line: &str) -> Result<(String, String), String> {
    match line.split_once(':') {
        Some((name, value)) if is_token(name) && !name.contains('_') && !has_control(value) => {
            Ok((
                name.to_ascii_lowercase(),
                value.trim_matches([' ', '\t']).to_owned(),
            ))
        }
        _ => Err(format!("a header line is {line:?}")),
    }
}

/// A whole body, and what follows it.
type Body<'a> = (Vec<u8>, &'a [u8]);

/// A chunked body, without extensions or trailers.
fn chunked(mut rest: &[u8]) -> Result<Option<Body<'_>>, String> {
    let mut body = Vec::new();
    while let Some((size, after)) = split(rest, b"\r\n") {
        let size = number(&String::from_utf8_lossy(size), 16).ok_or("a chunk size is no number")?;
        let Some((data, after)) = after.split_at_checked(size) else {
            return Ok(None);
        };
        let Some(after) = after.strip_prefix(b"\r\n") else {
            return if after.len() < 2 {
                Ok(None)
            } else {
                Err("a chunk is longer than its size".to_owned())
            };
        };
        if data.is_empty() {
            return Ok(Some((body, after)));
        }
        body.extend_from_slice(data);
        rest = after;
    }
    Ok(None)
}

/// Digits only: no sign, space, or `0x`, which parsers disagree on.
fn number(text: &str, radix: u32) -> Option<usize> {
    text.chars()
        .all(|char| char.is_digit(radix))
        .then(|| usize::from_str_radix(text, radix).ok())?
}

/// What comes before and after the first `mark`.
fn split<'a>(bytes: &'a [u8], mark: &[u8]) -> Option<(&'a [u8], &'a [u8])> {
    let at = bytes.windows(mark.len()).position(|part| part == mark)?;
    let (before, rest) = bytes.split_at_checked(at)?;
    Some((before, rest.strip_prefix(mark)?))
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    const WRITTEN_HEAD: &str = "Host: a\r\nX-Forwarded-Host: a\r\nX-Forwarded-For: 127.0.0.1\r\n\
                                X-Real-IP: 127.0.0.1\r\nX-Forwarded-Proto: http\r\n";

    /// A request with the proxy's headers, then `rest` after them.
    fn sent(line: &str, rest: &str) -> String {
        format!("{line}\r\n{WRITTEN_HEAD}{rest}")
    }

    /// The body read, and what follows; `None` while it is not whole.
    fn body(rest: &str) -> Result<Option<(String, String)>, String> {
        let text = |bytes: &[u8]| String::from_utf8(bytes.to_vec()).unwrap();
        read(sent("POST / HTTP/1.1", rest).as_bytes())
            .map(|read| read.map(|(request, rest)| (text(&request.body), text(rest))))
    }

    fn whole(body: &str, rest: &str) -> (String, String) {
        (body.to_owned(), rest.to_owned())
    }

    #[test]
    fn a_request_is_read_with_what_follows_it() {
        let sent = sent("GET /a?b HTTP/1.1", "X-A~1:  b c \r\n\r\nGET");

        let (request, rest) = read(sent.as_bytes()).unwrap().unwrap();

        assert_eq!(request.line, "GET /a?b HTTP/1.1");
        assert_eq!(request.values("x-a~1"), ["b c"]);
        assert_eq!(request.headers.len(), 6);
        assert_eq!((request.body.as_slice(), rest), (&b""[..], &b"GET"[..]));
        let odd = self::sent("A_B /a HTTP/1.1", "\r\n");
        assert_eq!(
            read(odd.as_bytes()).unwrap().unwrap().0.line,
            "A_B /a HTTP/1.1"
        );
        assert_eq!(read(b""), Ok(None));
        assert_eq!(read(b"GET / HTTP/1.1\r\n"), Ok(None));
    }

    #[test]
    fn both_framings_are_read() {
        assert_eq!(
            body("Content-Length: 2\r\n\r\nabc"),
            Ok(Some(whole("ab", "c")))
        );
        assert_eq!(body("Content-Length: 2\r\n\r\na"), Ok(None));
        let chunks = "Transfer-Encoding: chunked\r\n\r\n";
        assert_eq!(
            body(&format!(
                "{chunks}A\r\n0123456789\r\n1\r\nx\r\n0\r\n\r\nGET"
            )),
            Ok(Some(whole("0123456789x", "GET")))
        );
        for part in [
            "",
            "1",
            "1\r\n",
            "1\r\nx",
            "1\r\nx\r",
            "1\r\nx\r\n",
            "0\r\n",
            "0\r\n\r",
        ] {
            assert_eq!(body(&format!("{chunks}{part}")), Ok(None), "{part:?}");
        }
        for bad in [
            "\r\n",
            "+1\r\nx\r\n",
            "0x1\r\nx\r\n",
            "1;a\r\nx\r\n",
            "1\r\nxyz",
            "0\r\nA: b\r\n\r\n",
        ] {
            assert!(body(&format!("{chunks}{bad}")).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_body_with_two_ends_is_refused() {
        for framing in [
            "Content-Length: 1\r\nContent-Length: 1",
            "Content-Length: 1\r\nTransfer-Encoding: chunked",
            "Transfer-Encoding: chunked\r\nTransfer-Encoding: chunked",
            "Transfer-Encoding: identity",
            "Content-Length: +1",
            "Content-Length:",
            "Content-Length: 1, 1",
            "Content-Length: \u{a0}1",
        ] {
            assert!(
                body(&format!("{framing}\r\n\r\n1\r\nx\r\n0\r\n\r\n")).is_err(),
                "{framing}"
            );
        }
    }

    #[test]
    fn a_line_parsers_disagree_on_is_refused() {
        for line in [
            "GET  / HTTP/1.1",
            "GET / HTTP/1.0",
            "GET http://a/ HTTP/1.1",
            "GET /",
            "GET / x HTTP/1.1",
            " / HTTP/1.1",
            "G\tT / HTTP/1.1",
            "GET /\nA:1 HTTP/1.1",
            "GET /\rA HTTP/1.1",
            "GET /\0 HTTP/1.1",
            "GET /a\tb HTTP/1.1",
            "GET /\x7f HTTP/1.1",
        ] {
            assert!(read(sent(line, "\r\n").as_bytes()).is_err(), "{line}");
        }
        for header in [
            "A_B: 1", "A : 1", " A: 1", ": 1", "A", "A: 1\n", "A: 1\r", "A: \0", "A: \x0b1",
            "A: \x7f", "\nA: 1",
        ] {
            assert!(body(&format!("{header}\r\n\r\n")).is_err(), "{header:?}");
        }
    }

    #[test]
    fn a_request_without_the_proxys_own_headers_is_refused() {
        assert!(read(b"GET / HTTP/1.1\r\nHost: a\r\n\r\n").is_err());
        for header in [
            "X-Forwarded-For: 6.6.6.6",
            "X-Real-IP: 127.0.0.1",
            "X-Forwarded-Proto: http",
            "Host: a",
            "X-Forwarded-Host: a",
        ] {
            assert!(body(&format!("{header}\r\n\r\n")).is_err(), "{header}");
        }
        let other = sent("GET / HTTP/1.1", "\r\n").replace("\nHost: a", "\nHost: b");
        assert!(read(other.as_bytes()).is_err());
    }
}
