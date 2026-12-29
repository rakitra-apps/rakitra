//! The web UI, built from `web/` and embedded in the binary (ADR 0054).
//!
//! `pnpm build` writes `web/build`; without it the binary serves the API
//! and no page. The pages are one application: every path that is not a
//! file of the build, and not under `/v1`, is `index.html`.

use axum::body::Body;
use axum::http::header::{
    ACCEPT_ENCODING, CACHE_CONTROL, CONTENT_ENCODING, CONTENT_SECURITY_POLICY, CONTENT_TYPE, ETAG,
    IF_NONE_MATCH, REFERRER_POLICY, VARY,
};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::Response;
use rust_embed::{EmbeddedFile, RustEmbed};
use std::fmt::Write as _;

#[derive(RustEmbed)]
#[folder = "../../web/build"]
#[allow_missing = true]
struct Build;

/// The page every path of the application starts from.
const INDEX: &str = "index.html";

/// The files whose names change with their content.
const IMMUTABLE: &str = "_app/immutable/";

/// The precompressed forms the build writes, the smallest first.
const ENCODINGS: [(&str, &str); 2] = [("br", ".br"), ("gzip", ".gz")];

/// What a page may load when the build names no policy.
const NOTHING: &str = "default-src 'none'; frame-ancestors 'none'";

/// Marks an answer that may be kept: the API's `no-store` is not for it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Cacheable;

/// The policy in `page`'s `<meta>`, with `frame-ancestors`, which only a
/// header can set.
fn policy(page: &str) -> Option<HeaderValue> {
    let (_, meta) = page.split_once("http-equiv=\"content-security-policy\" content=\"")?;
    let (policy, _) = meta.split_once('"')?;
    let policy = policy.trim().trim_end_matches(';');
    HeaderValue::from_str(&format!("{policy}; frame-ancestors 'none'")).ok()
}

/// The answer for `path`, or `None` when the binary holds no web UI.
pub(crate) fn serve(path: &str, headers: &HeaderMap) -> Option<Response> {
    serve_from::<Build>(path, headers)
}

/// [`serve`] from the files of `A`; tests have a small set of their own.
fn serve_from<A: RustEmbed>(path: &str, headers: &HeaderMap) -> Option<Response> {
    let path = path.trim_start_matches('/');
    // Asked for by name, a precompressed form would be sent unmarked.
    let named = !ENCODINGS.iter().any(|(_, suffix)| path.ends_with(suffix));
    let (name, file) = match A::get(path).filter(|_| named) {
        Some(file) => (path, file),
        // A file of the build that is gone is not a page.
        None if path.starts_with("_app/") => return Some(empty(StatusCode::NOT_FOUND)),
        None => (INDEX, A::get(INDEX)?),
    };
    // The policy of `index.html` carries the hash of its start script.
    let policy = A::get(INDEX)
        .and_then(|page| policy(&String::from_utf8_lossy(&page.data)))
        .unwrap_or_else(|| HeaderValue::from_static(NOTHING));
    Some(answer::<A>(name, file, policy, headers))
}

/// `file`, in the smallest form the client takes.
fn answer<A: RustEmbed>(
    name: &str,
    file: EmbeddedFile,
    policy: HeaderValue,
    headers: &HeaderMap,
) -> Response {
    let (encoding, file) = ENCODINGS
        .iter()
        .filter(|(encoding, _)| accepts(headers, encoding))
        .find_map(|(encoding, suffix)| {
            let file = A::get(&format!("{name}{suffix}"))?;
            Some((Some(*encoding), file))
        })
        .unwrap_or((None, file));
    let tag = entity_tag(&file.metadata.sha256_hash());
    let current = headers
        .get(IF_NONE_MATCH)
        .is_some_and(|sent| sent.as_bytes() == tag.as_bytes());

    let mut response = if current {
        empty(StatusCode::NOT_MODIFIED)
    } else {
        Response::new(Body::from(file.data.into_owned()))
    };
    let set = response.headers_mut();
    let cache = if name.starts_with(IMMUTABLE) {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    set.insert(CACHE_CONTROL, HeaderValue::from_static(cache));
    set.insert(CONTENT_TYPE, HeaderValue::from_static(content_type(name)));
    set.insert(CONTENT_SECURITY_POLICY, policy);
    set.insert(REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    set.insert(
        "cross-origin-opener-policy",
        HeaderValue::from_static("same-origin"),
    );
    set.insert(VARY, HeaderValue::from_name(ACCEPT_ENCODING));
    if let Ok(tag) = HeaderValue::from_str(&tag) {
        set.insert(ETAG, tag);
    }
    if let Some(encoding) = encoding {
        set.insert(CONTENT_ENCODING, HeaderValue::from_static(encoding));
    }
    response.extensions_mut().insert(Cacheable);
    response
}

fn empty(status: StatusCode) -> Response {
    let mut response = Response::new(Body::empty());
    *response.status_mut() = status;
    response
}

/// Whether `Accept-Encoding` names `encoding` without refusing it.
fn accepts(headers: &HeaderMap, encoding: &str) -> bool {
    headers
        .get_all(ACCEPT_ENCODING)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|item| {
            let mut parts = item.split(';').map(str::trim);
            parts.next() == Some(encoding) && !parts.any(|weight| weight == "q=0")
        })
}

/// A strong validator from the first half of the content's hash.
fn entity_tag(hash: &[u8; 32]) -> String {
    let (half, _) = hash.split_at(16);
    let hex = half.iter().fold(String::new(), |mut hex, byte| {
        // Writing to a string cannot fail.
        let _ = write!(hex, "{byte:02x}");
        hex
    });
    format!("\"{hex}\"")
}

/// The type of a file of the build, by its name.
fn content_type(name: &str) -> &'static str {
    match name.rsplit_once('.').map(|(_, extension)| extension) {
        Some("html") => "text/html; charset=utf-8",
        Some("js") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json") => "application/json",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        Some("txt") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    fn headers(name: axum::http::HeaderName, value: &'static str) -> HeaderMap {
        HeaderMap::from_iter([(name, HeaderValue::from_static(value))])
    }

    #[test]
    fn the_policy_of_the_page_gains_frame_ancestors() {
        let page = "<meta http-equiv=\"content-security-policy\" \
                    content=\"default-src 'self'; script-src 'self' 'sha256-a=';\">";
        assert_eq!(
            policy(page).unwrap(),
            "default-src 'self'; script-src 'self' 'sha256-a='; frame-ancestors 'none'"
        );
    }

    #[test]
    fn a_page_without_a_policy_has_none_to_send() {
        assert_eq!(policy("<html></html>"), None);
        assert_eq!(
            policy("http-equiv=\"content-security-policy\" content=\""),
            None
        );
        assert_eq!(
            policy("http-equiv=\"content-security-policy\" content=\"a\nb\""),
            None
        );
    }

    #[test]
    fn an_encoding_is_taken_only_when_offered() {
        let offered = headers(ACCEPT_ENCODING, "gzip, deflate, br;q=0.8, zstd;q=0");
        assert!(accepts(&offered, "br"));
        assert!(accepts(&offered, "gzip"));
        assert!(!accepts(&offered, "zstd"));
        assert!(!accepts(&offered, "b"));
        assert!(!accepts(&HeaderMap::new(), "br"));
    }

    #[test]
    fn every_kind_of_file_has_its_type() {
        for (name, kind) in [
            ("index.html", "text/html; charset=utf-8"),
            ("_app/a.js", "text/javascript; charset=utf-8"),
            ("a.css", "text/css; charset=utf-8"),
            ("_app/version.json", "application/json"),
            ("icon.svg", "image/svg+xml"),
            ("a.png", "image/png"),
            ("a.woff2", "font/woff2"),
            ("a.woff", "font/woff"),
            ("robots.txt", "text/plain; charset=utf-8"),
            ("LICENSE", "application/octet-stream"),
        ] {
            assert_eq!(content_type(name), kind, "{name}");
        }
    }

    #[test]
    fn a_tag_is_quoted_hex() {
        assert_eq!(entity_tag(&[0xab; 32]), format!("\"{}\"", "ab".repeat(16)));
    }

    /// A build in miniature: a page with a policy, its `br` form and one
    /// hashed file.
    #[derive(RustEmbed)]
    #[folder = "tests/data/web"]
    struct Fixture;

    fn serve(path: &str, headers: &HeaderMap) -> Option<Response> {
        serve_from::<Fixture>(path, headers)
    }

    #[test]
    fn every_page_is_the_index() {
        let answered = serve("/projects/1", &HeaderMap::new()).unwrap();
        assert_eq!(answered.status(), StatusCode::OK);
        assert_eq!(answered.headers()[CONTENT_TYPE], "text/html; charset=utf-8");
        assert_eq!(answered.headers()[CACHE_CONTROL], "no-cache");
        let policy = answered.headers()[CONTENT_SECURITY_POLICY]
            .to_str()
            .unwrap();
        assert!(policy.contains("'sha256-"), "{policy}");
        assert!(policy.ends_with("frame-ancestors 'none'"), "{policy}");
    }

    #[test]
    fn a_missing_file_of_the_build_is_not_a_page() {
        let answered = serve("/_app/immutable/gone.js", &HeaderMap::new()).unwrap();
        assert_eq!(answered.status(), StatusCode::NOT_FOUND);
    }

    #[test]
    fn a_precompressed_form_is_sent_as_an_encoding_only() {
        let answered = serve("/", &headers(ACCEPT_ENCODING, "br, gzip")).unwrap();
        assert_eq!(answered.headers()[CONTENT_ENCODING], "br");
        let answered = serve("/index.html.br", &HeaderMap::new()).unwrap();
        assert_eq!(answered.headers()[CONTENT_TYPE], "text/html; charset=utf-8");
        assert!(!answered.headers().contains_key(CONTENT_ENCODING));
    }

    #[test]
    fn a_hashed_file_is_kept_for_a_year() {
        let answered = serve("/_app/immutable/a.js", &HeaderMap::new()).unwrap();
        assert_eq!(
            answered.headers()[CONTENT_TYPE],
            "text/javascript; charset=utf-8"
        );
        assert_eq!(
            answered.headers()[CACHE_CONTROL],
            "public, max-age=31536000, immutable"
        );
        assert!(answered.extensions().get::<Cacheable>().is_some());
    }

    #[test]
    fn a_page_the_client_has_is_not_sent_again() {
        let first = serve("/", &HeaderMap::new()).unwrap();
        let tag = first.headers()[ETAG].clone();
        let again = serve("/", &HeaderMap::from_iter([(IF_NONE_MATCH, tag)])).unwrap();
        assert_eq!(again.status(), StatusCode::NOT_MODIFIED);
    }
}
