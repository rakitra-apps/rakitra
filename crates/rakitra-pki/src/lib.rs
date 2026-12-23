//! Rakitra's internal certificate authority for workers (ADR 0026,
//! `docs/01-architecture.md#multi-server`).
//!
//! - The main server holds one CA, made on the first `rakitra server add`.
//!   It signs only client certificates for workers, each naming one worker
//!   (`CN` and DNS name), valid for [`WORKER_VALIDITY_SECS`], for the
//!   `clientAuth` purpose and nothing else.
//! - A worker makes its own key and sends only a signed request (CSR). The
//!   key never leaves it, and the CA never sees it.
//! - A signed request must verify against its own public key, so a request
//!   cannot be made for a key its maker does not hold. The name and every
//!   extension of the request are ignored: what the certificate says comes
//!   from the main server alone.
//! - A join token proves that the person who made it at the main server
//!   sent the worker. Only its SHA-256 is kept; it is single-use and short
//!   lived, which the database enforces ([`JoinToken`]).
//!
//! This crate does no I/O except reading the system's random source.

#![cfg_attr(all(coverage_nightly, test), feature(coverage_attribute))]
#![deny(clippy::arithmetic_side_effects)]

mod ca;
mod error;
mod token;

pub use ca::{
    CA_VALIDITY_SECS, Ca, Identity, Issued, RENEW_ALLOWED_SECS, RENEW_WITHIN_SECS,
    WORKER_VALIDITY_SECS, WorkerRequest, identity_of, not_after_of,
};
pub use error::PkiError;
pub use token::{JOIN_TOKEN_TTL_SECS, JoinToken, TOKEN_PREFIX};
