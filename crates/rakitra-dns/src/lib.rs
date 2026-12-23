//! DNS-01 for ACME (ADR 0042).
//!
//! This crate holds what every DNS provider shares: validated names
//! ([`ZoneName`], [`RecordName`]), the TXT value a challenge needs
//! ([`TxtValue`]), the [`DnsProvider`] trait, and the choice of a provider per
//! name ([`Registry`]). The providers themselves come later (steps 9.2 and
//! 9.3), and the order flow lives in `rakitrad`.

// Lets the branch coverage job leave test code out (docs/dev/testing.md#coverage).
#![cfg_attr(all(coverage_nightly, test), feature(coverage_attribute))]
#![deny(clippy::arithmetic_side_effects)]

mod acme_dns;
mod b64;
mod build;
mod http;
mod name;
mod propagation;
mod provider;
mod providers;
mod registry;
mod rfc2136;
mod transport;
mod tsig;
mod txt;
mod wire;

#[cfg(any(test, feature = "testing"))]
mod fake;
#[cfg(any(test, feature = "testing"))]
mod fake_dns;
#[cfg(any(test, feature = "testing"))]
mod fake_http;

pub use acme_dns::AcmeDns;
pub use build::{BuildError, KINDS, build, build_with};
pub use http::{
    BODY_MAX, CALL_WAIT, Http, HttpError, Https, Method, Request as HttpRequest,
    Response as HttpResponse,
};
pub use name::{NameError, RecordName, ZoneName};
pub use propagation::{Propagation, PropagationError, Resolve, System, Timing, parse_resolv_conf};
pub use provider::{BoxFuture, DnsError, DnsProvider, HandleError, RecordHandle};
pub use providers::cloudflare::Cloudflare;
pub use providers::desec::Desec;
pub use providers::digitalocean::DigitalOcean;
pub use providers::gcloud::GoogleCloud;
pub use providers::hetzner::Hetzner;
pub use providers::linode::Linode;
pub use providers::route53::Route53;
pub use providers::vultr::Vultr;
pub use registry::Registry;
pub use rfc2136::Rfc2136;
pub use transport::{Client, Network, QueryError, Transport};
pub use txt::{TxtError, TxtValue};
pub use wire::{
    Data, Kind, MESSAGE_MAX, Rcode, Record, Response, WireError, decode_response, encode_query,
};

#[cfg(any(test, feature = "testing"))]
pub use fake::FakeProvider;
#[cfg(any(test, feature = "testing"))]
pub use fake_dns::{Behavior, FakeDns, RESOLVER};
#[cfg(any(test, feature = "testing"))]
pub use fake_http::FakeHttp;
