//! A CA that lives in the test process: it answers the requests of
//! `instant-acme` with what RFC 8555 says, without signatures or a network.
//! It checks that what the client published is what a real CA would look for.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};

use instant_acme::{BodyWrapper, BytesResponse, Error, HttpClient};
use rakitra_dns::FakeProvider;
use rakitra_ipc::proxy::{Challenge, ChallengeList};
use tokio::sync::watch;

pub(super) const DIRECTORY: &str = "https://ca.test/directory";

/// How the CA behaves.
#[derive(Debug, Clone, Default)]
pub(super) struct Mode {
    /// Challenge types it refuses to validate, whatever is published.
    pub(super) rejects: Vec<&'static str>,
    /// The kind of problem it answers a new order with.
    pub(super) order_problem: Option<(u16, &'static str)>,
    /// What is wrong with the connection, if anything.
    pub(super) fault: Option<Fault>,
    /// It refuses to say how a validation went, with this status.
    pub(super) poll_problem: Option<u16>,
    /// A validation never finishes.
    pub(super) never_validates: bool,
    /// What it offers for the name.
    pub(super) offer: Offer,
}

/// What the CA puts in an order.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Offer {
    /// A pending authorization with every challenge.
    #[default]
    Normal,
    /// The same, without HTTP-01.
    NoHttp,
    /// Two authorizations for one name.
    Two,
    /// An authorization that is valid already.
    AlreadyValid,
    /// An order it calls done before anything was finalized.
    OrderValid,
}

/// How the connection to the CA fails.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Fault {
    /// It is down: every request fails.
    Down,
    /// A request is taken and never answered.
    Hang,
    /// The first this many requests are answered; every later one fails.
    DownAfter(usize),
}

#[derive(Debug, Default)]
struct State {
    mode: Mode,
    /// Every request as `METHOD path`.
    log: Vec<String>,
    accounts: u32,
    orders: u32,
    /// For each order, the challenge type asked for and whether it passed.
    validated: HashMap<u32, (String, bool)>,
    /// The orders that were finalized.
    finalized: Vec<u32>,
}

/// Status, headers and body of one answer.
type Reply = (u16, Vec<(&'static str, String)>, String);

/// The fake, as `instant-acme` sees it, and its handle for the test.
#[derive(Clone)]
pub(super) struct FakeCa {
    state: Arc<Mutex<State>>,
    seen: watch::Receiver<ChallengeList>,
    chain: Arc<String>,
    /// Where it looks for a DNS-01 answer: the records of this provider.
    dns: Option<Arc<FakeProvider>>,
}

impl FakeCa {
    /// A CA that looks at `seen` for what a client published, and sends
    /// `chain` as every certificate.
    pub(super) fn new(mode: Mode, seen: watch::Receiver<ChallengeList>, chain: String) -> Self {
        let state = State {
            mode,
            ..State::default()
        };
        Self {
            state: Arc::new(Mutex::new(state)),
            seen,
            chain: Arc::new(chain),
            dns: None,
        }
    }

    /// The CA validates DNS-01 by looking for the challenge name among the
    /// records of `provider`.
    pub(super) fn with_dns(mut self, provider: Arc<FakeProvider>) -> Self {
        self.dns = Some(provider);
        self
    }

    /// From now on the CA answers nothing.
    pub(super) fn set_down(&self) {
        self.state().mode.fault = Some(Fault::Down);
    }

    /// From now on a request is taken and never answered.
    pub(super) fn set_fault(&self, fault: Option<Fault>) {
        let mut state = self.state();
        state.log.clear();
        state.mode.fault = fault;
    }

    pub(super) fn set_hang(&self) {
        self.state().mode.fault = Some(Fault::Hang);
    }

    /// Writes `what` in the log, between the requests.
    pub(super) fn note(&self, what: &str) {
        self.state().log.push(what.to_owned());
    }

    pub(super) fn log(&self) -> Vec<String> {
        self.state().log.clone()
    }

    pub(super) fn accounts(&self) -> u32 {
        self.state().accounts
    }

    pub(super) fn orders(&self) -> u32 {
        self.state().orders
    }

    /// The challenge types the CA validated, in order, with the verdicts.
    pub(super) fn validations(&self) -> Vec<(String, bool)> {
        let state = self.state();
        let mut numbers: Vec<_> = state.validated.keys().copied().collect();
        numbers.sort_unstable();
        numbers.iter().map(|n| state.validated[n].clone()).collect()
    }

    pub(super) fn finalized(&self) -> usize {
        self.state().finalized.len()
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn answer(&self, method: &str, path: &str) -> Result<Reply, Error> {
        let mut state = self.state();
        state.log.push(format!("{method} {path}"));
        let served = state.log.len().saturating_sub(1);
        if matches!(state.mode.fault, Some(Fault::DownAfter(n)) if served >= n)
            || state.mode.fault == Some(Fault::Down)
        {
            return Err(Error::Other(Box::new(std::io::Error::other(
                "connection refused",
            ))));
        }
        let url = |tail: &str| format!("https://ca.test{tail}");
        let nonce = ("Replay-Nonce", "nonce".to_owned());
        let body = |status, json: String| Ok((status, vec![nonce.clone()], json));
        match (method, path) {
            ("GET", "/directory") => body(
                200,
                format!(
                    r#"{{"newNonce":"{}","newAccount":"{}","newOrder":"{}"}}"#,
                    url("/nonce"),
                    url("/account/new"),
                    url("/order/new")
                ),
            ),
            ("HEAD", "/nonce") => body(200, String::new()),
            ("POST", "/account/new") => {
                state.accounts = state.accounts.saturating_add(1);
                let location = url(&format!("/account/{}", state.accounts));
                Ok((
                    201,
                    vec![nonce, ("Location", location)],
                    r#"{"status":"valid"}"#.to_owned(),
                ))
            }
            ("POST", "/order/new") => {
                if let Some((status, kind)) = state.mode.order_problem {
                    return Ok(problem(status, kind, nonce));
                }
                state.orders = state.orders.saturating_add(1);
                let location = url(&format!("/order/{}", state.orders));
                Ok((
                    201,
                    vec![nonce, ("Location", location)],
                    order_json(
                        state.orders,
                        "pending",
                        false,
                        state.mode.offer == Offer::Two,
                    ),
                ))
            }
            ("POST", p) if p.starts_with("/authz/") => {
                let n = number(p);
                let status = if state.mode.offer == Offer::AlreadyValid {
                    "valid"
                } else {
                    "pending"
                };
                body(
                    200,
                    authz_json(n, status, state.mode.offer == Offer::NoHttp),
                )
            }
            ("POST", p) if p.starts_with("/challenge/") => {
                // /challenge/<order>/<type>
                let mut parts = p.trim_start_matches("/challenge/").split('/');
                let n: u32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
                let kind = parts.next().unwrap_or_default().to_owned();
                let published = if kind == "dns-01" {
                    self.dns
                        .as_ref()
                        .is_some_and(|provider| !provider.records().is_empty())
                } else {
                    published_for(&self.seen.borrow(), n, &kind)
                };
                let passes = published && !state.mode.rejects.iter().any(|r| *r == kind);
                state.validated.insert(n, (kind.clone(), passes));
                body(
                    200,
                    format!(
                        r#"{{"type":"{kind}","url":"{}","token":"token-{n}","status":"processing"}}"#,
                        url(p)
                    ),
                )
            }
            ("POST", p) if p.starts_with("/order/") => {
                let n = number(p);
                if let (Some(status), true) =
                    (state.mode.poll_problem, state.validated.contains_key(&n))
                {
                    return Ok(problem(status, "about:blank", nonce));
                }
                let status = order_status(&state, n);
                body(200, order_json(n, status, status == "valid", false))
            }
            ("POST", p) if p.starts_with("/finalize/") => {
                let n = number(p);
                state.finalized.push(n);
                body(200, order_json(n, "valid", true, false))
            }
            // The one request left is for the certificate.
            _ => Ok((200, vec![nonce], self.chain.as_ref().clone())),
        }
    }
}

/// How the CA says order `n` stands.
fn order_status(state: &State, n: u32) -> &'static str {
    match state.validated.get(&n) {
        _ if state.mode.never_validates => "pending",
        _ if state.mode.offer == Offer::OrderValid => "valid",
        None | Some((_, true)) if state.finalized.contains(&n) => "valid",
        None if state.mode.offer == Offer::AlreadyValid => "ready",
        None => "pending",
        Some((_, false)) => "invalid",
        Some((_, true)) => "ready",
    }
}

/// An ACME problem document as the answer.
fn problem(status: u16, kind: &str, nonce: (&'static str, String)) -> Reply {
    (
        status,
        vec![nonce],
        format!(r#"{{"type":"{kind}","detail":"too many","status":{status}}}"#),
    )
}

/// The number at the end of a path.
fn number(path: &str) -> u32 {
    path.rsplit('/')
        .next()
        .and_then(|tail| tail.parse().ok())
        .unwrap_or(0)
}

fn order_json(n: u32, status: &str, with_certificate: bool, two: bool) -> String {
    let certificate = if with_certificate {
        format!(r#","certificate":"https://ca.test/certificate/{n}""#)
    } else {
        String::new()
    };
    let mut authorizations = vec![format!(r#""https://ca.test/authz/{n}""#)];
    if two {
        let other = n.saturating_add(100);
        authorizations.push(format!(r#""https://ca.test/authz/{other}""#));
    }
    let authorizations = authorizations.join(",");
    // A CA like Pebble explains an invalid order in the order itself.
    let error = r#","error":{"type":"urn:ietf:params:acme:error:unauthorized","detail":"validation failed","status":403}"#;
    let certificate = format!(
        "{certificate}{}",
        ["", error][usize::from(status == "invalid")]
    );
    format!(
        r#"{{"status":"{status}","identifiers":[{{"type":"dns","value":"example.com"}}],"authorizations":[{authorizations}],"finalize":"https://ca.test/finalize/{n}"{certificate}}}"#
    )
}

fn authz_json(n: u32, status: &str, no_http: bool) -> String {
    let challenge = |kind: &str| {
        format!(
            r#"{{"type":"{kind}","url":"https://ca.test/challenge/{n}/{kind}","token":"token-{n}","status":"pending"}}"#
        )
    };
    let mut challenges = vec![challenge("tls-alpn-01"), challenge("dns-01")];
    if !no_http {
        challenges.insert(0, challenge("http-01"));
    }
    format!(
        r#"{{"identifier":{{"type":"dns","value":"example.com"}},"status":"{status}","challenges":[{}]}}"#,
        challenges.join(",")
    )
}

/// Whether the client published what a CA would look for, for order `n`.
fn published_for(list: &ChallengeList, n: u32, kind: &str) -> bool {
    list.as_slice()
        .iter()
        .any(|challenge| match (challenge, kind) {
            (
                Challenge::Http01 {
                    host,
                    key_authorization,
                    ..
                },
                "http-01",
            ) => {
                host.as_str() == "example.com"
                    && key_authorization
                        .as_str()
                        .starts_with(&format!("token-{n}."))
            }
            (Challenge::TlsAlpn01 { host, chain, .. }, "tls-alpn-01") => {
                host.as_str() == "example.com" && chain.as_str().contains("BEGIN CERTIFICATE")
            }
            _ => false,
        })
}

impl HttpClient for FakeCa {
    fn request(
        &self,
        req: http::Request<BodyWrapper<bytes::Bytes>>,
    ) -> Pin<Box<dyn Future<Output = Result<BytesResponse, Error>> + Send>> {
        let hang = self.state().mode.fault == Some(Fault::Hang);
        let answer = self.answer(req.method().as_str(), req.uri().path());
        Box::pin(async move {
            if hang {
                std::future::pending::<()>().await;
            }
            let (status, headers, body) = answer?;
            let mut builder = http::Response::builder().status(status);
            for (name, value) in headers {
                builder = builder.header(name, value);
            }
            let (parts, ()) = builder
                .body(())
                .map_err(|e| Error::Other(Box::new(e)))?
                .into_parts();
            Ok(BytesResponse {
                parts,
                body: Box::new(bytes::Bytes::from(body)),
            })
        })
    }
}
