//! Messages on `proxy.sock`, between `rakitrad` and `rakitra-proxy`
//! (ADR 0017).
//!
//! `rakitrad` sends the whole route table; the proxy keeps it on disk as its
//! last known good config and swaps it in at once. Every rule of the table
//! is checked while it is parsed, so a table that reaches the proxy, from
//! the socket or from its own file, is always whole and valid.

use std::collections::HashSet;
use std::fmt;
use std::str::FromStr;
use std::time::Duration;

use rakitra_core::{AppId, AppPort, DomainHost, Hostname, ReleaseId};
use serde::{Deserialize, Serialize};

pub use crate::certificate::{
    BadCertificateList, CertificateEntry, CertificateList, ChainPem, KeyPem, MAX_CERTIFICATES,
    MAX_CHAIN_PEM_LEN, MAX_KEY_PEM_LEN, PemTooLong, PutCertificate,
};
pub use crate::challenge::{
    AcmeToken, BadChallengeList, BadChallengeText, Challenge, ChallengeList, KeyAuthorization,
    MAX_CHALLENGES, MAX_KEY_AUTHORIZATION_LEN, MAX_TOKEN_LEN,
};
use crate::{Limits, MAX_FRAME_LEN};

/// The largest frame on the proxy link: a whole route table must fit in it.
pub const PROXY_MAX_FRAME_LEN: usize = MAX_FRAME_LEN;

/// How long one frame on the proxy link may take, including the wait for
/// the answer: the proxy answers as soon as the table is on disk.
pub const PROXY_FRAME_TIMEOUT: Duration = Duration::from_secs(5);

/// The most routes in one table.
pub const MAX_ROUTES: usize = 10_000;

/// The most upstreams of one route.
pub const MAX_UPSTREAMS: usize = 16;

/// The longest path prefix, in bytes.
pub const MAX_PATH_PREFIX_LEN: usize = 256;

/// The limits of the proxy link.
///
/// # Panics
///
/// Never: the constants above are valid limits, which a test checks.
#[must_use]
pub fn proxy_limits() -> Limits {
    match Limits::new(PROXY_MAX_FRAME_LEN, PROXY_FRAME_TIMEOUT) {
        Ok(limits) => limits,
        Err(_) => unreachable!("the proxy limits are within MAX_FRAME_LEN"),
    }
}

/// What `rakitrad` may ask the proxy to do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum ProxyRequest {
    /// Replaces the whole route table.
    ApplyRoutes(RouteTable),
    /// Asks which table the proxy serves.
    Status,
    /// Names every certificate the proxy should have. It deletes those of
    /// other domains and answers which ones it is missing (ADR 0018).
    Certificates(CertificateList),
    /// Gives the proxy one certificate, in place of the domain's last one.
    PutCertificate(PutCertificate),
    /// Replaces the ACME challenges the proxy answers (ADR 0019).
    Challenges(ChallengeList),
}

/// The proxy's answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum ProxyResponse {
    /// The table is on disk and in use.
    Applied {
        /// The revision of the table now in use.
        revision: u64,
        /// Whether it differs from the table in use before. When it does
        /// not, nothing was swapped or written.
        changed: bool,
    },
    /// The table the proxy serves.
    Status {
        /// Its revision, or none before the proxy has a table.
        #[serde(deserialize_with = "Option::deserialize")]
        revision: Option<u64>,
        /// How many routes it has.
        routes: u32,
    },
    /// The domains of the list whose certificate the proxy does not have,
    /// in the order of the list.
    Certificates {
        /// The domains, exact or wildcard.
        missing: Vec<DomainHost>,
    },
    /// The certificate is on disk and in use.
    Stored,
    /// The certificate cannot be used: the chain or the key cannot be read,
    /// they do not belong together, or the certificate is not for the
    /// domain. The proxy's log says which; nothing changed.
    Refused,
    /// The proxy could not do it, such as when it cannot write its files;
    /// what was in use did not change.
    Failed,
}

/// A path prefix a route answers under: `/`, or `/` and segments of
/// letters, digits, `-`, `.`, `_` and `~`, without a slash at the end.
///
/// These characters are never percent-encoded, so a prefix is matched
/// against a request path as it is, without decoding it (ADR 0017).
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PathPrefix(Box<str>);

/// Why a string is not a path prefix. The messages never repeat the
/// rejected input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ParsePathPrefixError {
    /// The prefix does not start with `/`.
    #[error("a path prefix starts with /")]
    NotAbsolute,
    /// The prefix is longer than [`MAX_PATH_PREFIX_LEN`].
    #[error("a path prefix is at most 256 bytes")]
    TooLong,
    /// A segment is empty: `//`, or a `/` at the end.
    #[error("a path prefix has no empty segment and no / at the end")]
    EmptySegment,
    /// A segment is `.` or `..`.
    #[error("a path prefix has no . or .. segment")]
    DotSegment,
    /// A character outside letters, digits, `-`, `.`, `_`, `~` and `/`.
    #[error("a path prefix has only letters, digits, -, ., _, ~ and /")]
    BadCharacter,
}

impl PathPrefix {
    /// The prefix `/`, which every path has.
    #[must_use]
    pub fn root() -> Self {
        Self("/".into())
    }

    /// The prefix as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether this is `/`.
    #[must_use]
    pub fn is_root(&self) -> bool {
        &*self.0 == "/"
    }

    /// The rest of `path` after this prefix, if the prefix ends at a
    /// segment boundary of `path`: `/api` gives `""` for `/api`, `/x` for
    /// `/api/x` and `?q` for `/api?q`, but nothing for `/apix`. The root
    /// prefix gives `path` itself.
    #[must_use]
    pub fn rest_of<'a>(&self, path: &'a str) -> Option<&'a str> {
        if self.is_root() {
            return path.starts_with('/').then_some(path);
        }
        let rest = path.strip_prefix(&*self.0)?;
        match rest.as_bytes().first() {
            None | Some(b'/' | b'?') => Some(rest),
            Some(_) => None,
        }
    }

    /// `path` as the app sees it when the prefix is stripped: the rest
    /// after the prefix, with `/` in front when it would not start with one.
    /// `None` when the prefix does not match.
    #[must_use]
    pub fn strip(&self, path: &str) -> Option<String> {
        let rest = self.rest_of(path)?;
        if rest.starts_with('/') {
            Some(rest.to_owned())
        } else {
            Some(format!("/{rest}"))
        }
    }
}

impl fmt::Display for PathPrefix {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for PathPrefix {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PathPrefix({:?})", self.0)
    }
}

impl FromStr for PathPrefix {
    type Err = ParsePathPrefixError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let Some(rest) = text.strip_prefix('/') else {
            return Err(ParsePathPrefixError::NotAbsolute);
        };
        if text.len() > MAX_PATH_PREFIX_LEN {
            return Err(ParsePathPrefixError::TooLong);
        }
        if rest.is_empty() {
            return Ok(Self::root());
        }
        for segment in rest.split('/') {
            if segment.is_empty() {
                return Err(ParsePathPrefixError::EmptySegment);
            }
            if segment == "." || segment == ".." {
                return Err(ParsePathPrefixError::DotSegment);
            }
            if !segment.bytes().all(is_unreserved) {
                return Err(ParsePathPrefixError::BadCharacter);
            }
        }
        Ok(Self(text.into()))
    }
}

/// A character URIs never percent-encode (RFC 3986, section 2.3).
const fn is_unreserved(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~')
}

impl Serialize for PathPrefix {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for PathPrefix {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = <&str>::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

/// Where the proxy sends a route's requests: only the loopback address and
/// the app port range, so a table can never point the proxy at another
/// machine (ADR 0017).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Upstream {
    /// `127.0.0.1` and an app port.
    Loopback(AppPort),
    /// The files of a static site's release, which the proxy serves itself
    /// from its own copy (ADR 0020). Only the release is named: the proxy
    /// makes the path, so none comes over the wire.
    Site(ReleaseId),
    /// The panel: `rakitrad`'s `panel.sock`, which the proxy reaches by the
    /// path of its own flag, so none comes over the wire (ADR 0022).
    Panel,
}

/// A route's upstreams: none (the app has no live instance) up to
/// [`MAX_UPSTREAMS`], each once.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Upstreams(Vec<Upstream>);

/// More than [`MAX_UPSTREAMS`] upstreams, or one twice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a route has at most 16 upstreams, each once")]
pub struct BadUpstreams;

impl Upstreams {
    /// The upstreams, in order.
    #[must_use]
    pub fn as_slice(&self) -> &[Upstream] {
        &self.0
    }
}

impl From<Upstream> for Upstreams {
    /// A route with a single upstream, such as an app's live instance.
    fn from(upstream: Upstream) -> Self {
        Self(vec![upstream])
    }
}

impl TryFrom<Vec<Upstream>> for Upstreams {
    type Error = BadUpstreams;

    fn try_from(upstreams: Vec<Upstream>) -> Result<Self, Self::Error> {
        if upstreams.len() > MAX_UPSTREAMS {
            return Err(BadUpstreams);
        }
        let mut seen = HashSet::with_capacity(upstreams.len());
        if !upstreams.iter().all(|upstream| seen.insert(*upstream)) {
            return Err(BadUpstreams);
        }
        Ok(Self(upstreams))
    }
}

impl<'de> Deserialize<'de> for Upstreams {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // The frame limit bounds the list before it is counted.
        let upstreams = Vec::<Upstream>::deserialize(deserializer)?;
        Self::try_from(upstreams).map_err(serde::de::Error::custom)
    }
}

/// One route: requests for `host` under `path_prefix` go to `upstreams`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Route {
    /// The app the route belongs to, for the log. The panel's route has
    /// none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_id: Option<AppId>,
    /// The host, exact or wildcard.
    pub host: DomainHost,
    /// The path prefix.
    pub path_prefix: PathPrefix,
    /// Whether the prefix is cut from the path before it is sent on.
    pub strip_prefix: bool,
    /// Where requests go; empty when the app has no live instance.
    pub upstreams: Upstreams,
    /// The route whose host visitors are sent to instead, as its place in
    /// the table. A place and not a name, so that a table full of the
    /// longest names still fits one frame.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redirect_to: Option<u16>,
}

// Every place in a table fits `Route::redirect_to`.
const _: () = assert!(MAX_ROUTES <= 0x1_0000);

/// A whole route table: at most [`MAX_ROUTES`] routes, no two with the same
/// host and path prefix, and redirects only to a hostname of the same app
/// that does not redirect itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RouteTable {
    revision: u64,
    routes: Vec<Route>,
}

/// Why routes do not make a table. The messages never repeat the input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum BadRouteTable {
    /// More than [`MAX_ROUTES`] routes.
    #[error("a route table has at most 10000 routes")]
    TooManyRoutes,
    /// Two routes with the same host and path prefix.
    #[error("two routes have the same host and path prefix")]
    DuplicateRoute,
    /// A route that redirects to no route of the table, to a wildcard, to
    /// its own host, to another app, or to a route that redirects itself.
    #[error(
        "a route redirects to something other than a hostname of the same app that does not redirect"
    )]
    BadRedirect,
    /// A route with a site that has another upstream beside it, or that
    /// does not strip its prefix.
    #[error("a route to a site has that site as its only upstream and strips its prefix")]
    BadSite,
    /// A route to the panel that has an app, another upstream beside it,
    /// a prefix to strip or a redirect; a route without an app that does
    /// not go to the panel; or a second route to the panel.
    #[error(
        "the panel has one route, with no app, no redirect, and the panel as its only upstream"
    )]
    BadPanel,
}

impl RouteTable {
    /// Checks the routes and makes a table of them.
    ///
    /// # Errors
    ///
    /// When there are too many routes, when two have the same host and path
    /// prefix, when one redirects where it may not, or when a route to a
    /// site has anything else to go to.
    pub fn new(revision: u64, routes: Vec<Route>) -> Result<Self, BadRouteTable> {
        if routes.len() > MAX_ROUTES {
            return Err(BadRouteTable::TooManyRoutes);
        }
        let mut seen = HashSet::with_capacity(routes.len());
        if !routes
            .iter()
            .all(|route| seen.insert((&route.host, &route.path_prefix)))
        {
            return Err(BadRouteTable::DuplicateRoute);
        }
        if !routes.iter().all(site_is_alone) {
            return Err(BadRouteTable::BadSite);
        }
        if !panel_is_alone(&routes) {
            return Err(BadRouteTable::BadPanel);
        }
        let table = Self { revision, routes };
        if table
            .routes
            .iter()
            .all(|route| route.redirect_to.is_none() || table.redirect_target(route).is_some())
        {
            Ok(table)
        } else {
            Err(BadRouteTable::BadRedirect)
        }
    }

    /// The host `route`, one of this table, redirects to, if it does.
    #[must_use]
    pub fn redirect_target(&self, route: &Route) -> Option<&Hostname> {
        let target = self.routes.get(usize::from(route.redirect_to?))?;
        match &target.host {
            DomainHost::Exact(host)
                if target.app_id == route.app_id
                    && target.redirect_to.is_none()
                    // Another prefix of the same host: a visitor would come
                    // back to `route` forever.
                    && target.host != route.host =>
            {
                Some(host)
            }
            DomainHost::Exact(_) | DomainHost::Wildcard(_) => None,
        }
    }

    /// The revision `rakitrad` gave the table, for the log.
    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    /// The routes, in the order `rakitrad` sent them.
    #[must_use]
    pub fn routes(&self) -> &[Route] {
        &self.routes
    }

    /// Whether `other` has the same routes in the same order, whatever its
    /// revision: the proxy keeps its table when nothing else changed.
    #[must_use]
    pub fn same_routes(&self, other: &Self) -> bool {
        self.routes == other.routes
    }
}

/// Whether a route that has a site has nothing else to go to, and strips
/// its prefix: the file's path is counted from the prefix (ADR 0020).
fn site_is_alone(route: &Route) -> bool {
    let upstreams = route.upstreams.as_slice();
    !upstreams
        .iter()
        .any(|upstream| matches!(upstream, Upstream::Site(_)))
        || (upstreams.len() == 1 && route.strip_prefix)
}

/// Whether the panel has at most one route, and that route is the panel
/// alone: no app, no redirect, nothing stripped. A route without an app is
/// no other kind (ADR 0022).
fn panel_is_alone(routes: &[Route]) -> bool {
    let goes_to_panel = |route: &Route| route.upstreams.as_slice().contains(&Upstream::Panel);
    routes.iter().filter(|route| goes_to_panel(route)).count() <= 1
        && routes.iter().all(|route| {
            let panel = goes_to_panel(route);
            let only = route.upstreams.as_slice() == [Upstream::Panel]
                && route.app_id.is_none()
                && route.redirect_to.is_none()
                && !route.strip_prefix;
            panel == route.app_id.is_none() && (!panel || only)
        })
}

/// The table as it is written, before its rules are checked.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRouteTable {
    revision: u64,
    routes: Vec<Route>,
}

impl<'de> Deserialize<'de> for RouteTable {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // The frame limit bounds the list before it is counted.
        let raw = RawRouteTable::deserialize(deserializer)?;
        Self::new(raw.revision, raw.routes).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn app() -> AppId {
        "0193a0b8-7c00-7000-8000-000000000001".parse().unwrap()
    }

    fn port(number: u16) -> Upstream {
        Upstream::Loopback(AppPort::try_from(number).unwrap())
    }

    fn route(host: &str, prefix: &str) -> Route {
        Route {
            app_id: Some(app()),
            host: host.parse().unwrap(),
            path_prefix: prefix.parse().unwrap(),
            strip_prefix: false,
            upstreams: Upstreams::try_from(vec![port(20001)]).unwrap(),
            redirect_to: None,
        }
    }

    fn redirect(host: &str, target: u16) -> Route {
        Route {
            redirect_to: Some(target),
            ..route(host, "/")
        }
    }

    fn prefix(text: &str) -> PathPrefix {
        text.parse().unwrap()
    }

    #[test]
    fn the_limits_are_valid() {
        let limits = proxy_limits();
        assert_eq!(limits.max_len(), PROXY_MAX_FRAME_LEN);
        assert_eq!(limits.timeout(), PROXY_FRAME_TIMEOUT);
    }

    #[test]
    fn a_table_has_the_documented_json_form() {
        let mut wildcard = route("*.example.com", "/api");
        wildcard.strip_prefix = true;
        wildcard.upstreams = Upstreams::default();
        let table = RouteTable::new(42, vec![route("example.com", "/"), wildcard]).unwrap();
        let request = ProxyRequest::ApplyRoutes(table);
        let json = serde_json::to_string(&request).unwrap();
        assert_eq!(
            json,
            r#"{"apply_routes":{"revision":42,"routes":[{"app_id":"0193a0b8-7c00-7000-8000-000000000001","host":"example.com","path_prefix":"/","strip_prefix":false,"upstreams":[{"loopback":20001}]},{"app_id":"0193a0b8-7c00-7000-8000-000000000001","host":"*.example.com","path_prefix":"/api","strip_prefix":true,"upstreams":[]}]}}"#
        );
        assert_eq!(
            serde_json::from_str::<ProxyRequest>(&json).unwrap(),
            request
        );
        assert_eq!(
            serde_json::to_string(&ProxyRequest::Status).unwrap(),
            r#""status""#
        );
    }

    #[test]
    fn answers_have_the_documented_json_form() {
        let cases = [
            (
                ProxyResponse::Applied {
                    revision: u64::MAX,
                    changed: true,
                },
                r#"{"applied":{"revision":18446744073709551615,"changed":true}}"#,
            ),
            (
                ProxyResponse::Status {
                    revision: None,
                    routes: 0,
                },
                r#"{"status":{"revision":null,"routes":0}}"#,
            ),
            (ProxyResponse::Failed, r#""failed""#),
        ];
        for (answer, json) in cases {
            assert_eq!(serde_json::to_string(&answer).unwrap(), json);
            assert_eq!(serde_json::from_str::<ProxyResponse>(json).unwrap(), answer);
        }
    }

    #[test]
    fn a_status_must_write_its_revision_even_when_null() {
        assert!(serde_json::from_str::<ProxyResponse>(r#"{"status":{"routes":0}}"#).is_err());
    }

    #[test]
    fn path_prefixes_keep_to_their_characters() {
        for good in [
            "/",
            "/api",
            "/a/b",
            "/A-Z_0.9~",
            "/..a",
            "/a.",
            "/.well-known",
        ] {
            assert_eq!(prefix(good).as_str(), good);
        }
        let bad = [
            ("", ParsePathPrefixError::NotAbsolute),
            ("api", ParsePathPrefixError::NotAbsolute),
            ("//", ParsePathPrefixError::EmptySegment),
            ("/api/", ParsePathPrefixError::EmptySegment),
            ("/a//b", ParsePathPrefixError::EmptySegment),
            ("/.", ParsePathPrefixError::DotSegment),
            ("/a/..", ParsePathPrefixError::DotSegment),
            ("/a/./b", ParsePathPrefixError::DotSegment),
            ("/a%2fb", ParsePathPrefixError::BadCharacter),
            ("/a b", ParsePathPrefixError::BadCharacter),
            ("/a?b", ParsePathPrefixError::BadCharacter),
            ("/caf\u{e9}", ParsePathPrefixError::BadCharacter),
            ("/a\0", ParsePathPrefixError::BadCharacter),
            ("/\u{202e}", ParsePathPrefixError::BadCharacter),
        ];
        for (text, error) in bad {
            assert_eq!(text.parse::<PathPrefix>(), Err(error), "{text:?}");
        }
    }

    #[test]
    fn a_path_prefix_is_at_most_256_bytes() {
        let longest = format!("/{}", "a".repeat(MAX_PATH_PREFIX_LEN - 1));
        assert_eq!(prefix(&longest).as_str().len(), MAX_PATH_PREFIX_LEN);
        let longer = format!("/{}", "a".repeat(MAX_PATH_PREFIX_LEN));
        assert_eq!(
            longer.parse::<PathPrefix>(),
            Err(ParsePathPrefixError::TooLong)
        );
    }

    #[test]
    fn a_prefix_matches_at_segment_boundaries_only() {
        let api = prefix("/api");
        assert_eq!(api.rest_of("/api"), Some(""));
        assert_eq!(api.rest_of("/api/"), Some("/"));
        assert_eq!(api.rest_of("/api/x/y"), Some("/x/y"));
        assert_eq!(api.rest_of("/api?q=1"), Some("?q=1"));
        assert_eq!(api.rest_of("/apix"), None);
        assert_eq!(api.rest_of("/ap"), None);
        assert_eq!(api.rest_of("/API"), None);
        assert_eq!(api.rest_of("/%61pi"), None);
        assert_eq!(api.rest_of(""), None);
        let root = PathPrefix::root();
        assert_eq!(root.rest_of("/"), Some("/"));
        assert_eq!(root.rest_of("/anything"), Some("/anything"));
        assert_eq!(root.rest_of("*"), None);
        assert_eq!(root.rest_of(""), None);
    }

    #[test]
    fn stripping_keeps_a_leading_slash() {
        let api = prefix("/api");
        assert_eq!(api.strip("/api").as_deref(), Some("/"));
        assert_eq!(api.strip("/api/x").as_deref(), Some("/x"));
        assert_eq!(api.strip("/api?q").as_deref(), Some("/?q"));
        assert_eq!(api.strip("/apix"), None);
        assert_eq!(PathPrefix::root().strip("/x").as_deref(), Some("/x"));
    }

    #[test]
    fn upstreams_are_at_most_16_and_unique() {
        let sixteen: Vec<_> = (20000..20016).map(port).collect();
        assert_eq!(
            Upstreams::try_from(sixteen.clone()).unwrap().as_slice(),
            &sixteen[..]
        );
        let seventeen: Vec<_> = (20000..20017).map(port).collect();
        assert_eq!(Upstreams::try_from(seventeen), Err(BadUpstreams));
        assert_eq!(
            Upstreams::try_from(vec![port(20000), port(20001), port(20000)]),
            Err(BadUpstreams)
        );
        assert_eq!(Upstreams::try_from(Vec::new()).unwrap().as_slice(), &[]);
        assert_eq!(Upstreams::from(port(20000)).as_slice(), &[port(20000)]);
    }

    #[test]
    fn an_upstream_is_only_an_app_port() {
        for bad in [
            r#"[{"loopback":80}]"#,
            r#"[{"loopback":19999}]"#,
            r#"[{"loopback":30000}]"#,
            r#"[{"loopback":"20000"}]"#,
            r#"[{"tcp":"10.0.0.1:20000"}]"#,
            r#"[{"loopback":20000,"host":"10.0.0.1"}]"#,
            r#"[{"loopback":20000},{"loopback":20000}]"#,
        ] {
            assert!(serde_json::from_str::<Upstreams>(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_table_has_at_most_10000_routes() {
        let routes: Vec<_> = (0..MAX_ROUTES)
            .map(|n| route(&format!("a{n}.example.com"), "/"))
            .collect();
        let mut more = routes.clone();
        assert_eq!(
            RouteTable::new(1, routes).unwrap().routes().len(),
            MAX_ROUTES
        );
        more.push(route("b.example.com", "/"));
        assert_eq!(RouteTable::new(1, more), Err(BadRouteTable::TooManyRoutes));
    }

    #[test]
    fn host_and_prefix_are_unique_together() {
        assert_eq!(
            RouteTable::new(
                1,
                vec![route("example.com", "/"), route("example.com", "/")]
            ),
            Err(BadRouteTable::DuplicateRoute)
        );
        assert_eq!(
            RouteTable::new(
                1,
                vec![route("Example.COM", "/"), route("example.com.", "/")]
            ),
            Err(BadRouteTable::DuplicateRoute)
        );
        let distinct = vec![
            route("example.com", "/"),
            route("example.com", "/api"),
            route("*.example.com", "/"),
            route("www.example.com", "/"),
        ];
        assert_eq!(RouteTable::new(7, distinct).unwrap().revision(), 7);
    }

    #[test]
    fn a_route_redirects_to_a_hostname_of_its_app() {
        let routes = vec![
            redirect("www.example.com", 1),
            route("example.com", "/"),
            redirect("*.example.org", 1),
        ];
        let table = RouteTable::new(1, routes).unwrap();
        let targets: Vec<_> = table
            .routes()
            .iter()
            .map(|route| table.redirect_target(route).map(Hostname::as_str))
            .collect();

        assert_eq!(targets, [Some("example.com"), None, Some("example.com")]);
        let json = serde_json::to_string(&table).unwrap();
        assert!(json.contains(r#""upstreams":[{"loopback":20001}],"redirect_to":1}"#));
        assert_eq!(serde_json::from_str::<RouteTable>(&json).unwrap(), table);
    }

    #[test]
    fn a_route_redirects_nowhere_else() {
        let other_app = Route {
            app_id: Some("0193a0b8-7c00-7000-8000-000000000002".parse().unwrap()),
            ..route("b.test", "/")
        };
        for (what, routes) in [
            ("itself", vec![redirect("a.test", 0)]),
            (
                "its own host",
                vec![redirect("a.test", 1), route("a.test", "/b")],
            ),
            (
                "past the end",
                vec![redirect("a.test", 2), route("b.test", "/")],
            ),
            (
                "another redirect",
                vec![
                    redirect("a.test", 1),
                    redirect("b.test", 2),
                    route("c.test", "/"),
                ],
            ),
            (
                "a wildcard",
                vec![redirect("a.test", 1), route("*.b.test", "/")],
            ),
            ("another app", vec![redirect("a.test", 1), other_app]),
        ] {
            assert_eq!(
                RouteTable::new(1, routes.clone()),
                Err(BadRouteTable::BadRedirect),
                "{what}"
            );
            let json = serde_json::json!({"revision": 1, "routes": routes});
            assert!(
                serde_json::from_value::<RouteTable>(json).is_err(),
                "{what}"
            );
        }
    }

    #[test]
    fn a_table_from_json_is_checked_like_a_built_one() {
        let one = r#"{"app_id":"0193a0b8-7c00-7000-8000-000000000001","host":"example.com","path_prefix":"/","strip_prefix":false,"upstreams":[]}"#;
        let duplicate = format!(r#"{{"revision":1,"routes":[{one},{one}]}}"#);
        assert!(serde_json::from_str::<RouteTable>(&duplicate).is_err());
        let fine = format!(r#"{{"revision":1,"routes":[{one}]}}"#);
        assert_eq!(
            serde_json::from_str::<RouteTable>(&fine)
                .unwrap()
                .routes()
                .len(),
            1
        );
        for bad in [
            r#"{"revision":1}"#.to_owned(),
            r#"{"routes":[]}"#.to_owned(),
            r#"{"revision":-1,"routes":[]}"#.to_owned(),
            r#"{"revision":1,"routes":[],"extra":0}"#.to_owned(),
            format!(
                r#"{{"revision":1,"routes":[{}]}}"#,
                one.replace("example.com", "10.0.0.1")
            ),
            format!(
                r#"{{"revision":1,"routes":[{}]}}"#,
                one.replace(r#""/""#, r#""/a/""#)
            ),
            format!(
                r#"{{"revision":1,"routes":[{}]}}"#,
                one.replace("false", "0")
            ),
            format!(
                r#"{{"revision":1,"routes":[{}]}}"#,
                one.replace('}', r#","x":1}"#)
            ),
            format!(
                r#"{{"revision":1,"routes":[{}]}}"#,
                one.replace(r#""strip_prefix":false,"#, "")
            ),
            format!(
                r#"{{"revision":1,"routes":[{}]}}"#,
                one.replace("[]", r#"[],"redirect_to":"example.com""#)
            ),
            format!(
                r#"{{"revision":1,"routes":[{}]}}"#,
                one.replace("[]", r#"[],"redirect_to":65536"#)
            ),
        ] {
            assert!(serde_json::from_str::<RouteTable>(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn same_routes_ignores_the_revision_only() {
        let a = RouteTable::new(1, vec![route("example.com", "/")]).unwrap();
        let b = RouteTable::new(2, vec![route("example.com", "/")]).unwrap();
        let c = RouteTable::new(1, vec![route("example.org", "/")]).unwrap();
        assert!(a.same_routes(&b));
        assert!(!a.same_routes(&c));
    }

    const RELEASE: &str = "0193a0b8-7c00-7000-8000-0000000000aa";

    fn site() -> Upstream {
        Upstream::Site(RELEASE.parse().unwrap())
    }

    fn site_route(host: &str, prefix: &str, strip: bool, upstreams: Vec<Upstream>) -> Route {
        Route {
            strip_prefix: strip,
            upstreams: Upstreams::try_from(upstreams).unwrap(),
            ..route(host, prefix)
        }
    }

    fn panel_route(host: &str) -> Route {
        Route {
            app_id: None,
            upstreams: Upstreams::from(Upstream::Panel),
            ..route(host, "/")
        }
    }

    #[test]
    fn the_panel_route_has_no_app_and_the_documented_json_form() {
        let table = RouteTable::new(1, vec![panel_route("panel.example")]).unwrap();
        let json = serde_json::to_string(&table).unwrap();
        assert!(json.contains(r#""upstreams":["panel"]"#), "{json}");
        assert!(!json.contains("app_id"), "{json}");
        assert_eq!(serde_json::from_str::<RouteTable>(&json).unwrap(), table);
    }

    #[test]
    fn the_panel_has_one_route_that_is_the_panel_alone() {
        let with_app = Route {
            app_id: Some(app()),
            ..panel_route("panel.example")
        };
        let beside_port = Route {
            upstreams: Upstreams::try_from(vec![Upstream::Panel, port(20001)]).unwrap(),
            ..panel_route("panel.example")
        };
        let stripped = Route {
            strip_prefix: true,
            ..panel_route("panel.example")
        };
        let redirecting = Route {
            redirect_to: Some(1),
            ..panel_route("panel.example")
        };
        // No app and not the panel: nothing to log it under.
        let appless_port = Route {
            app_id: None,
            ..route("a.example", "/")
        };
        let apps_panel = Route {
            upstreams: Upstreams::from(Upstream::Panel),
            ..route("a.example", "/")
        };
        for routes in [
            vec![with_app],
            vec![beside_port],
            vec![stripped],
            vec![redirecting, route("a.example", "/")],
            vec![appless_port],
            vec![apps_panel],
            vec![panel_route("panel.example"), panel_route("other.example")],
        ] {
            assert_eq!(
                RouteTable::new(1, routes).unwrap_err(),
                BadRouteTable::BadPanel
            );
        }
        assert!(
            RouteTable::new(
                1,
                vec![panel_route("panel.example"), route("a.example", "/")]
            )
            .is_ok()
        );
    }

    #[test]
    fn a_redirect_never_leads_to_the_panel() {
        let routes = vec![panel_route("panel.example"), redirect("www.example.com", 0)];
        assert_eq!(
            RouteTable::new(1, routes).unwrap_err(),
            BadRouteTable::BadRedirect
        );
    }

    #[test]
    fn a_site_has_the_documented_json_form() {
        let table =
            RouteTable::new(1, vec![site_route("example.com", "/", true, vec![site()])]).unwrap();
        let json = serde_json::to_string(&table).unwrap();
        assert!(json.contains(&format!(r#""upstreams":[{{"site":"{RELEASE}"}}]"#)));
        assert_eq!(serde_json::from_str::<RouteTable>(&json).unwrap(), table);
    }

    #[test]
    fn a_site_is_the_only_upstream_of_its_route_and_strips_the_prefix() {
        let good = site_route("a.example", "/docs", true, vec![site()]);
        // A site next to a port, or next to another site: the proxy would
        // have to choose between a directory and an app.
        let other: Upstream =
            Upstream::Site("0193a0b8-7c00-7000-8000-0000000000ab".parse().unwrap());
        for upstreams in [
            vec![site(), port(20001)],
            vec![port(20001), site()],
            vec![site(), other],
        ] {
            let bad = site_route("b.example", "/", true, upstreams);
            assert_eq!(
                RouteTable::new(1, vec![bad]).unwrap_err(),
                BadRouteTable::BadSite
            );
        }
        // The path of a file is counted from the prefix.
        let unstripped = site_route("c.example", "/", false, vec![site()]);
        assert_eq!(
            RouteTable::new(1, vec![good.clone(), unstripped]).unwrap_err(),
            BadRouteTable::BadSite
        );
        // A route to ports is free to keep its prefix, and a route without
        // upstreams has no site.
        let ports = site_route("d.example", "/", false, vec![port(20001), port(20002)]);
        let none = site_route("e.example", "/", false, vec![]);
        assert!(RouteTable::new(1, vec![good, ports, none]).is_ok());
    }

    #[test]
    fn a_site_that_is_not_a_release_id_is_refused() {
        for text in [r#"{"site":"x"}"#, r#"{"site":20001}"#, r#"{"site":""}"#] {
            assert!(serde_json::from_str::<Upstream>(text).is_err(), "{text}");
        }
    }

    #[test]
    fn messages_never_repeat_the_input() {
        let secret = "/s3cr3t%";
        let error = secret.parse::<PathPrefix>().unwrap_err().to_string();
        assert!(!error.contains("s3cr3t"));
        assert_eq!(format!("{:?}", prefix("/a")), r#"PathPrefix("/a")"#);
        assert_eq!(prefix("/a").to_string(), "/a");
    }

    proptest! {
        #[test]
        fn a_valid_prefix_reads_back_as_itself(segments in proptest::collection::vec("[a-zA-Z0-9_~-][a-zA-Z0-9._~-]{0,8}", 0..8)) {
            let text = format!("/{}", segments.join("/"));
            let parsed: PathPrefix = text.parse().unwrap();
            prop_assert_eq!(parsed.as_str(), text.as_str());
            let json = serde_json::to_string(&parsed).unwrap();
            prop_assert_eq!(serde_json::from_str::<PathPrefix>(&json).unwrap(), parsed);
        }

        #[test]
        fn stripped_paths_always_start_with_a_slash(path in "/[a-z/?]{0,12}") {
            if let Some(stripped) = prefix("/a").strip(&path) {
                prop_assert!(stripped.starts_with('/'));
            }
        }
    }
}
