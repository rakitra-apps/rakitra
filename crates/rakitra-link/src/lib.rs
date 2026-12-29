//! The channel between a worker and main (ADR 0027).
//!
//! A worker opens one TCP connection to main's port 443 and speaks TLS 1.3
//! with the ALPN protocol [`ALPN`]. `rakitra-proxy` hands that connection,
//! unread, to `rakitrad`, which ends the TLS itself and asks for the
//! worker's client certificate. Both sides check the other against the
//! internal CA of ADR 0026 and nothing else: a certificate from a public CA
//! is never accepted.
//!
//! On top of TLS, messages are [`rakitra_ipc`] frames of JSON ([`Message`]).
//! The first is the worker's [`Message::Hello`], answered by
//! [`Message::Welcome`] or [`Message::Refused`]. Then each side keeps the
//! channel alive with [`Message::Ping`] and [`Message::Pong`]; a side that
//! hears nothing for [`IDLE_LIMIT`] closes it.
//!
//! Nothing here is cancel-safe: after any error, close the channel.

// Lets the branch coverage job leave test code out (docs/dev/testing.md#coverage).
#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
#![deny(clippy::arithmetic_side_effects)]

mod backoff;
mod message;
mod tls;

pub use backoff::Backoff;
pub use message::{
    ALPN, CopyBounds, DiskOutcome, DiskRequest, FRAME_LIMIT, HEARTBEAT_EVERY, IDLE_LIMIT, Message,
    Outcome, PROTOCOL_VERSION, ProxyOutcome, Refusal, SealedVar, UPLOAD_CHUNK, WireImageSource,
    WirePlan, WireStart, accept_hello, decode_chunk, encode_chunk, env_parts, may_relay, receive,
    send,
};
pub use tls::{LinkError, SERVER_NAME, client_config, connect, server_config};
