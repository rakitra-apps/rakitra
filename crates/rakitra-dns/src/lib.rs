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

mod name;
mod provider;
mod registry;
mod txt;
mod wire;

#[cfg(any(test, feature = "testing"))]
mod fake;

pub use name::{NameError, RecordName, ZoneName};
pub use provider::{BoxFuture, DnsError, DnsProvider, HandleError, RecordHandle};
pub use registry::Registry;
pub use txt::{TxtError, TxtValue};
pub use wire::{
    Data, Kind, MESSAGE_MAX, Rcode, Record, Response, WireError, decode_response, encode_query,
};

#[cfg(any(test, feature = "testing"))]
pub use fake::FakeProvider;
