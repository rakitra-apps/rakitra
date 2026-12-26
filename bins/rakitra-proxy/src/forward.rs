//! Forwarding a visitor's request to the app it is routed to (ADR 0017,
//! "Penerusan").

use std::collections::HashMap;
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;

use http_body_util::Full;
use hyper::body::{Body, Bytes, Frame, Incoming, SizeHint};
use hyper::header::{self, HeaderMap, HeaderName, HeaderValue};
use hyper::http::uri::PathAndQuery;
use hyper::{Method, Request, Response, StatusCode, Uri, Version};
use rakitra_core::ReleaseId;
use rakitra_core::{DomainHost, Hostname};
use rakitra_ipc::proxy::{Route, Upstream};
use rustls::pki_types::UnixTime;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::Instant;
use tracing::{debug, warn};

use crate::address::{Addresses, Place};
use crate::certs::{self, Certificates};
use crate::challenges;
use crate::conn::{Limits, Working};
use crate::http2::Held;
use crate::route::{Found, request_host, request_port};
use crate::screen;
use crate::site::{FileBody, Refused, Served, Sites, Wants};
use crate::table::Routes;
use crate::upstream::{Cut, Failure, Lease, Pool, Target};
use crate::websocket;

/// Headers that describe one hop, never passed on (RFC 9110, 7.6.1), plus
/// the old `Keep-Alive` and `Proxy-Connection`.
const HOP_BY_HOP: [HeaderName; 7] = [
    header::CONNECTION,
    HeaderName::from_static("keep-alive"),
    HeaderName::from_static("proxy-connection"),
    header::TE,
    header::TRAILER,
    header::TRANSFER_ENCODING,
    header::UPGRADE,
];

const X_FORWARDED_FOR: HeaderName = HeaderName::from_static("x-forwarded-for");
const X_FORWARDED_HOST: HeaderName = HeaderName::from_static("x-forwarded-host");
const X_FORWARDED_PROTO: HeaderName = HeaderName::from_static("x-forwarded-proto");
const X_REAL_IP: HeaderName = HeaderName::from_static("x-real-ip");

/// What an answer says unless the app said something else: a browser is
/// not to guess at types, and tells other sites no more than where a
/// visitor came from.
const DEFAULT_HEADERS: [(HeaderName, HeaderValue); 2] = [
    (
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    ),
    (
        header::REFERRER_POLICY,
        HeaderValue::from_static("strict-origin-when-cross-origin"),
    ),
];

/// A year of HTTPS only, for the host itself and not those under it.
const HSTS: HeaderValue = HeaderValue::from_static("max-age=31536000");

/// Whether an answer with `status` gets the headers an app left out. Not a
/// 304: a browser updates the page it kept with its headers, and apps send
/// theirs with that page only.
fn takes_defaults(status: StatusCode) -> bool {
    !matches!(
        status,
        StatusCode::SWITCHING_PROTOCOLS | StatusCode::NOT_MODIFIED
    )
}

/// Why a request does not reach its app.
enum Turned {
    /// It gets a page of the proxy with this status.
    Away(StatusCode),
    /// The visitor is to ask at this address instead.
    To(HeaderValue),
}

impl From<StatusCode> for Turned {
    fn from(status: StatusCode) -> Self {
        Self::Away(status)
    }
}

/// What a request is answered with, before the proxy's own headers.
enum Forwarded {
    /// What an app answered, and the lease on its connection.
    App(Response<Incoming>, Lease),
    /// A file of a static site: the release, what the target holds after the
    /// route's prefix, the method, and the target itself.
    Site(ReleaseId, String, Method, String, Wants),
}

/// Who sends the requests on one connection.
#[derive(Debug, Clone)]
pub(crate) struct Visitor {
    pub(crate) peer: IpAddr,
    /// On a TLS connection, the domain whose certificate it was made with.
    pub(crate) secure: Option<Arc<DomainHost>>,
}

impl Visitor {
    /// Whether requests to `host` belong on this connection. One made for
    /// another domain's certificate may not be used for `host`: the visitor
    /// never saw proof that `host` is served here (ADR 0018).
    fn may_ask_for(&self, host: Option<&Hostname>) -> bool {
        self.secure
            .as_ref()
            .is_none_or(|domain| host.is_some_and(|host| certs::covers(domain, host)))
    }

    /// The `X-Forwarded-Proto` of the requests.
    const fn proto(&self) -> &'static str {
        if self.secure.is_some() {
            "https"
        } else {
            "http"
        }
    }
}

/// Answers visitors' requests from the route table in use.
#[derive(Debug)]
pub(crate) struct Forwarder {
    routes: Arc<Routes>,
    /// The certificates visitors are served with, if HTTPS is served.
    https: Option<Arc<Certificates>>,
    pool: Pool,
    warnings: Warnings,
    /// The places for tunnels: one is held for as long as a tunnel runs.
    tunnels: Arc<Semaphore>,
    /// Warns that the places for tunnels are taken.
    tunnels_full: Sparingly,
    requests: Requests,
    /// How many tunnels may be open at once.
    tunnels_max: usize,
    /// How many bytes a request body may have.
    body_max: u64,
    /// The bytes of answers over HTTP/2 that wait for their visitors.
    held: Arc<Held>,
    /// The static sites. Without them a route to one is a 503.
    sites: Option<Sites>,
    /// Warns that a site cannot be read.
    sites_unavailable: Sparingly,
    /// rakitrad's `agent.sock`, where workers' connections go (ADR 0027).
    agent: Option<std::path::PathBuf>,
}

impl Forwarder {
    pub(crate) fn new(
        routes: Arc<Routes>,
        https: Option<Arc<Certificates>>,
        limits: Limits,
    ) -> Self {
        Self {
            routes,
            https,
            pool: Pool::new(limits),
            warnings: Warnings::default(),
            tunnels: Arc::new(Semaphore::new(limits.tunnels)),
            tunnels_full: Sparingly::default(),
            requests: Requests::new(limits),
            tunnels_max: limits.tunnels,
            body_max: limits.body,
            held: Arc::new(Held::new(limits.held)),
            sites: None,
            sites_unavailable: Sparingly::default(),
            agent: None,
        }
    }

    /// Hands the connections of workers to the socket at `path`.
    pub(crate) fn with_agent(mut self, path: std::path::PathBuf) -> Self {
        self.agent = Some(path);
        self
    }

    /// Where the connections of workers go, if anywhere.
    pub(crate) fn agent_socket(&self) -> Option<&std::path::Path> {
        self.agent.as_deref()
    }

    /// Sends the panel's requests to the socket at `path` (ADR 0022).
    pub(crate) fn with_panel(mut self, path: std::path::PathBuf) -> Self {
        self.pool = self.pool.with_panel(path);
        self
    }

    /// Serves the static sites of `sites`.
    pub(crate) fn with_sites(mut self, sites: Sites) -> Self {
        self.sites = Some(sites);
        self
    }

    /// The upstream connections kept for reuse.
    pub(crate) const fn pool(&self) -> &Pool {
        &self.pool
    }

    /// The bytes of answers over HTTP/2 that wait for their visitors.
    pub(crate) const fn held(&self) -> &Arc<Held> {
        &self.held
    }

    /// Answers `request` from `visitor`. `working` keeps the
    /// client's connection busy until the response body is done. A
    /// WebSocket the app accepts becomes a tunnel on the connection.
    pub(crate) async fn handle(
        &self,
        request: Request<Incoming>,
        visitor: &Visitor,
        working: Working,
    ) -> Response<Reply> {
        let mut response = self.answer(request, visitor, working).await;
        if takes_defaults(response.status()) {
            for (name, value) in DEFAULT_HEADERS {
                response.headers_mut().entry(name).or_insert(value);
            }
        }
        response
    }

    /// Tells the visitor's browser to open `host` over HTTPS only, if it
    /// did so just now with a valid certificate and `response` says nothing
    /// about it. Not for the proxy's own error pages: those would undo the
    /// `max-age=0` of an app that wants its host open over HTTP again.
    fn stay_on_https(&self, response: &mut Response<Reply>, host: &HeaderValue, visitor: &Visitor) {
        let secure = visitor.secure.is_some()
            && host
                .to_str()
                .ok()
                .and_then(request_host)
                .is_some_and(|host| self.opens_securely(&host));
        if secure && takes_defaults(response.status()) {
            response
                .headers_mut()
                .entry(header::STRICT_TRANSPORT_SECURITY)
                .or_insert(HSTS);
        }
    }

    /// Whether `host` can be opened over HTTPS now.
    fn opens_securely(&self, host: &Hostname) -> bool {
        self.https
            .as_ref()
            .is_some_and(|certificates| certificates.valid_for(host, UnixTime::now()))
    }

    /// Where a request for `host`, `port` and `target` that found `found` is
    /// to go instead, if anywhere. The scheme is the final one, so that a
    /// visitor moves once, and never from HTTPS to HTTP: while the other
    /// host has no valid certificate, a request over HTTPS stays. HTTP stays
    /// on its port, and the public port for HTTPS is 443.
    fn elsewhere(
        &self,
        found: &Found<'_>,
        host: &Hostname,
        port: Option<u16>,
        target: &str,
        secure: bool,
    ) -> Option<String> {
        let to = match found.redirect_to {
            Some(other) => other,
            None if secure => return None,
            None => host,
        };
        let to_host = to.as_str();
        if self.opens_securely(to) {
            Some(format!("https://{to_host}{target}"))
        } else if found.redirect_to.is_some() && !secure {
            // No HTTP is served on 443: that port came from something in
            // front of the proxy. And 80 goes without saying.
            let port = port
                .filter(|port| !matches!(port, 80 | 443))
                .map_or_else(String::new, |port| format!(":{port}"));
            Some(format!("http://{to_host}{port}{target}"))
        } else {
            None
        }
    }

    async fn answer(
        &self,
        mut request: Request<Incoming>,
        visitor: &Visitor,
        working: Working,
    ) -> Response<Reply> {
        let Some(slot) = self.requests.enter(visitor.peer) else {
            return overloaded(working);
        };
        working.hold(slot);
        let host = match screen::check(request.method(), request.uri(), request.headers()) {
            Ok(host) => host.clone(),
            Err(refusal) => {
                debug!(reason = refusal.reason, "refused a request");
                return refuse(refusal.status, working);
            }
        };
        if let Some(answer) = self.validation(&request, &host, visitor, &working) {
            return answer;
        }
        // The length the visitor announced; a chunked body has none, and
        // is counted on its way to the app.
        if request.body().size_hint().lower() > self.body_max {
            debug!("refused a request whose body is too large");
            return refuse(StatusCode::PAYLOAD_TOO_LARGE, working);
        }
        let upgrade = if websocket::requested(&request) {
            let Ok(place) = Arc::clone(&self.tunnels).try_acquire_owned() else {
                self.warn_full();
                return page(StatusCode::SERVICE_UNAVAILABLE, working);
            };
            Some((hyper::upgrade::on(&mut request), place))
        } else {
            None
        };
        match self
            .forward(request, &host, visitor, upgrade.is_some(), &working)
            .await
        {
            Ok(Forwarded::Site(release, rest, method, target, wants)) => {
                let mut response = self
                    .site(release, &rest, &method, &target, &wants, working)
                    .await;
                self.stay_on_https(&mut response, &host, visitor);
                response
            }
            Ok(Forwarded::App(mut response, lease))
                if response.status() == StatusCode::SWITCHING_PROTOCOLS =>
            {
                let Some((visitor, place)) =
                    upgrade.filter(|_| websocket::accepted(response.headers()))
                else {
                    debug!("an app switched protocols without a WebSocket asked for");
                    return page(StatusCode::BAD_GATEWAY, working);
                };
                let app = hyper::upgrade::on(&mut response);
                let (mut parts, _) = response.into_parts();
                strip_hop_by_hop(&mut parts.headers);
                websocket::mark(&mut parts.headers);
                working.tunnel(websocket::tunnel(visitor, app, lease, place));
                Response::from_parts(parts, Reply::empty(working))
            }
            Ok(Forwarded::App(response, lease)) => {
                let (parts, body) = response.into_parts();
                let mut response =
                    Response::from_parts(parts, Reply::upstream(body, lease, working));
                strip_hop_by_hop(response.headers_mut());
                self.stay_on_https(&mut response, &host, visitor);
                response
            }
            // The rest of the body is still on the way.
            Err(Turned::Away(
                status @ (StatusCode::BAD_REQUEST
                | StatusCode::REQUEST_TIMEOUT
                | StatusCode::PAYLOAD_TOO_LARGE),
            )) => refuse(status, working),
            Err(Turned::Away(status)) => page(status, working),
            Err(Turned::To(location)) => {
                let mut response = page(StatusCode::PERMANENT_REDIRECT, working);
                response.headers_mut().insert(header::LOCATION, location);
                // Browsers keep a 308 for good unless told otherwise, and
                // where this one goes changes with the domains.
                response
                    .headers_mut()
                    .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
                self.stay_on_https(&mut response, &host, visitor);
                response
            }
        }
    }

    /// The answer to an HTTP-01 validation (ADR 0019), if `request` is one
    /// for a challenge in force. It is asked before routes and redirects, so
    /// a domain that sends visitors to HTTPS or elsewhere can still be
    /// validated. Only over plain HTTP, and only GET and HEAD.
    fn validation(
        &self,
        request: &Request<Incoming>,
        host: &HeaderValue,
        visitor: &Visitor,
        working: &Working,
    ) -> Option<Response<Reply>> {
        if visitor.secure.is_some() || !matches!(*request.method(), Method::GET | Method::HEAD) {
            return None;
        }
        let token = request.uri().path().strip_prefix(challenges::HTTP_PATH)?;
        let host = host.to_str().ok().and_then(request_host)?;
        let page = self.https.as_ref()?.challenges().page(&host, token)?;
        let mut response = Response::new(Reply::owned(page, working.clone()));
        response.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/octet-stream"),
        );
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        Some(response)
    }

    /// The answer for a file of a static site (ADR 0020): GET and HEAD
    /// only, a file or a page of the proxy.
    async fn site(
        &self,
        release: ReleaseId,
        rest: &str,
        method: &Method,
        target: &str,
        wants: &Wants,
        working: Working,
    ) -> Response<Reply> {
        let head = match *method {
            Method::GET => false,
            Method::HEAD => true,
            _ => {
                let mut response = page(StatusCode::METHOD_NOT_ALLOWED, working);
                response
                    .headers_mut()
                    .insert(header::ALLOW, HeaderValue::from_static("GET, HEAD"));
                return response;
            }
        };
        let Some(sites) = &self.sites else {
            return page(StatusCode::SERVICE_UNAVAILABLE, working);
        };
        match sites.serve(release, head, rest, wants).await {
            Ok(served) => answer_with(served, StatusCode::OK, working),
            Err(Refused::NotFound) => match sites.not_found(release, head, wants).await {
                // The site's own page, which is never kept: it is for a
                // path that may be there tomorrow.
                Some(served) => {
                    let mut response = answer_with(served, StatusCode::NOT_FOUND, working);
                    let headers = response.headers_mut();
                    headers.remove(header::ETAG);
                    headers.remove(header::LAST_MODIFIED);
                    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
                    response
                }
                None => page(StatusCode::NOT_FOUND, working),
            },
            Err(Refused::Unavailable) => {
                if self.sites_unavailable.may() {
                    warn!(%release, "a static site cannot be read; it is answered with 503");
                }
                page(StatusCode::SERVICE_UNAVAILABLE, working)
            }
            Err(Refused::Slash) => {
                let path = target.split_once('?').map_or(target, |(path, _)| path);
                let query = target.get(path.len()..).unwrap_or_default();
                // A target hyper accepted is a valid header value; one that
                // is not has nowhere to send the visitor.
                let Ok(location) = HeaderValue::try_from(format!("{path}/{query}")) else {
                    return page(StatusCode::NOT_FOUND, working);
                };
                let mut response = page(StatusCode::PERMANENT_REDIRECT, working);
                response.headers_mut().insert(header::LOCATION, location);
                response
                    .headers_mut()
                    .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
                response
            }
        }
    }

    /// Warns that the WebSocket limit is reached, at most once a minute,
    /// so a flood of upgrades does not become a flood of log lines.
    fn warn_full(&self) {
        if self.tunnels_full.may() {
            warn!(
                max_websockets = self.tunnels_max,
                "WebSocket limit reached; new WebSockets are refused"
            );
        } else {
            debug!("WebSocket limit reached; a WebSocket was refused");
        }
    }

    async fn forward(
        &self,
        request: Request<Incoming>,
        host: &HeaderValue,
        visitor: &Visitor,
        websocket: bool,
        working: &Working,
    ) -> Result<Forwarded, Turned> {
        let hostname = host.to_str().ok().and_then(request_host);
        if !visitor.may_ask_for(hostname.as_ref()) {
            return Err(StatusCode::MISDIRECTED_REQUEST.into());
        }
        let router = self
            .routes
            .router()
            .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
        let target = request
            .uri()
            .path_and_query()
            .map(PathAndQuery::as_str)
            .ok_or(StatusCode::NOT_FOUND)?;
        let hostname = hostname.ok_or(StatusCode::NOT_FOUND)?;
        let found = router
            .find(&hostname, target)
            .ok_or(StatusCode::NOT_FOUND)?;
        let port = host.to_str().ok().and_then(request_port);
        let secure = visitor.secure.is_some();
        if let Some(location) = self.elsewhere(&found, &hostname, port, target, secure) {
            return Err(
                HeaderValue::try_from(location).map_or(StatusCode::BAD_REQUEST.into(), Turned::To)
            );
        }
        let target = match found.upstream.ok_or(StatusCode::SERVICE_UNAVAILABLE)? {
            Upstream::Loopback(port) => Target::App(port.get()),
            // Plain HTTP never reaches the panel: the visitor moves to HTTPS.
            Upstream::Panel if !secure => {
                return Err(HeaderValue::try_from(format!("https://{hostname}{target}"))
                    .map_or(StatusCode::BAD_REQUEST.into(), Turned::To));
            }
            Upstream::Panel => Target::Panel,
            Upstream::Site(release) => {
                let rest = found.route.path_prefix.rest_of(target).unwrap_or_default();
                return Ok(Forwarded::Site(
                    release,
                    rest.to_owned(),
                    request.method().clone(),
                    target.to_owned(),
                    wants(request.headers()),
                ));
            }
        };
        let outgoing = outgoing(request, found.route, host, visitor, websocket)?;
        self.pool
            .send(target, outgoing, working)
            .await
            .map(|(response, lease)| Forwarded::App(response, lease))
            .map_err(|failure| {
                let port = target.port();
                let app = found
                    .route
                    .app_id
                    .map_or_else(|| "panel".to_owned(), |id| id.to_string());
                let status = match failure {
                    Failure::Visitor(cut) => {
                        debug!(app = %app, port, error = %failure, "a request body did not arrive whole");
                        return Turned::Away(match cut {
                            Cut::BrokenOff => StatusCode::BAD_REQUEST,
                            Cut::TooLarge => StatusCode::PAYLOAD_TOO_LARGE,
                            Cut::TooSlow => StatusCode::REQUEST_TIMEOUT,
                        });
                    }
                    Failure::Timeout(_) => StatusCode::GATEWAY_TIMEOUT,
                    Failure::Connect(_) | Failure::Exchange(_) => StatusCode::BAD_GATEWAY,
                };
                if self.warnings.allow(port) {
                    warn!(app = %app, port, error = %failure, "the app did not answer");
                } else {
                    debug!(app = %app, port, error = %failure, "the app did not answer");
                }
                status.into()
            })
    }
}

/// How often each limit may be warned about.
const FULL_WARNING_EVERY: Duration = Duration::from_secs(60);

/// When a limit was last warned about.
#[derive(Debug, Default)]
struct Sparingly(Mutex<Option<Instant>>);

impl Sparingly {
    /// Whether the limit may be warned about now; if so, it is.
    fn may(&self) -> bool {
        let mut since = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let may = since.is_none_or(|at| at.elapsed() >= FULL_WARNING_EVERY);
        if may {
            *since = Some(Instant::now());
        }
        may
    }
}

/// The places for requests that run at once. HTTP/2 puts many on one
/// connection, so the limit on connections does not bound them (ADR 0018).
#[derive(Debug)]
struct Requests {
    places: Arc<Semaphore>,
    addresses: Arc<Addresses>,
    full: Sparingly,
}

/// A running request's place: one of all, and one of its address.
#[derive(Debug)]
pub(crate) struct Slot {
    _one: OwnedSemaphorePermit,
    _place: Place,
}

impl Requests {
    fn new(limits: Limits) -> Self {
        Self {
            places: Arc::new(Semaphore::new(limits.requests)),
            addresses: Arc::new(Addresses::new(limits.per_address)),
            full: Sparingly::default(),
        }
    }

    /// A place for a request from `peer`, if one is left.
    fn enter(&self, peer: IpAddr) -> Option<Slot> {
        let slot = Arc::clone(&self.places)
            .try_acquire_owned()
            .ok()
            .zip(self.addresses.enter(peer))
            .map(|(one, place)| Slot {
                _one: one,
                _place: place,
            });
        if slot.is_none() {
            if self.full.may() {
                warn!("too many requests at once; new ones are refused");
            } else {
                debug!("too many requests at once; one was refused");
            }
        }
        slot
    }
}

/// How often an app's failures may be logged as warnings; the others go
/// to the debug log, so visitors cannot flood the journal.
const WARNING_EVERY: Duration = Duration::from_secs(10);

/// The ports whose failure was last warned about, and when.
#[derive(Debug, Default)]
struct Warnings {
    last: Mutex<HashMap<u16, Instant>>,
}

impl Warnings {
    /// Whether a failure of the app on `port` may be warned about now.
    fn allow(&self, port: u16) -> bool {
        // A panic aborts the release build, so the lock is never poisoned
        // there; in tests the map inside is still whole.
        let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
        // Only ports warned about within the window are kept.
        last.retain(|_, at| at.elapsed() < WARNING_EVERY);
        if last.contains_key(&port) {
            return false;
        }
        last.insert(port, Instant::now());
        true
    }
}

/// `request` as it goes to the app: origin-form target, the prefix cut when
/// the route says so, hop-by-hop and forgeable headers replaced by the
/// proxy's own. Only a WebSocket keeps asking for an upgrade.
fn outgoing(
    request: Request<Incoming>,
    route: &Route,
    host: &HeaderValue,
    visitor: &Visitor,
    websocket: bool,
) -> Result<Request<Incoming>, StatusCode> {
    let (mut parts, body) = request.into_parts();
    let target = parts.uri.path_and_query().map_or("/", PathAndQuery::as_str);
    let target = if route.strip_prefix {
        route
            .path_prefix
            .strip(target)
            .unwrap_or_else(|| target.to_owned())
    } else {
        target.to_owned()
    };
    parts.uri = Uri::try_from(target).map_err(|_| StatusCode::BAD_REQUEST)?;
    let headers = &mut parts.headers;
    if parts.version == Version::HTTP_2 {
        join_cookies(headers);
    }
    parts.version = Version::HTTP_11;
    strip_hop_by_hop(headers);
    screen::drop_forgeable(headers);
    if websocket {
        websocket::mark(headers);
    }
    // hyper would send a body of unknown length as none with a GET or HEAD.
    if !body.is_end_stream() && !headers.contains_key(header::CONTENT_LENGTH) {
        headers.insert(
            header::TRANSFER_ENCODING,
            HeaderValue::from_static("chunked"),
        );
    }
    let peer = peer_text(visitor.peer);
    headers.insert(X_FORWARDED_FOR, peer.clone());
    headers.insert(X_REAL_IP, peer);
    headers.insert(X_FORWARDED_HOST, host.clone());
    headers.insert(X_FORWARDED_PROTO, HeaderValue::from_static(visitor.proto()));
    Ok(Request::from_parts(parts, body))
}

/// One `Cookie` header out of the several HTTP/2 may split it into (RFC
/// 9113, 8.2.3).
fn join_cookies(headers: &mut HeaderMap) {
    let cookies: Vec<&[u8]> = headers
        .get_all(header::COOKIE)
        .iter()
        .map(HeaderValue::as_bytes)
        .collect();
    if let [_, _, ..] = cookies.as_slice()
        // Header values joined by one are a header value.
        && let Ok(cookie) = HeaderValue::from_bytes(&cookies.join(b"; ".as_slice()))
    {
        headers.insert(header::COOKIE, cookie);
    }
}

/// An IP address as header text.
fn peer_text(peer: IpAddr) -> HeaderValue {
    // An IP address is ASCII digits, dots, colons and hex letters.
    HeaderValue::try_from(peer.to_string()).unwrap_or_else(|_| HeaderValue::from_static("unknown"))
}

/// Removes the hop-by-hop headers, and those `Connection` names.
fn strip_hop_by_hop(headers: &mut HeaderMap) {
    let named: Vec<HeaderName> = screen::connection_names(headers).collect();
    for name in named.into_iter().chain(HOP_BY_HOP) {
        headers.remove(name);
    }
}

/// A page that ends the connection: what follows on it is not to be read as
/// a request, since the visitor, or a proxy in front, may see this one end
/// elsewhere.
fn refuse(status: StatusCode, working: Working) -> Response<Reply> {
    let mut response = page(status, working);
    response
        .headers_mut()
        .insert(header::CONNECTION, HeaderValue::from_static("close"));
    response
}

/// Refuses a request there is no place for. On an HTTP/2 stream without a
/// page: a visitor who does not read it would keep the stream, and nothing
/// bounds how many of those there are over all connections.
fn overloaded(working: Working) -> Response<Reply> {
    let status = StatusCode::SERVICE_UNAVAILABLE;
    if !working.is_stream() {
        return page(status, working);
    }
    let mut response = Response::new(Reply::empty(working));
    *response.status_mut() = status;
    response
}

/// The short page the proxy answers with itself: the same for every host,
/// naming no route and no upstream.
fn page(status: StatusCode, working: Working) -> Response<Reply> {
    let text = match status {
        StatusCode::PERMANENT_REDIRECT => "308 Permanent Redirect\n",
        StatusCode::BAD_REQUEST => "400 Bad Request\n",
        StatusCode::NOT_FOUND => "404 Not Found\n",
        StatusCode::METHOD_NOT_ALLOWED => "405 Method Not Allowed\n",
        StatusCode::REQUEST_TIMEOUT => "408 Request Timeout\n",
        StatusCode::PAYLOAD_TOO_LARGE => "413 Content Too Large\n",
        StatusCode::MISDIRECTED_REQUEST => "421 Misdirected Request\n",
        StatusCode::NOT_IMPLEMENTED => "501 Not Implemented\n",
        StatusCode::BAD_GATEWAY => "502 Bad Gateway\n",
        StatusCode::GATEWAY_TIMEOUT => "504 Gateway Timeout\n",
        _ => "503 Service Unavailable\n",
    };
    let mut response = Response::new(Reply::page(text, working));
    *response.status_mut() = status;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    response
}

/// What the headers of a request say about the file wanted. Lines that
/// come twice are read as one list.
fn wants(headers: &HeaderMap) -> Wants {
    let read = |name: HeaderName| {
        let mut lines = headers.get_all(name).iter().filter_map(|v| v.to_str().ok());
        let first = lines.next()?;
        Some(lines.fold(first.to_owned(), |all, line| format!("{all}, {line}")))
    };
    Wants {
        accept_encoding: read(header::ACCEPT_ENCODING),
        if_none_match: read(header::IF_NONE_MATCH),
        if_modified_since: read(header::IF_MODIFIED_SINCE),
    }
}

/// The answer for a file of a site: the file, or 304 when the visitor has
/// it already.
fn answer_with(served: Served, status: StatusCode, working: Working) -> Response<Reply> {
    let mut response = Response::new(Reply::file(served.body, working));
    *response.status_mut() = if served.not_modified {
        StatusCode::NOT_MODIFIED
    } else {
        status
    };
    let headers = response.headers_mut();
    if !served.not_modified {
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static(served.content_type),
        );
        headers.insert(header::CONTENT_LENGTH, HeaderValue::from(served.length));
        headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("none"));
        if let Some(encoding) = served.encoding {
            headers.insert(header::CONTENT_ENCODING, HeaderValue::from_static(encoding));
        }
    }
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(served.cache_control),
    );
    if served.varies {
        headers.insert(header::VARY, HeaderValue::from_static("accept-encoding"));
    }
    // Both are made of digits, letters, `,`, `-`, `:` and spaces.
    if let Ok(etag) = HeaderValue::try_from(served.etag) {
        headers.insert(header::ETAG, etag);
    }
    if let Ok(date) = HeaderValue::try_from(served.last_modified) {
        headers.insert(header::LAST_MODIFIED, date);
    }
    response
}

/// A response body: a page of the proxy's or the app's body. It holds the
/// client connection busy, and the upstream connection until the body
/// ends, when that goes back to the pool. While the app sends nothing, the
/// connection waits for it rather than stalls: a stream of events may be
/// quiet for long.
#[derive(Debug)]
pub(crate) struct Reply {
    inner: Inner,
    working: Working,
}

#[derive(Debug)]
enum Inner {
    Page(Full<Bytes>),
    Upstream(Incoming, Lease),
    /// A file; `None` for HEAD, which has its length and no body.
    File(Option<FileBody>),
}

/// Why a body ends before it should.
#[derive(Debug)]
pub(crate) enum Broken {
    /// The app's answer came apart.
    Upstream(hyper::Error),
    /// A file could not be read to its end.
    File(std::io::Error),
}

impl std::fmt::Display for Broken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Upstream(error) => write!(f, "the app's answer broke off: {error}"),
            Self::File(error) => write!(f, "a file could not be read to its end: {error}"),
        }
    }
}

impl std::error::Error for Broken {}

impl Reply {
    fn page(text: &'static str, working: Working) -> Self {
        Self {
            inner: Inner::Page(Full::new(Bytes::from_static(text.as_bytes()))),
            working,
        }
    }

    /// A page made for one request.
    fn owned(text: String, working: Working) -> Self {
        Self {
            inner: Inner::Page(Full::new(Bytes::from(text))),
            working,
        }
    }

    /// No body: the switch to WebSocket.
    fn empty(working: Working) -> Self {
        Self {
            inner: Inner::Page(Full::new(Bytes::new())),
            working,
        }
    }

    /// A file's answer: its body, or none for HEAD.
    fn file(body: Option<FileBody>, working: Working) -> Self {
        Self {
            inner: Inner::File(body),
            working,
        }
    }

    fn upstream(body: Incoming, mut lease: Lease, working: Working) -> Self {
        // An empty body (HEAD, 204, 304) is never polled.
        if body.is_end_stream() {
            lease.done();
        }
        Self {
            inner: Inner::Upstream(body, lease),
            working,
        }
    }
}

impl Body for Reply {
    type Data = Bytes;
    type Error = Broken;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Broken>>> {
        let this = self.get_mut();
        match &mut this.inner {
            Inner::Page(page) => Pin::new(page)
                .poll_frame(cx)
                .map(|frame| frame.map(|result| result.map_err(|never| match never {}))),
            Inner::Upstream(body, lease) => {
                let frame = Pin::new(&mut *body).poll_frame(cx);
                // hyper stops polling once the body says it has ended, so
                // the end is noticed there as well as at `None`.
                if matches!(frame, Poll::Ready(None)) || body.is_end_stream() {
                    lease.done();
                }
                if frame.is_pending() {
                    this.working.waiting();
                } else {
                    this.working.answered();
                }
                frame.map(|frame| frame.map(|result| result.map_err(Broken::Upstream)))
            }
            Inner::File(body) => {
                let Some(file) = body else {
                    return Poll::Ready(None);
                };
                // A disk read is quick and has no peer to wait for: the
                // connection is not idle meanwhile.
                this.working.answered();
                file.poll_chunk(cx)
                    .map(|piece| piece.map(|piece| piece.map(Frame::data).map_err(Broken::File)))
            }
        }
    }

    fn is_end_stream(&self) -> bool {
        match &self.inner {
            Inner::Page(page) => page.is_end_stream(),
            Inner::Upstream(body, _) => body.is_end_stream(),
            Inner::File(body) => body.as_ref().is_none_or(|file| file.remaining() == 0),
        }
    }

    fn size_hint(&self) -> SizeHint {
        match &self.inner {
            Inner::Page(page) => page.size_hint(),
            Inner::Upstream(body, _) => body.size_hint(),
            Inner::File(body) => {
                let mut hint = SizeHint::new();
                hint.set_exact(body.as_ref().map_or(0, FileBody::remaining));
                hint
            }
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
pub(crate) mod tests {
    #[test]
    fn the_agent_socket_is_what_it_was_given() {
        let forwarder = Forwarder::new(Arc::new(Routes::new(None)), None, Limits::STANDARD);
        assert_eq!(forwarder.agent_socket(), None);

        let forwarder = forwarder.with_agent(std::path::PathBuf::from("/run/agent.sock"));
        assert_eq!(
            forwarder.agent_socket(),
            Some(std::path::Path::new("/run/agent.sock"))
        );
    }

    use std::net::SocketAddr;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use rakitra_ipc::proxy::RouteTable;
    use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::sync::{mpsc, oneshot};
    use tokio::task::JoinHandle;

    use super::*;
    use crate::certs::Put;
    use crate::certs::tests::{Fixture, certificate, expired};
    use crate::challenges::tests as challenges_tests;
    use crate::conn::{self, MAX_HEAD};
    use crate::route::tests::{Spec, redirecting, table_of};

    /// A plain answer with a body.
    pub(crate) const OK: &str = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok";

    /// How long a test waits, in real time, for what takes milliseconds.
    /// A wait that hangs then fails its test, so a mutant that stops an
    /// answer fails the run in seconds instead of outlasting its timeout.
    const PATIENCE: Duration = Duration::from_secs(2);

    /// Waits for `work`, failing the test if it hangs. In paused time, only
    /// for what needs no time to pass.
    pub(crate) async fn soon<F: Future>(work: F) -> F::Output {
        tokio::time::timeout(PATIENCE, work)
            .await
            .expect("done in time")
    }

    /// Waits for `work` in paused time, where any of the proxy's limits
    /// passes at once, failing the test if it hangs.
    pub(crate) async fn eventually<F: Future>(work: F) -> F::Output {
        tokio::time::timeout(Duration::from_secs(3600), work)
            .await
            .expect("done within the hour")
    }

    /// A fake app on loopback: it hands every request it gets (head and
    /// body, as received) to the test, and answers each with the same
    /// bytes, or never when they are empty.
    pub(crate) struct App {
        pub(crate) port: u16,
        requests: mpsc::Receiver<String>,
        connections: Arc<AtomicUsize>,
    }

    impl App {
        /// The next request the app got.
        pub(crate) async fn request(&mut self) -> String {
            soon(self.requests.recv()).await.unwrap()
        }

        /// How many connections the app has accepted.
        pub(crate) fn connections(&self) -> usize {
            self.connections.load(Ordering::SeqCst)
        }
    }

    /// A listener on a free port of the app range. Each call starts from
    /// the next port, so a port handed out once, even one closed again, is
    /// not handed out twice by this process.
    pub(crate) async fn app_listener() -> (TcpListener, u16) {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let start = usize::try_from(std::process::id()).unwrap();
        loop {
            let step = NEXT.fetch_add(1, Ordering::SeqCst);
            assert!(step < 10_000, "no free port left in the app range");
            let offset = start.wrapping_add(step.wrapping_mul(7919)) % 10_000;
            let port = u16::try_from(offset).unwrap().wrapping_add(20_000);
            if let Ok(listener) = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port)).await {
                return (listener, port);
            }
        }
    }

    /// A port of the app range that nothing listens on.
    pub(crate) async fn closed_port() -> u16 {
        app_listener().await.1
    }

    pub(crate) async fn app(reply: &'static str) -> App {
        serve_app(move |stream, requests| app_connection(stream, reply, requests)).await
    }

    /// A fake app whose connections `handle` serves, handing the requests
    /// it reads to the test.
    pub(crate) async fn serve_app<F, R>(handle: F) -> App
    where
        F: Fn(TcpStream, mpsc::Sender<String>) -> R + Send + 'static,
        R: Future<Output = ()> + Send + 'static,
    {
        let (listener, port) = app_listener().await;
        let (sender, requests) = mpsc::channel(64);
        let connections = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&connections);
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                counted.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(handle(stream, sender.clone()));
            }
        });
        App {
            port,
            requests,
            connections,
        }
    }

    async fn app_connection(
        stream: TcpStream,
        reply: &'static str,
        requests: mpsc::Sender<String>,
    ) {
        let mut stream = BufReader::new(stream);
        while let Some(mut request) = read_head(&mut stream).await {
            let mut body = vec![0; content_length(&request)];
            if stream.read_exact(&mut body).await.is_err() {
                return;
            }
            request.push_str(&String::from_utf8_lossy(&body));
            let _ = requests.send(request).await;
            if reply.is_empty() {
                return until_closed(&mut stream).await;
            }
            if stream.get_mut().write_all(reply.as_bytes()).await.is_err() {
                return;
            }
        }
    }

    /// Waits until the proxy closes the connection, as an app that never
    /// answers does. One that held on to it would use up the files this
    /// process may open.
    pub(crate) async fn until_closed<R: AsyncRead + Unpin>(stream: &mut R) {
        let _ = tokio::io::copy(stream, &mut tokio::io::sink()).await;
    }

    /// A head up to its blank line, or `None` at the end of the stream.
    pub(crate) async fn read_head<R: AsyncRead + Unpin>(
        stream: &mut BufReader<R>,
    ) -> Option<String> {
        let mut head = String::new();
        loop {
            let mut line = String::new();
            if stream.read_line(&mut line).await.unwrap_or(0) == 0 {
                return None;
            }
            head.push_str(&line);
            if line == "\r\n" {
                return Some(head);
            }
        }
    }

    fn content_length(head: &str) -> usize {
        headers(head)
            .into_iter()
            .find(|(name, _)| name == "content-length")
            .map_or(0, |(_, value)| value.parse().unwrap())
    }

    /// The header lines of a head, names lowercased, in order.
    pub(crate) fn headers(head: &str) -> Vec<(String, String)> {
        head.split("\r\n")
            .skip(1)
            .take_while(|line| !line.is_empty())
            .map(|line| {
                let (name, value) = line.split_once(':').unwrap();
                (name.to_ascii_lowercase(), value.trim().to_owned())
            })
            .collect()
    }

    /// Every value of `name` in `head`.
    pub(crate) fn values(head: &str, name: &str) -> Vec<String> {
        headers(head)
            .into_iter()
            .filter(|(header, _)| header == name)
            .map(|(_, value)| value)
            .collect()
    }

    /// An answer as the client read it.
    #[derive(Debug)]
    pub(crate) struct Answer {
        pub(crate) status: u16,
        pub(crate) head: String,
        pub(crate) body: String,
    }

    /// Reads one answer, whose body has a `Content-Length` or none.
    pub(crate) async fn read_answer<R: AsyncRead + Unpin>(stream: &mut BufReader<R>) -> Answer {
        soon(async {
            let head = read_head(stream).await.expect("an answer");
            let status = head.split(' ').nth(1).unwrap().parse().unwrap();
            let mut body = vec![0; content_length(&head)];
            stream.read_exact(&mut body).await.unwrap();
            Answer {
                status,
                head,
                body: String::from_utf8(body).unwrap(),
            }
        })
        .await
    }

    /// The proxy serving on a loopback port of its own.
    pub(crate) struct Proxy {
        pub(crate) address: SocketAddr,
        pub(crate) forwarder: Arc<Forwarder>,
        stop: oneshot::Sender<()>,
        served: JoinHandle<()>,
    }

    impl Proxy {
        pub(crate) async fn stop(self) {
            let _ = self.stop.send(());
            soon(self.served).await.unwrap();
        }

        /// Sends `raw` on a new connection and reads one answer.
        pub(crate) async fn ask(&self, raw: &[u8]) -> Answer {
            let mut stream = BufReader::new(TcpStream::connect(self.address).await.unwrap());
            stream.get_mut().write_all(raw).await.unwrap();
            soon(read_answer(&mut stream)).await
        }

        pub(crate) async fn get(&self, host: &str, target: &str) -> Answer {
            self.ask(format!("GET {target} HTTP/1.1\r\nHost: {host}\r\n\r\n").as_bytes())
                .await
        }
    }

    pub(crate) async fn proxy_with(table: Option<RouteTable>, limits: Limits) -> Proxy {
        proxy_on(table, None, limits, conn::Listener::plain).await
    }

    /// Like [`proxy_with`], on the listener that `open` makes, and with
    /// the certificates HTTPS is served with.
    pub(crate) async fn proxy_on(
        table: Option<RouteTable>,
        https: Option<Arc<Certificates>>,
        limits: Limits,
        open: impl FnOnce(TcpListener) -> conn::Listener,
    ) -> Proxy {
        let forwarder = Forwarder::new(Arc::new(Routes::new(table)), https, limits);
        proxy_for(forwarder, limits, open).await
    }

    /// Like [`proxy_on`], for a forwarder made by the test.
    pub(crate) async fn proxy_for(
        forwarder: Forwarder,
        limits: Limits,
        open: impl FnOnce(TcpListener) -> conn::Listener,
    ) -> Proxy {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let forwarder = Arc::new(forwarder);
        let (stop, stopped) = oneshot::channel::<()>();
        let served = tokio::spawn(conn::serve(
            vec![open(listener)],
            Arc::clone(&forwarder),
            limits,
            async {
                let _ = stopped.await;
            },
        ));
        Proxy {
            address,
            forwarder,
            stop,
            served,
        }
    }

    pub(crate) async fn proxy(specs: &[Spec<'_>]) -> Proxy {
        proxy_with(Some(table_of(specs)), Limits::STANDARD).await
    }

    #[tokio::test]
    async fn a_request_reaches_its_app_with_the_proxys_own_forwarding_headers() {
        let mut app = app(OK).await;
        let proxy = proxy(&[("example.com", "/", false, &[app.port])]).await;

        let answer = proxy
            .ask(
                b"GET /a/b?c=1 HTTP/1.1\r\nHost: Example.com:8080\r\n\
                  X-Forwarded-For: 6.6.6.6\r\nX-Real-IP: 6.6.6.6\r\n\
                  X-Forwarded-Host: evil.example\r\nX-Forwarded-Proto: https\r\n\
                  Forwarded: for=6.6.6.6\r\nAccept: text/plain\r\n\r\n",
            )
            .await;

        assert_eq!((answer.status, answer.body.as_str()), (200, "ok"));
        let request = app.request().await;
        assert!(
            request.starts_with("GET /a/b?c=1 HTTP/1.1\r\n"),
            "{request}"
        );
        assert_eq!(values(&request, "host"), ["Example.com:8080"]);
        assert_eq!(values(&request, "x-forwarded-for"), ["127.0.0.1"]);
        assert_eq!(values(&request, "x-real-ip"), ["127.0.0.1"]);
        assert_eq!(values(&request, "x-forwarded-host"), ["Example.com:8080"]);
        assert_eq!(values(&request, "x-forwarded-proto"), ["http"]);
        assert_eq!(values(&request, "forwarded"), Vec::<String>::new());
        assert_eq!(values(&request, "accept"), ["text/plain"]);
        proxy.stop().await;
    }

    #[tokio::test]
    async fn hop_by_hop_headers_stop_at_the_proxy_both_ways() {
        let mut app = app(
            "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: X-Internal\r\n\
             X-Internal: 1\r\nKeep-Alive: timeout=5\r\nProxy-Connection: keep-alive\r\n\
             Upgrade: h2c\r\nTrailer: X-T\r\nX-Kept: 1\r\n\r\nok",
        )
        .await;
        let proxy = proxy(&[("example.com", "/", false, &[app.port])]).await;

        let answer = proxy
            .ask(
                b"GET / HTTP/1.1\r\nHost: example.com\r\nConnection: keep-alive, X-Secret\r\n\
                  X-Secret: s\r\nKeep-Alive: 5\r\nProxy-Connection: keep-alive\r\nTE: trailers\r\n\
                  Trailer: X-T\r\nUpgrade: websocket\r\nX-Kept: 1\r\n\r\n",
            )
            .await;

        let request = app.request().await;
        for name in [
            "connection",
            "x-secret",
            "keep-alive",
            "proxy-connection",
            "te",
            "trailer",
            "upgrade",
        ] {
            assert_eq!(values(&request, name), Vec::<String>::new(), "{name}");
        }
        assert_eq!(values(&request, "host"), ["example.com"]);
        assert_eq!(values(&request, "x-kept"), ["1"]);
        for name in [
            "x-internal",
            "keep-alive",
            "proxy-connection",
            "upgrade",
            "trailer",
        ] {
            assert_eq!(values(&answer.head, name), Vec::<String>::new(), "{name}");
        }
        assert_eq!(values(&answer.head, "x-kept"), ["1"]);
        assert_eq!(answer.body, "ok");
        proxy.stop().await;
    }

    #[tokio::test]
    async fn ambiguous_requests_are_refused_before_the_app_sees_them() {
        let app = app(OK).await;
        let proxy = proxy(&[("example.com", "/", false, &[app.port])]).await;

        for (request, status, page) in [
            ("TRACE / HTTP/1.1\r\n", 501, "501 Not Implemented\n"),
            (
                "POST / HTTP/1.1\r\nTransfer-Encoding: gzip, chunked\r\n",
                400,
                "400 Bad Request\n",
            ),
            (
                "GET / HTTP/1.1\r\nAuthorization: Basic a\r\nAuthorization: Basic b\r\n",
                400,
                "400 Bad Request\n",
            ),
            (
                "GET / HTTP/1.1\r\nConnection: close, Host\r\n",
                400,
                "400 Bad Request\n",
            ),
        ] {
            let answer = proxy
                .ask(format!("{request}Host: example.com\r\n\r\n").as_bytes())
                .await;

            assert_eq!(
                (answer.status, answer.body.as_str()),
                (status, page),
                "{request}"
            );
        }
        let connect = b"CONNECT example.com:80 HTTP/1.1\r\nHost: example.com:80\r\n\r\n";
        assert_eq!(proxy.ask(connect).await.status, 501);
        assert_eq!(app.connections(), 0);
        proxy.stop().await;
    }

    #[tokio::test]
    async fn a_refused_request_ends_its_connection() {
        let app = app(OK).await;
        let proxy = proxy(&[("example.com", "/", false, &[app.port])]).await;
        for refused in [
            "POST / HTTP/1.1\r\nHost: example.com\r\nTransfer-Encoding: chunked\r\n\
             Transfer-Encoding: chunked\r\n\r\n0\r\n\r\n",
            "GET / HTTP/1.1\r\nHost: example.com\r\nHost: example.com\r\n\r\n",
            "GET http://other.example/ HTTP/1.1\r\nHost: example.com\r\n\r\n",
            "GET / HTTP/1.1\r\n\r\n",
        ] {
            let mut stream = BufReader::new(TcpStream::connect(proxy.address).await.unwrap());
            let sent = format!("{refused}GET /second HTTP/1.1\r\nHost: example.com\r\n\r\n");
            stream.get_mut().write_all(sent.as_bytes()).await.unwrap();

            let answer = read_answer(&mut stream).await;

            assert_eq!(answer.status, 400, "{refused}");
            assert_eq!(values(&answer.head, "connection"), ["close"], "{refused}");
            assert!(soon(read_head(&mut stream)).await.is_none(), "{refused}");
        }
        assert_eq!(app.connections(), 0);
        proxy.stop().await;
    }

    #[tokio::test]
    async fn a_chunked_body_reaches_the_app_whatever_the_method() {
        for method in ["GET", "HEAD", "POST", "DELETE"] {
            let mut app = serve_app(|stream, requests| async move {
                let mut stream = BufReader::new(stream);
                let mut request = read_head(&mut stream).await.unwrap();
                while !request.ends_with("0\r\n\r\n") {
                    let mut line = String::new();
                    if stream.read_line(&mut line).await.unwrap_or(0) == 0 {
                        break;
                    }
                    request.push_str(&line);
                }
                let _ = requests.send(request).await;
                let answer = b"HTTP/1.1 204 No Content\r\n\r\n";
                let _ = stream.get_mut().write_all(answer).await;
            })
            .await;
            let proxy = proxy(&[("example.com", "/", false, &[app.port])]).await;
            let request = format!(
                "{method} / HTTP/1.1\r\nHost: example.com\r\nTransfer-Encoding: Chunked\r\n\r\n\
                 5\r\nhello\r\n0\r\n\r\n"
            );

            assert_eq!(proxy.ask(request.as_bytes()).await.status, 204, "{method}");
            let request = app.request().await;
            assert_eq!(values(&request, "transfer-encoding"), ["chunked"]);
            assert_eq!(values(&request, "content-length"), Vec::<String>::new());
            assert!(
                request.ends_with("\r\n\r\n5\r\nhello\r\n0\r\n\r\n"),
                "{request}"
            );
            proxy.stop().await;
        }
    }

    /// An app may answer a GET without reading the body it came with; the
    /// rest would then be read as the next visitor's request.
    #[tokio::test]
    async fn an_app_connection_is_not_reused_after_a_body_the_app_may_not_expect() {
        for (method, body, connections) in [
            ("GET", "hello", 2),
            ("HEAD", "hello", 2),
            ("DELETE", "hello", 2),
            ("PROPFIND", "hello", 2),
            ("GET", "", 1),
            ("DELETE", "", 1),
            ("POST", "hello", 1),
            ("PUT", "hello", 1),
            ("PATCH", "hello", 1),
        ] {
            let mut app = app("HTTP/1.1 204 No Content\r\n\r\n").await;
            let proxy = proxy(&[("example.com", "/", false, &[app.port])]).await;
            let request = format!(
                "{method} / HTTP/1.1\r\nHost: example.com\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );

            for _ in 0..2 {
                assert_eq!(proxy.ask(request.as_bytes()).await.status, 204);
                assert!(app.request().await.ends_with(body));
            }

            assert_eq!(app.connections(), connections, "{method} {body:?}");
            proxy.stop().await;
        }
    }

    #[tokio::test]
    async fn a_request_without_a_body_is_not_framed_as_chunked() {
        let mut app = app(OK).await;
        let proxy = proxy(&[("example.com", "/", false, &[app.port])]).await;

        for request in [
            "GET / HTTP/1.1\r\n",
            "GET / HTTP/1.0\r\n",
            "POST / HTTP/1.1\r\nContent-Length: 0\r\n",
        ] {
            let request = format!("{request}Host: example.com\r\n\r\n");
            assert_eq!(proxy.ask(request.as_bytes()).await.status, 200);
            let sent = app.request().await;
            assert_eq!(values(&sent, "transfer-encoding"), Vec::<String>::new());
        }
        proxy.stop().await;
    }

    #[tokio::test]
    async fn an_ambiguous_websocket_takes_no_place() {
        let app = app(OK).await;
        let limits = Limits {
            tunnels: 0,
            ..Limits::STANDARD
        };
        let table = table_of(&[("example.com", "/", false, &[app.port])]);
        let proxy = proxy_with(Some(table), limits).await;

        let answer = proxy
            .ask(
                b"GET / HTTP/1.1\r\nHost: example.com\r\nConnection: upgrade, host\r\n\
                  Upgrade: websocket\r\n\r\n",
            )
            .await;

        // With no place left, a WebSocket that is asked for gets a 503.
        assert_eq!(answer.status, 400);
        proxy.stop().await;
    }

    #[tokio::test]
    async fn headers_a_visitor_could_forge_do_not_reach_the_app() {
        let mut app = app(OK).await;
        let proxy = proxy(&[("example.com", "/", false, &[app.port])]).await;

        let answer = proxy
            .ask(
                b"GET / HTTP/1.1\r\nHost: example.com\r\nX_Forwarded_For: 6.6.6.6\r\n\
                  X_Real-IP: 6.6.6.6\r\nProxy: 6.6.6.6\r\nX-Forwarded-Port: 6.6.6.6\r\n\
                  X-Kept: a_b\r\n\r\n",
            )
            .await;

        assert_eq!(answer.status, 200);
        let request = app.request().await;
        assert!(!request.contains("6.6.6.6"), "{request}");
        assert_eq!(values(&request, "x-kept"), ["a_b"]);
        proxy.stop().await;
    }

    #[tokio::test]
    async fn an_answer_head_up_to_the_limit_passes_and_one_byte_more_is_a_502() {
        for (size, status) in [(MAX_HEAD, 200), (MAX_HEAD + 1, 502)] {
            let (start, end) = (
                "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nX-Pad: ",
                "\r\n\r\n",
            );
            let pad = "a".repeat(size - start.len() - end.len());
            let app = app(format!("{start}{pad}{end}ok").leak()).await;
            let proxy = proxy(&[("example.com", "/", false, &[app.port])]).await;

            assert_eq!(proxy.get("example.com", "/").await.status, status, "{size}");
            proxy.stop().await;
        }
    }

    #[tokio::test]
    async fn a_stripped_prefix_is_cut_from_the_path_and_a_kept_one_is_not() {
        let mut app = app(OK).await;
        let proxy = proxy(&[
            ("example.com", "/api", true, &[app.port]),
            ("example.com", "/web", false, &[app.port]),
        ])
        .await;

        for (target, sent) in [
            ("/api/x?q=1", "/x?q=1"),
            ("/api?q", "/?q"),
            ("/api", "/"),
            ("/api/", "/"),
            ("/web/x", "/web/x"),
        ] {
            assert_eq!(proxy.get("example.com", target).await.status, 200);
            let request = app.request().await;
            assert!(
                request.starts_with(&format!("GET {sent} HTTP/1.1\r\n")),
                "{target}: {request}"
            );
        }
        proxy.stop().await;
    }

    #[tokio::test]
    async fn an_absolute_target_goes_on_in_origin_form_when_it_names_the_host() {
        let mut app = app(OK).await;
        let proxy = proxy(&[("example.com", "/", false, &[app.port])]).await;

        let answer = proxy
            .ask(b"GET http://EXAMPLE.com/x?y HTTP/1.1\r\nHost: example.com\r\n\r\n")
            .await;

        assert_eq!(answer.status, 200);
        assert!(app.request().await.starts_with("GET /x?y HTTP/1.1\r\n"));
        proxy.stop().await;
    }

    #[tokio::test]
    async fn a_request_without_exactly_one_matching_host_is_refused() {
        let app = app(OK).await;
        let proxy = proxy(&[("example.com", "/", false, &[app.port])]).await;

        for raw in [
            &b"GET / HTTP/1.0\r\n\r\n"[..],
            b"GET / HTTP/1.1\r\nHost: example.com\r\nHost: example.com\r\n\r\n",
            b"GET / HTTP/1.1\r\nHost: example.com\r\nHost: other.example\r\n\r\n",
            b"GET http://other.example/ HTTP/1.1\r\nHost: example.com\r\n\r\n",
            b"GET http://example.com:8080/ HTTP/1.1\r\nHost: example.com\r\n\r\n",
        ] {
            let answer = proxy.ask(raw).await;
            assert_eq!(answer.status, 400, "{}", String::from_utf8_lossy(raw));
            assert_eq!(answer.body, "400 Bad Request\n");
        }
        assert_eq!(app.connections(), 0);
        proxy.stop().await;
    }

    const RELEASE: &str = "0193a0b8-7c00-7000-8000-0000000000aa";

    /// A proxy that serves the release in a sites directory on `/`, and
    /// another on `/docs`, from files it makes.
    async fn sites_proxy(with_sites: bool) -> (tempfile::TempDir, Proxy) {
        sites_proxy_with(with_sites, |_| {}).await
    }

    /// Like [`sites_proxy`], with the files that `more` adds to the release.
    async fn sites_proxy_with(
        with_sites: bool,
        more: impl FnOnce(&std::path::Path),
    ) -> (tempfile::TempDir, Proxy) {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join(RELEASE);
        std::fs::create_dir_all(base.join("guide")).unwrap();
        std::fs::write(base.join("index.html"), "<h1>home</h1>").unwrap();
        std::fs::write(base.join("guide/index.html"), "guide").unwrap();
        std::fs::write(base.join("app.css"), "body{}").unwrap();
        std::fs::write(base.join(".env"), "SECRET=1").unwrap();
        std::fs::write(dir.path().join("outside.txt"), "outside").unwrap();
        more(&base);
        let routes = |host: &str, prefix: &str| {
            format!(
                r#"{{"app_id":"01890a5d-ac96-774b-bcce-b302099a0001","host":"{host}","path_prefix":"{prefix}","strip_prefix":true,"upstreams":[{{"site":"{RELEASE}"}}]}}"#
            )
        };
        let table: RouteTable = serde_json::from_str(&format!(
            r#"{{"revision":1,"routes":[{},{}]}}"#,
            routes("example.com", "/docs"),
            routes("site.example", "/")
        ))
        .unwrap();
        let mut forwarder =
            Forwarder::new(Arc::new(Routes::new(Some(table))), None, Limits::STANDARD);
        if with_sites {
            forwarder = forwarder.with_sites(Sites::new(dir.path()));
        }
        let proxy = proxy_for(forwarder, Limits::STANDARD, conn::Listener::plain).await;
        (dir, proxy)
    }

    #[tokio::test]
    async fn a_site_answers_with_its_files() {
        let (_dir, proxy) = sites_proxy(true).await;

        let answer = proxy.get("site.example", "/").await;
        assert_eq!(
            (answer.status, answer.body.as_str()),
            (200, "<h1>home</h1>")
        );
        assert_eq!(
            values(&answer.head, "content-type"),
            ["text/html; charset=utf-8"]
        );
        assert_eq!(values(&answer.head, "content-length"), ["13"]);
        assert_eq!(values(&answer.head, "accept-ranges"), ["none"]);
        assert_eq!(values(&answer.head, "cache-control"), ["no-cache"]);
        // The headers the proxy gives every answer.
        assert_eq!(values(&answer.head, "x-content-type-options"), ["nosniff"]);

        let answer = proxy.get("site.example", "/app.css?v=3").await;
        assert_eq!((answer.status, answer.body.as_str()), (200, "body{}"));
        assert_eq!(
            values(&answer.head, "content-type"),
            ["text/css; charset=utf-8"]
        );

        let answer = proxy.get("example.com", "/docs/guide/").await;
        assert_eq!((answer.status, answer.body.as_str()), (200, "guide"));
        proxy.stop().await;
    }

    /// A request for `target` with the lines `extra` (each ends in CRLF).
    async fn site_get(proxy: &Proxy, target: &str, extra: &str) -> Answer {
        proxy
            .ask(format!("GET {target} HTTP/1.1\r\nHost: site.example\r\n{extra}\r\n").as_bytes())
            .await
    }

    fn compressed_files(base: &std::path::Path) {
        std::fs::write(base.join("big.js"), "console.log(1)").unwrap();
        std::fs::write(base.join("big.js.br"), "BR").unwrap();
        std::fs::write(base.join("big.js.gz"), "GZIP").unwrap();
        std::fs::write(base.join("only.css.gz"), "GZ").unwrap();
        std::fs::write(base.join("only.css"), "a{}").unwrap();
        std::fs::write(base.join("app.3f9a1c2e.js"), "hashed").unwrap();
    }

    #[tokio::test]
    async fn a_file_compressed_ahead_of_time_is_sent_when_it_is_taken() {
        let (_dir, proxy) = sites_proxy_with(true, compressed_files).await;

        for (accept, body, encoding, length) in [
            ("br, gzip", "BR", Some("br"), "2"),
            ("gzip, br;q=0", "GZIP", Some("gzip"), "4"),
            ("GZIP", "GZIP", Some("gzip"), "4"),
            ("br;q=0, gzip;q=0.5", "GZIP", Some("gzip"), "4"),
            ("identity", "console.log(1)", None, "14"),
            ("br;q=0.0, gzip;q=0", "console.log(1)", None, "14"),
            ("deflate", "console.log(1)", None, "14"),
        ] {
            let answer =
                site_get(&proxy, "/big.js", &format!("Accept-Encoding: {accept}\r\n")).await;
            assert_eq!(
                (answer.status, answer.body.as_str()),
                (200, body),
                "{accept}"
            );
            assert_eq!(
                values(&answer.head, "content-encoding"),
                encoding.map(str::to_owned).into_iter().collect::<Vec<_>>(),
                "{accept}"
            );
            assert_eq!(values(&answer.head, "content-length"), [length], "{accept}");
            assert_eq!(
                values(&answer.head, "vary"),
                ["accept-encoding"],
                "{accept}"
            );
            // The type is that of the file, not of its compression.
            assert_eq!(
                values(&answer.head, "content-type"),
                ["text/javascript; charset=utf-8"]
            );
        }

        // Without a header it is the file itself, and the answer still varies.
        let answer = site_get(&proxy, "/big.js", "").await;
        assert_eq!(answer.body, "console.log(1)");
        assert_eq!(values(&answer.head, "vary"), ["accept-encoding"]);

        // A file with nothing beside it does not vary.
        let answer = site_get(&proxy, "/app.css", "Accept-Encoding: br, gzip\r\n").await;
        assert_eq!(answer.body, "body{}");
        assert_eq!(values(&answer.head, "vary"), [""; 0]);
        assert_eq!(values(&answer.head, "content-encoding"), [""; 0]);

        // Only the gzip file is there, and the visitor takes it.
        let answer = site_get(&proxy, "/only.css", "Accept-Encoding: br, gzip\r\n").await;
        assert_eq!(answer.body, "GZ");
        assert_eq!(values(&answer.head, "content-encoding"), ["gzip"]);

        // Two lines of the header are one list.
        let answer = site_get(
            &proxy,
            "/big.js",
            "Accept-Encoding: deflate\r\nAccept-Encoding: br\r\n",
        )
        .await;
        assert_eq!(answer.body, "BR");

        // A compressed file asked for by its own name is a file like any.
        let answer = site_get(&proxy, "/big.js.br", "Accept-Encoding: br\r\n").await;
        assert_eq!(answer.body, "BR");
        assert_eq!(values(&answer.head, "content-encoding"), [""; 0]);
        assert_eq!(values(&answer.head, "vary"), [""; 0]);
        proxy.stop().await;
    }

    #[tokio::test]
    async fn a_file_that_is_there_only_compressed_is_not_found() {
        let (_dir, proxy) = sites_proxy_with(true, |base| {
            std::fs::write(base.join("lonely.js.br"), "BR").unwrap();
        })
        .await;
        let answer = site_get(&proxy, "/lonely.js", "Accept-Encoding: br\r\n").await;
        assert_eq!(answer.status, 404);
        proxy.stop().await;
    }

    #[tokio::test]
    async fn a_file_the_visitor_has_is_answered_with_304() {
        let (_dir, proxy) = sites_proxy_with(true, compressed_files).await;
        let first = site_get(&proxy, "/app.css", "").await;
        let etag = values(&first.head, "etag")[0].clone();
        let date = values(&first.head, "last-modified")[0].clone();
        assert!(etag.starts_with('"') && etag.ends_with('"'), "{etag}");
        assert!(date.ends_with(" GMT"), "{date}");

        for conditions in [
            format!("If-None-Match: {etag}\r\n"),
            format!("If-None-Match: \"other\", {etag}\r\n"),
            format!("If-None-Match: W/{etag}\r\n"),
            "If-None-Match: *\r\n".to_owned(),
            format!("If-Modified-Since: {date}\r\n"),
            // The tag is read first: a date that matches does not matter.
            format!(
                "If-None-Match: {etag}\r\nIf-Modified-Since: Thu, 01 Jan 1970 00:00:00 GMT\r\n"
            ),
        ] {
            let answer = site_get(&proxy, "/app.css", &conditions).await;
            assert_eq!(answer.status, 304, "{conditions}");
            assert_eq!(answer.body, "");
            assert_eq!(values(&answer.head, "etag"), std::slice::from_ref(&etag));
            assert_eq!(values(&answer.head, "cache-control"), ["no-cache"]);
            assert_eq!(values(&answer.head, "content-length"), [""; 0]);
            assert_eq!(values(&answer.head, "content-type"), [""; 0]);
        }
        for conditions in [
            "If-None-Match: \"other\"\r\n".to_owned(),
            format!("If-None-Match: {etag}x\r\n"),
            "If-Modified-Since: Thu, 01 Jan 1970 00:00:00 GMT\r\n".to_owned(),
            // A tag that does not match wins over a date that does.
            format!("If-None-Match: \"other\"\r\nIf-Modified-Since: {date}\r\n"),
        ] {
            let answer = site_get(&proxy, "/app.css", &conditions).await;
            assert_eq!(answer.status, 200, "{conditions}");
            assert_eq!(answer.body, "body{}");
        }

        // Each version has its tag: the compressed file is another one.
        let plain = site_get(&proxy, "/big.js", "").await;
        let packed = site_get(&proxy, "/big.js", "Accept-Encoding: br\r\n").await;
        let zipped = site_get(&proxy, "/big.js", "Accept-Encoding: gzip\r\n").await;
        let tags = [&plain, &packed, &zipped].map(|a| values(&a.head, "etag")[0].clone());
        assert!(tags[1].ends_with("-br\""), "{tags:?}");
        assert!(tags[2].ends_with("-gz\""), "{tags:?}");
        assert!(
            !tags[0].contains("-br") && !tags[0].contains("-gz"),
            "{tags:?}"
        );
        let answer = site_get(
            &proxy,
            "/big.js",
            &format!("Accept-Encoding: br\r\nIf-None-Match: {}\r\n", tags[1]),
        )
        .await;
        assert_eq!(answer.status, 304);
        assert_eq!(values(&answer.head, "vary"), ["accept-encoding"]);
        let answer = site_get(
            &proxy,
            "/big.js",
            &format!("Accept-Encoding: br\r\nIf-None-Match: {}\r\n", tags[0]),
        )
        .await;
        assert_eq!(answer.status, 200);
        proxy.stop().await;
    }

    #[tokio::test]
    async fn a_file_with_a_hash_in_its_name_is_kept_for_good() {
        let (_dir, proxy) = sites_proxy_with(true, compressed_files).await;
        let answer = site_get(&proxy, "/app.3f9a1c2e.js", "").await;
        assert_eq!(
            values(&answer.head, "cache-control"),
            ["public, max-age=31536000, immutable"]
        );
        let answer = site_get(&proxy, "/app.js", "").await;
        assert_eq!(answer.status, 404);
        proxy.stop().await;
    }

    #[tokio::test]
    async fn the_page_of_a_site_for_what_is_not_there_is_its_own() {
        let (_dir, proxy) = sites_proxy_with(true, |base| {
            std::fs::write(base.join("404.html"), "<h1>gone</h1>").unwrap();
            std::fs::write(base.join("404.html.br"), "BR404").unwrap();
        })
        .await;

        for target in ["/nothing", "/.env", "/a/../b", "/%2e%2e/x"] {
            let answer = site_get(&proxy, target, "").await;
            assert_eq!(
                (answer.status, answer.body.as_str()),
                (404, "<h1>gone</h1>"),
                "{target}"
            );
            assert_eq!(
                values(&answer.head, "content-type"),
                ["text/html; charset=utf-8"]
            );
            assert_eq!(values(&answer.head, "cache-control"), ["no-cache"]);
            assert_eq!(values(&answer.head, "etag"), [""; 0]);
            assert_eq!(values(&answer.head, "last-modified"), [""; 0]);
        }
        // It is compressed like any file, and a visitor's tag does not make
        // it a 304.
        let answer = site_get(
            &proxy,
            "/nothing",
            "Accept-Encoding: br\r\nIf-None-Match: *\r\n",
        )
        .await;
        assert_eq!((answer.status, answer.body.as_str()), (404, "BR404"));
        assert_eq!(values(&answer.head, "content-encoding"), ["br"]);
        assert_eq!(values(&answer.head, "vary"), ["accept-encoding"]);

        // A page is not an answer to a method that is not served.
        let answer = proxy
            .ask(b"POST /x HTTP/1.1\r\nHost: site.example\r\nContent-Length: 0\r\n\r\n")
            .await;
        assert_eq!(
            (answer.status, answer.body.as_str()),
            (405, "405 Method Not Allowed\n")
        );
        proxy.stop().await;
    }

    #[tokio::test]
    async fn without_a_page_of_its_own_a_site_gets_the_proxys() {
        let (_dir, proxy) = sites_proxy(true).await;
        let answer = site_get(&proxy, "/nothing", "").await;
        assert_eq!(
            (answer.status, answer.body.as_str()),
            (404, "404 Not Found\n")
        );

        let (_dir, proxy) = sites_proxy_with(true, |base| {
            // One byte over what is served.
            std::fs::write(base.join("404.html"), vec![b'x'; 256 * 1024 + 1]).unwrap();
        })
        .await;
        let answer = site_get(&proxy, "/nothing", "").await;
        assert_eq!(
            (answer.status, answer.body.as_str()),
            (404, "404 Not Found\n")
        );

        let (_dir, proxy) = sites_proxy_with(true, |base| {
            // The largest page is served.
            std::fs::write(base.join("404.html"), vec![b'x'; 256 * 1024]).unwrap();
        })
        .await;
        let answer = site_get(&proxy, "/nothing", "").await;
        assert_eq!((answer.status, answer.body.len()), (404, 256 * 1024));
        proxy.stop().await;
    }

    #[tokio::test]
    async fn a_head_request_has_the_length_and_no_body() {
        let (_dir, proxy) = sites_proxy(true).await;
        let mut stream = BufReader::new(TcpStream::connect(proxy.address).await.unwrap());
        stream
            .get_mut()
            .write_all(b"HEAD /app.css HTTP/1.1\r\nHost: site.example\r\n\r\n")
            .await
            .unwrap();
        let head = soon(read_head(&mut stream)).await.unwrap();
        assert!(head.starts_with("HTTP/1.1 200 OK\r\n"), "{head}");
        assert_eq!(values(&head, "content-length"), ["6"]);
        // The connection is still good for the next request.
        stream
            .get_mut()
            .write_all(b"GET / HTTP/1.1\r\nHost: site.example\r\n\r\n")
            .await
            .unwrap();
        assert_eq!(read_answer(&mut stream).await.body, "<h1>home</h1>");
        proxy.stop().await;
    }

    #[tokio::test]
    async fn a_site_does_not_give_what_is_not_a_file_of_it() {
        let (_dir, proxy) = sites_proxy(true).await;
        for target in [
            "/missing",
            "/.env",
            "/guide/.env",
            "/%2e%2e/outside.txt",
            "/../outside.txt",
            "/a/../app.css",
            "/%00",
            "//app.css",
            "/app.css/",
            "/index.html/x",
        ] {
            let answer = proxy
                .ask(format!("GET {target} HTTP/1.1\r\nHost: site.example\r\n\r\n").as_bytes())
                .await;
            assert_eq!(answer.status, 404, "{target}");
            assert_eq!(answer.body, "404 Not Found\n", "{target}");
        }
        proxy.stop().await;
    }

    #[tokio::test]
    async fn a_directory_without_a_slash_is_sent_to_the_slash() {
        let (_dir, proxy) = sites_proxy(true).await;
        for (host, target, to) in [
            ("site.example", "/guide", "/guide/"),
            ("site.example", "/guide?x=1", "/guide/?x=1"),
            ("example.com", "/docs", "/docs/"),
            ("example.com", "/docs?x=1", "/docs/?x=1"),
            ("example.com", "/docs/guide", "/docs/guide/"),
        ] {
            let answer = proxy.get(host, target).await;
            assert_eq!(answer.status, 308, "{target}");
            assert_eq!(values(&answer.head, "location"), [to], "{target}");
            assert_eq!(values(&answer.head, "cache-control"), ["no-cache"]);
        }
        proxy.stop().await;
    }

    #[tokio::test]
    async fn a_directory_whose_address_is_no_header_value_is_not_found() {
        let (dir, _proxy) = sites_proxy(true).await;
        let forwarder = Forwarder::new(Arc::new(Routes::new(None)), None, Limits::STANDARD)
            .with_sites(Sites::new(dir.path()));
        let release = RELEASE.parse().unwrap();

        let response = forwarder
            .site(
                release,
                "/guide",
                &Method::GET,
                "/guide\u{7f}",
                &Wants::default(),
                Working::alone(),
            )
            .await;

        assert_eq!(response.status(), 404);
    }

    #[test]
    fn a_broken_body_says_what_broke() {
        let file = Broken::File(std::io::ErrorKind::UnexpectedEof.into());
        assert!(file.to_string().starts_with("a file could not be read"));
    }

    #[tokio::test]
    async fn a_site_takes_get_and_head_only() {
        let (_dir, proxy) = sites_proxy(true).await;
        for method in ["POST", "PUT", "DELETE", "PATCH", "OPTIONS"] {
            let answer = proxy
                .ask(
                    format!(
                        "{method} / HTTP/1.1\r\nHost: site.example\r\nContent-Length: 0\r\n\r\n"
                    )
                    .as_bytes(),
                )
                .await;
            assert_eq!(answer.status, 405, "{method}");
            assert_eq!(values(&answer.head, "allow"), ["GET, HEAD"], "{method}");
        }
        proxy.stop().await;
    }

    #[tokio::test]
    async fn a_site_without_a_sites_directory_is_unavailable() {
        let (_dir, proxy) = sites_proxy(false).await;
        assert_eq!(proxy.get("site.example", "/").await.status, 503);
        proxy.stop().await;
    }

    #[tokio::test]
    async fn a_site_whose_files_are_gone_is_unavailable() {
        let (dir, proxy) = sites_proxy(true).await;
        std::fs::remove_dir_all(dir.path().join(RELEASE)).unwrap();
        assert_eq!(proxy.get("site.example", "/").await.status, 503);
        proxy.stop().await;
    }

    #[tokio::test]
    async fn a_request_without_a_route_gets_404() {
        let app = app(OK).await;
        let proxy = proxy(&[
            ("example.com", "/api", false, &[app.port]),
            ("*.example.com", "/", false, &[app.port]),
        ])
        .await;

        for raw in [
            &b"GET / HTTP/1.1\r\nHost: other.example\r\n\r\n"[..],
            b"GET / HTTP/1.1\r\nHost: example.com\r\n\r\n",
            b"GET /apix HTTP/1.1\r\nHost: example.com\r\n\r\n",
            b"GET / HTTP/1.1\r\nHost: a.b.example.com\r\n\r\n",
            b"GET / HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
            b"GET / HTTP/1.1\r\nHost: [::1]:80\r\n\r\n",
            b"GET / HTTP/1.1\r\nHost: ex\xffample.com\r\n\r\n",
            b"OPTIONS * HTTP/1.1\r\nHost: a.example.com\r\n\r\n",
            b"GET a.example.com:80 HTTP/1.1\r\nHost: a.example.com:80\r\n\r\n",
        ] {
            let answer = proxy.ask(raw).await;
            assert_eq!(answer.status, 404, "{}", String::from_utf8_lossy(raw));
            assert_eq!(answer.body, "404 Not Found\n");
        }
        assert_eq!(app.connections(), 0);
        proxy.stop().await;
    }

    #[tokio::test]
    async fn the_proxys_pages_are_short_plain_text_and_name_nothing() {
        let proxy = proxy(&[("example.com", "/", false, &[])]).await;

        for (host, status, text) in [
            ("example.com", 503, "503 Service Unavailable\n"),
            ("other.example", 404, "404 Not Found\n"),
        ] {
            let answer = proxy.get(host, "/").await;
            assert_eq!(answer.status, status);
            assert_eq!(answer.body, text);
            assert_eq!(
                values(&answer.head, "content-type"),
                ["text/plain; charset=utf-8"]
            );
            assert_eq!(values(&answer.head, "x-content-type-options"), ["nosniff"]);
            assert_eq!(
                values(&answer.head, "referrer-policy"),
                ["strict-origin-when-cross-origin"]
            );
            assert_eq!(values(&answer.head, "strict-transport-security").len(), 0);
            assert_eq!(
                values(&answer.head, "content-length"),
                [text.len().to_string()]
            );
        }
        proxy.stop().await;
    }

    #[tokio::test]
    async fn an_answer_of_an_app_gets_the_headers_it_lacks() {
        let silent = app(OK).await;
        let outspoken = app("HTTP/1.1 200 OK\r\nX-Content-Type-Options: own\r\n\
             Referrer-Policy: no-referrer\r\nReferrer-Policy: origin\r\n\
             Content-Length: 0\r\n\r\n")
        .await;
        let unchanged = app("HTTP/1.1 304 Not Modified\r\nETag: \"a\"\r\n\r\n").await;
        let proxy = proxy(&[
            ("silent.example", "/", false, &[silent.port]),
            ("outspoken.example", "/", false, &[outspoken.port]),
            ("unchanged.example", "/", false, &[unchanged.port]),
        ])
        .await;

        let silent = proxy.get("silent.example", "/").await.head;
        assert_eq!(values(&silent, "x-content-type-options"), ["nosniff"]);
        assert_eq!(
            values(&silent, "referrer-policy"),
            ["strict-origin-when-cross-origin"]
        );
        // Over HTTP a browser ignores it, and the host may have no HTTPS.
        assert_eq!(values(&silent, "strict-transport-security").len(), 0);
        assert_eq!(values(&silent, "x-frame-options").len(), 0);

        let outspoken = proxy.get("outspoken.example", "/").await.head;
        assert_eq!(values(&outspoken, "x-content-type-options"), ["own"]);
        assert_eq!(
            values(&outspoken, "referrer-policy"),
            ["no-referrer", "origin"]
        );

        // The browser keeps the headers that came with the page itself.
        let unchanged = proxy.get("unchanged.example", "/").await;
        assert_eq!(unchanged.status, 304);
        for name in ["x-content-type-options", "referrer-policy"] {
            assert_eq!(values(&unchanged.head, name).len(), 0, "{name}");
        }
        proxy.stop().await;
    }

    /// A proxy over HTTP for `www.example.com` that redirects to
    /// `example.com`, and `plain.example`, with the certificates of `f`.
    async fn redirects(app: &App, f: &Fixture) -> Proxy {
        let port = [app.port];
        let table = redirecting(
            &[
                ("www.example.com", "/", false, &port),
                ("example.com", "/", false, &port),
                ("plain.example", "/", false, &port),
                ("down.example", "/", false, &[]),
            ],
            &[(0, 1)],
        );
        let https = Some(Arc::clone(&f.certificates));
        proxy_on(Some(table), https, Limits::STANDARD, conn::Listener::plain).await
    }

    /// Puts a challenge page at `host` in force.
    fn page_at(f: &Fixture, host: &str, token: &str) {
        f.certificates
            .challenges()
            .replace(&challenges_tests::list(vec![challenges_tests::http(
                host, token,
            )]))
            .unwrap();
    }

    #[tokio::test]
    async fn an_http_01_validation_is_answered_before_the_redirect() {
        let app = app(OK).await;
        let f = Fixture::new();
        let proxy = redirects(&app, &f).await;
        assert_eq!(f.certificates.put(&certificate("example.com")), Put::Stored);
        page_at(&f, "example.com", "tok");
        let path = "/.well-known/acme-challenge/tok";

        // Without the exception this is a 308 to HTTPS.
        let answer = proxy.get("example.com", path).await;
        assert_eq!((answer.status, answer.body.as_str()), (200, "tok.thumb"));
        assert_eq!(
            values(&answer.head, "content-type"),
            ["application/octet-stream"]
        );
        assert_eq!(values(&answer.head, "cache-control"), ["no-store"]);
        assert_eq!(values(&answer.head, "strict-transport-security").len(), 0);
        assert_eq!(values(&answer.head, "x-content-type-options"), ["nosniff"]);
        // A name written another way, and a query a validator may add.
        let mut stream = BufReader::new(TcpStream::connect(proxy.address).await.unwrap());
        let head = format!("HEAD {path}?x=1 HTTP/1.1\r\nHost: Example.com.\r\n\r\n");
        stream.get_mut().write_all(head.as_bytes()).await.unwrap();
        let head = soon(read_head(&mut stream)).await.unwrap();
        assert!(head.starts_with("HTTP/1.1 200 "), "{head}");
        // HEAD says how long the page is and sends none of it.
        assert_eq!(values(&head, "content-length"), ["9"]);
        // The next answer on the connection starts right after the head.
        let again = format!("HEAD {path} HTTP/1.1\r\nHost: example.com\r\n\r\n");
        stream.get_mut().write_all(again.as_bytes()).await.unwrap();
        let next = soon(read_head(&mut stream)).await.unwrap();
        assert!(next.starts_with("HTTP/1.1 200 "), "{next}");
        // The app never saw it.
        assert_eq!(app.connections(), 0);
        proxy.stop().await;
    }

    #[tokio::test]
    async fn only_a_challenge_in_force_is_answered() {
        let app = app(OK).await;
        let f = Fixture::new();
        let proxy = redirects(&app, &f).await;
        assert_eq!(f.certificates.put(&certificate("example.com")), Put::Stored);
        page_at(&f, "example.com", "tok");

        for (host, target) in [
            // Another token, another name, the path without a token, and a
            // look-alike path.
            ("example.com", "/.well-known/acme-challenge/other"),
            ("down.example", "/.well-known/acme-challenge/tok"),
            ("example.com", "/.well-known/acme-challenge/"),
            ("example.com", "/.well-known/acme-challenge/tok/x"),
            ("example.com", "/x/.well-known/acme-challenge/tok"),
        ] {
            let answer = proxy.get(host, target).await;
            assert_ne!(answer.body, "tok.thumb", "{host}{target}");
        }
        // Only GET and HEAD ask.
        let raw = b"POST /.well-known/acme-challenge/tok HTTP/1.1\r\nHost: example.com\r\nContent-Length: 0\r\n\r\n";
        assert_ne!(proxy.ask(raw).await.body, "tok.thumb");
        proxy.stop().await;
    }

    #[tokio::test(start_paused = true)]
    async fn an_http_01_challenge_that_was_not_renewed_is_not_answered() {
        let app = app(OK).await;
        let f = Fixture::new();
        let proxy = redirects(&app, &f).await;
        page_at(&f, "example.com", "tok");
        tokio::time::advance(challenges::LIFETIME).await;

        let answer = eventually(proxy.get("example.com", "/.well-known/acme-challenge/tok")).await;

        assert_ne!(answer.body, "tok.thumb");
        proxy.stop().await;
    }

    #[tokio::test]
    async fn a_proxy_without_https_answers_no_validation() {
        let app = app(OK).await;
        let proxy = proxy(&[("example.com", "/", false, &[app.port])]).await;

        let answer = proxy
            .get("example.com", "/.well-known/acme-challenge/tok")
            .await;

        assert_eq!(answer.body, "ok");
        proxy.stop().await;
    }

    #[tokio::test]
    async fn a_host_with_a_valid_certificate_moves_to_https() {
        let app = app(OK).await;
        let f = Fixture::new();
        let proxy = redirects(&app, &f).await;
        assert_eq!(proxy.get("example.com", "/").await.status, 200);

        for put in [
            certificate("example.com"),
            certificate("down.example"),
            certificate("unrouted.example"),
        ] {
            assert_eq!(f.certificates.put(&put), Put::Stored);
        }
        for (host, target, location) in [
            ("example.com", "/", "https://example.com/"),
            // No port: the public one for HTTPS is 443.
            (
                "Example.com.:8080",
                "/a%20b/?q=http://c&d",
                "https://example.com/a%20b/?q=http://c&d",
            ),
            (
                "example.com",
                "//evil.example/",
                "https://example.com//evil.example/",
            ),
            (
                "example.com",
                "http://example.com/absolute",
                "https://example.com/absolute",
            ),
            ("down.example", "/", "https://down.example/"),
        ] {
            let answer = proxy.get(host, target).await;
            assert_eq!(
                (answer.status, answer.body.as_str()),
                (308, "308 Permanent Redirect\n"),
                "{host} {target}"
            );
            assert_eq!(values(&answer.head, "location"), [location]);
            assert_eq!(values(&answer.head, "cache-control"), ["no-cache"]);
            assert_eq!(values(&answer.head, "strict-transport-security").len(), 0);
        }
        // A host without a route is nothing here, whatever its certificate.
        assert_eq!(proxy.get("unrouted.example", "/").await.status, 404);
        // One without a certificate stays, and so does one whose
        // certificate browsers would refuse.
        assert_eq!(proxy.get("plain.example", "/").await.status, 200);
        let put = expired("plain.example");
        assert_eq!(f.certificates.put(&put), Put::Stored);
        assert_eq!(proxy.get("plain.example", "/").await.status, 200);
        proxy.stop().await;
    }

    #[tokio::test]
    async fn a_redirecting_host_moves_once_to_the_final_address() {
        let app = app(OK).await;
        let f = Fixture::new();
        let proxy = redirects(&app, &f).await;
        let to = async |host: &str| {
            let answer = proxy.get(host, "/a?b").await;
            assert_eq!(answer.status, 308);
            values(&answer.head, "location").concat()
        };

        assert_eq!(to("www.example.com").await, "http://example.com/a?b");
        // HTTP is served on the port the visitor came in on.
        assert_eq!(
            to("www.example.com:8080").await,
            "http://example.com:8080/a?b"
        );
        for host in [
            "www.example.com:",
            "www.example.com:80",
            "www.example.com:443",
        ] {
            assert_eq!(to(host).await, "http://example.com/a?b", "{host}");
        }
        // Its own certificate says nothing about the other host.
        let own = certificate("www.example.com");
        assert_eq!(f.certificates.put(&own), Put::Stored);
        assert_eq!(to("www.example.com").await, "http://example.com/a?b");
        let other = certificate("example.com");
        assert_eq!(f.certificates.put(&other), Put::Stored);
        assert_eq!(to("www.example.com:8080").await, "https://example.com/a?b");
        assert_eq!(app.connections(), 0);
        proxy.stop().await;
    }

    #[tokio::test]
    async fn a_redirected_request_with_a_body_does_not_reach_the_app() {
        let app = app(OK).await;
        let f = Fixture::new();
        let proxy = redirects(&app, &f).await;

        let answer = proxy
            .ask(
                b"POST /form HTTP/1.1\r\nHost: www.example.com\r\n\
                  Content-Length: 3\r\n\r\na=b",
            )
            .await;

        // 308 and not 301: the browser sends the form again as it was.
        assert_eq!(answer.status, 308);
        assert_eq!(app.connections(), 0);
        proxy.stop().await;
    }

    #[tokio::test]
    async fn without_a_table_every_request_gets_503() {
        let proxy = proxy_with(None, Limits::STANDARD).await;

        let answer = proxy.get("example.com", "/").await;

        assert_eq!(
            (answer.status, answer.body.as_str()),
            (503, "503 Service Unavailable\n")
        );
        // A malformed request is still told so first.
        assert_eq!(proxy.ask(b"GET / HTTP/1.0\r\n\r\n").await.status, 400);
        proxy.stop().await;
    }

    #[tokio::test]
    async fn an_app_that_is_not_listening_gets_502() {
        let log = rakitra_testkit::log::capture();
        let port = closed_port().await;
        let proxy = proxy(&[("example.com", "/", false, &[port])]).await;

        let answer = proxy.get("example.com", "/").await;

        assert_eq!(
            (answer.status, answer.body.as_str()),
            (502, "502 Bad Gateway\n")
        );
        let text = log.text();
        assert!(text.contains("the app did not answer"), "{text}");
        assert!(text.contains("connecting failed"), "{text}");
        assert!(text.contains(&format!("port={port}")), "{text}");
        assert!(
            text.contains("app=01890a5d-ac96-774b-bcce-b302099a0000"),
            "{text}"
        );
        proxy.stop().await;
    }

    /// The log lines about failed apps at `level`.
    fn failures_at(text: &str, level: &str) -> usize {
        text.lines()
            .filter(|line| line.contains(level) && line.contains("the app did not answer"))
            .count()
    }

    #[tokio::test]
    async fn an_apps_repeated_failures_are_warned_about_once() {
        let log = rakitra_testkit::log::capture();
        let (port, other) = (closed_port().await, closed_port().await);
        let proxy = proxy(&[
            ("example.com", "/", false, &[port]),
            ("other.example.com", "/", false, &[other]),
        ])
        .await;

        for _ in 0..3 {
            assert_eq!(proxy.get("example.com", "/").await.status, 502);
        }
        assert_eq!(proxy.get("other.example.com", "/").await.status, 502);

        assert_eq!(failures_at(&log.text(), "WARN"), 2, "{}", log.text());
        assert_eq!(failures_at(&log.text(), "DEBUG"), 2, "{}", log.text());
        proxy.stop().await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_port_may_be_warned_about_again_after_ten_seconds() {
        let warnings = Warnings::default();
        assert!(warnings.allow(20_000));
        assert!(warnings.allow(20_001));

        tokio::time::advance(WARNING_EVERY.checked_sub(Duration::from_millis(1)).unwrap()).await;
        assert!(!warnings.allow(20_000));
        tokio::time::advance(Duration::from_millis(1)).await;

        assert!(warnings.allow(20_000));
        // Ports out of the window are forgotten.
        assert_eq!(warnings.last.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_request_body_the_visitor_breaks_off_gets_400_and_no_warning() {
        let log = rakitra_testkit::log::capture();
        let app = app(OK).await;
        let proxy = proxy(&[("example.com", "/", false, &[app.port])]).await;
        let mut stream = BufReader::new(TcpStream::connect(proxy.address).await.unwrap());

        stream
            .get_mut()
            .write_all(b"POST / HTTP/1.1\r\nHost: example.com\r\nContent-Length: 10\r\n\r\nabc")
            .await
            .unwrap();
        stream.get_mut().shutdown().await.unwrap();
        let answer = read_answer(&mut stream).await;

        assert_eq!(answer.status, 400);
        assert_eq!(values(&answer.head, "connection"), ["close"]);
        assert_eq!(failures_at(&log.text(), "WARN"), 0, "{}", log.text());
        assert!(
            log.text().contains("the request body broke off"),
            "{}",
            log.text()
        );
        proxy.stop().await;
    }

    #[tokio::test]
    async fn an_app_that_does_not_speak_http_gets_502() {
        let log = rakitra_testkit::log::capture();
        let app = app("this is not HTTP\r\n\r\n").await;
        let proxy = proxy(&[("example.com", "/", false, &[app.port])]).await;

        let answer = proxy.get("example.com", "/").await;

        assert_eq!(answer.status, 502);
        assert!(log.text().contains("the exchange failed"), "{}", log.text());
        proxy.stop().await;
    }

    #[tokio::test]
    async fn an_app_that_does_not_answer_in_time_gets_504() {
        let log = rakitra_testkit::log::capture();
        let mut app = app("").await;
        let limits = Limits {
            response: Duration::from_millis(50),
            ..Limits::STANDARD
        };
        let proxy = proxy_with(
            Some(table_of(&[("example.com", "/", false, &[app.port])])),
            limits,
        )
        .await;

        let answer = proxy.get("example.com", "/").await;

        assert_eq!(
            (answer.status, answer.body.as_str()),
            (504, "504 Gateway Timeout\n")
        );
        assert!(app.request().await.starts_with("GET / HTTP/1.1"));
        assert!(
            log.text().contains("the response head took too long"),
            "{}",
            log.text()
        );
        proxy.stop().await;
    }

    #[tokio::test]
    async fn a_request_body_goes_on_to_the_app() {
        let mut app = app(OK).await;
        let proxy = proxy(&[("example.com", "/", false, &[app.port])]).await;

        let answer = proxy
            .ask(b"POST /form HTTP/1.1\r\nHost: example.com\r\nContent-Length: 5\r\n\r\nhello")
            .await;

        assert_eq!(answer.status, 200);
        let request = app.request().await;
        assert_eq!(values(&request, "content-length"), ["5"]);
        assert!(request.ends_with("\r\n\r\nhello"), "{request}");
        proxy.stop().await;
    }

    #[tokio::test]
    async fn a_body_up_to_the_limit_passes_and_one_byte_more_gets_413() {
        let mut app = app(OK).await;
        let limits = Limits {
            body: 5,
            ..Limits::STANDARD
        };
        let table = table_of(&[("example.com", "/", false, &[app.port])]);
        let proxy = proxy_with(Some(table), limits).await;
        let length = |host: &str, length: &str, body: &str| {
            format!("POST / HTTP/1.1\r\nHost: {host}\r\nContent-Length: {length}\r\n\r\n{body}")
        };

        let answer = proxy
            .ask(length("example.com", "5", "hello").as_bytes())
            .await;
        assert_eq!(answer.status, 200);
        assert!(app.request().await.ends_with("\r\n\r\nhello"));
        assert_eq!(app.connections(), 1);

        // Refused on its length alone, whatever the host.
        for refused in [
            length("example.com", "6", ""),
            length("example.com", "18446744073709551000", ""),
            length("elsewhere.example", "6", ""),
        ] {
            let answer = proxy.ask(refused.as_bytes()).await;

            assert_eq!(
                (answer.status, answer.body.as_str()),
                (413, "413 Content Too Large\n"),
                "{refused}"
            );
            assert_eq!(values(&answer.head, "connection"), ["close"]);
        }
        assert_eq!(app.connections(), 1);
        proxy.stop().await;
    }

    #[tokio::test]
    async fn by_default_a_body_may_have_one_gibibyte() {
        let proxy = proxy(&[]).await;
        // Told apart without sending it: there is no such host.
        for (length, status) in [(1_073_741_824_u64, 404), (1_073_741_825, 413)] {
            let request =
                format!("POST / HTTP/1.1\r\nHost: example.com\r\nContent-Length: {length}\r\n\r\n");

            let answer = proxy.ask(request.as_bytes()).await;

            assert_eq!(answer.status, status, "{length}");
        }
        proxy.stop().await;
    }

    /// A fake app that answers once it got `last`, and hands over what it
    /// got when its connection ends.
    async fn reading_app(last: &'static [u8]) -> App {
        serve_app(move |mut stream, requests| async move {
            let mut request = Vec::new();
            while let Ok(1..) = stream.read_buf(&mut request).await {
                if request.ends_with(last) {
                    let _ = stream.write_all(OK.as_bytes()).await;
                }
            }
            let _ = requests.send(String::from_utf8(request).unwrap()).await;
        })
        .await
    }

    #[tokio::test]
    async fn a_chunked_body_is_cut_off_past_the_limit_with_413() {
        const HEAD: &str =
            "POST / HTTP/1.1\r\nHost: example.com\r\nTransfer-Encoding: chunked\r\n\r\n";
        let log = rakitra_testkit::log::capture();
        let limits = Limits {
            body: 5,
            ..Limits::STANDARD
        };
        for (chunks, status) in [
            ("3\r\nabc\r\n2\r\nde\r\n0\r\n\r\n", 200),
            ("3\r\nabc\r\n3\r\ndef\r\n0\r\n\r\n", 413),
        ] {
            let mut app = reading_app(b"0\r\n\r\n").await;
            let table = table_of(&[("example.com", "/", false, &[app.port])]);
            let proxy = proxy_with(Some(table), limits).await;

            let answer = proxy.ask(format!("{HEAD}{chunks}").as_bytes()).await;

            assert_eq!(answer.status, status, "{chunks}");
            if status == 413 {
                assert_eq!(answer.body, "413 Content Too Large\n");
                assert_eq!(values(&answer.head, "connection"), ["close"]);
                // The app sees a body that never ended, and nothing of the
                // chunk that went past the limit.
                let request = app.request().await;
                assert!(!request.contains("def"), "{request}");
                assert!(!request.ends_with("0\r\n\r\n"), "{request}");
            }
            proxy.stop().await;
        }
        assert!(!log.text().contains("WARN"), "{}", log.text());
    }

    #[tokio::test]
    async fn once_the_app_answers_the_visitor_may_pause_its_body() {
        // A two-way stream: the app answers at once, and goes on when the
        // visitor does.
        let app = serve_app(|mut stream, _requests| async move {
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                stream.read_buf(&mut request).await.unwrap();
            }
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nab")
                .await
                .unwrap();
            while !request.ends_with(b"1\r\nx\r\n") {
                if stream.read_buf(&mut request).await.unwrap_or(0) == 0 {
                    return;
                }
            }
            stream.write_all(b"cd").await.unwrap();
            // Open until the proxy is done with it.
            let _ = stream.read_to_end(&mut request).await;
        })
        .await;
        let limits = Limits {
            upload: Duration::from_millis(50),
            ..Limits::STANDARD
        };
        let table = table_of(&[("example.com", "/", false, &[app.port])]);
        let proxy = proxy_with(Some(table), limits).await;
        let mut stream = TcpStream::connect(proxy.address).await.unwrap();
        stream
            .write_all(
                b"POST / HTTP/1.1\r\nHost: example.com\r\nTransfer-Encoding: chunked\r\n\r\n",
            )
            .await
            .unwrap();
        let mut answer = Vec::new();
        while !answer.ends_with(b"\r\n\r\nab") {
            assert!(soon(stream.read_buf(&mut answer)).await.unwrap() > 0);
        }

        // Several times the upload time passes without a byte either way.
        let silent = tokio::time::timeout(Duration::from_millis(250), stream.read_u8()).await;
        assert!(silent.is_err(), "{silent:?}");
        stream.write_all(b"1\r\nx\r\n").await.unwrap();

        let mut rest = [0; 2];
        tokio::time::timeout(Duration::from_secs(5), stream.read_exact(&mut rest))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&rest, b"cd");
        drop(stream);
        proxy.stop().await;
    }

    #[tokio::test]
    async fn an_answer_before_the_whole_body_closes_the_connection_once_that_went_on() {
        // Answers the head, then reads on.
        let mut app = reading_app(b"\r\n\r\n").await;
        let proxy = proxy(&[("example.com", "/", false, &[app.port])]).await;
        let mut stream = BufReader::new(TcpStream::connect(proxy.address).await.unwrap());
        stream
            .get_mut()
            .write_all(b"POST / HTTP/1.1\r\nHost: example.com\r\nContent-Length: 5\r\n\r\n")
            .await
            .unwrap();
        let answer = read_answer(&mut stream).await;
        assert_eq!((answer.status, answer.body.as_str()), (200, "ok"));
        assert_eq!(values(&answer.head, "connection"), ["close"]);

        stream
            .get_mut()
            .write_all(b"helloGET /next HTTP/1.1\r\nHost: example.com\r\n\r\n")
            .await
            .unwrap();

        // Closed without another answer; a reset is fine too.
        let mut rest = Vec::new();
        let _ = soon(stream.read_to_end(&mut rest)).await;
        assert!(rest.is_empty(), "{rest:?}");
        assert!(app.request().await.ends_with("\r\n\r\nhello"));
        proxy.stop().await;
    }

    #[tokio::test]
    async fn a_body_sent_too_slowly_gets_408() {
        let log = rakitra_testkit::log::capture();
        let app = app(OK).await;
        let limits = Limits {
            upload: Duration::from_millis(50),
            ..Limits::STANDARD
        };
        let table = table_of(&[("example.com", "/", false, &[app.port])]);
        let proxy = proxy_with(Some(table), limits).await;

        let answer = proxy
            .ask(b"POST / HTTP/1.1\r\nHost: example.com\r\nContent-Length: 10\r\n\r\nabc")
            .await;

        assert_eq!(
            (answer.status, answer.body.as_str()),
            (408, "408 Request Timeout\n")
        );
        assert_eq!(values(&answer.head, "connection"), ["close"]);
        assert!(!log.text().contains("WARN"), "{}", log.text());
        proxy.stop().await;
    }

    #[tokio::test]
    async fn a_request_without_a_body_reaches_the_app_without_one() {
        let mut app = app(OK).await;
        let proxy = proxy(&[("example.com", "/", false, &[app.port])]).await;

        // hyper never sends a GET chunked; a DELETE it would, unless told
        // the body is already over.
        for method in ["GET", "DELETE"] {
            let raw = format!("{method} / HTTP/1.1\r\nHost: example.com\r\n\r\n");
            assert_eq!(proxy.ask(raw.as_bytes()).await.status, 200, "{method}");

            let request = app.request().await;
            assert!(request.starts_with(method), "{request}");
            assert_eq!(values(&request, "content-length"), Vec::<String>::new());
            assert_eq!(values(&request, "transfer-encoding"), Vec::<String>::new());
        }
        proxy.stop().await;
    }

    #[tokio::test]
    async fn an_empty_answer_reaches_the_visitor_empty_and_frees_the_connection() {
        for reply in [
            "HTTP/1.1 204 No Content\r\n\r\n",
            "HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n",
        ] {
            let app = app(reply).await;
            let proxy = proxy(&[("example.com", "/", false, &[app.port])]).await;

            let answer = proxy.get("example.com", "/").await;

            assert!(answer.body.is_empty(), "{reply}");
            assert_eq!(
                values(&answer.head, "transfer-encoding"),
                Vec::<String>::new()
            );
            assert_eq!(proxy.forwarder.pool().idle(), 1, "{reply}");
            proxy.stop().await;
        }
    }

    #[tokio::test]
    async fn upstreams_take_turns() {
        let mut first = app(OK).await;
        let mut second = app(OK).await;
        let proxy = proxy(&[("example.com", "/", false, &[first.port, second.port])]).await;

        for _ in 0..2 {
            assert_eq!(proxy.get("example.com", "/").await.status, 200);
            assert_eq!(proxy.get("example.com", "/").await.status, 200);
            first.request().await;
            second.request().await;
        }
        proxy.stop().await;
    }

    #[tokio::test]
    async fn a_finished_upstream_connection_serves_the_next_request() {
        for reply in [OK, "HTTP/1.1 204 No Content\r\n\r\n"] {
            let app = app(reply).await;
            let proxy = proxy(&[("example.com", "/", false, &[app.port])]).await;

            for _ in 0..3 {
                proxy.get("example.com", "/").await;
            }

            assert_eq!(app.connections(), 1, "{reply}");
            assert_eq!(proxy.forwarder.pool().idle(), 1, "{reply}");
            proxy.stop().await;
        }
    }

    #[tokio::test]
    async fn a_keep_alive_client_sends_several_requests_on_one_connection() {
        let mut app = app(OK).await;
        let proxy = proxy(&[("example.com", "/", false, &[app.port])]).await;
        let mut stream = BufReader::new(TcpStream::connect(proxy.address).await.unwrap());

        for target in ["/one", "/two"] {
            stream
                .get_mut()
                .write_all(format!("GET {target} HTTP/1.1\r\nHost: example.com\r\n\r\n").as_bytes())
                .await
                .unwrap();
            assert_eq!(read_answer(&mut stream).await.body, "ok");
            assert!(app.request().await.starts_with(&format!("GET {target} ")));
        }
        proxy.stop().await;
    }

    #[tokio::test]
    async fn plain_http_never_reaches_the_panel_and_moves_to_https() {
        let table: RouteTable = serde_json::from_str(
            r#"{"revision":1,"routes":[{"host":"panel.example","path_prefix":"/","strip_prefix":false,"upstreams":["panel"]}]}"#,
        )
        .unwrap();
        // A socket that would answer if the request were sent on.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("panel.sock");
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        let forwarder = Forwarder::new(Arc::new(Routes::new(Some(table))), None, Limits::STANDARD)
            .with_panel(path);
        let proxy = proxy_for(forwarder, Limits::STANDARD, conn::Listener::plain).await;

        let answer = proxy.get("panel.example", "/a%20b?c=d").await;

        assert_eq!(answer.status, 308);
        assert_eq!(
            values(&answer.head, "location"),
            ["https://panel.example/a%20b?c=d"]
        );
        // Once the proxy is stopped, a connection it had made is queued.
        proxy.stop().await;
        let asked =
            std::future::poll_fn(|cx| std::task::Poll::Ready(listener.poll_accept(cx).is_ready()))
                .await;
        assert!(!asked, "the panel was asked");
    }
}
