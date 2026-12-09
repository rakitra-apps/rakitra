//! Versioned protocol for the Unix domain sockets between Rakitra binaries.
//!
//! The wire format is fixed by ADR 0002 (`docs/adr/0002-ipc-wire-format.md`):
//!
//! - a frame is a 4-byte big-endian length (1 byte to 1 MiB) and a JSON
//!   payload ([`read_frame`], [`write_frame`]);
//! - the payload is an [`Envelope`], `{"v":1,"id":"…","body":…}`, whose
//!   version must equal [`PROTOCOL_VERSION`] exactly;
//! - a server checks who connected ([`require_peer_uid`]) before it reads
//!   anything, and every read and write has a time limit.
//!
//! The decoding functions take plain byte slices, so fuzz targets and tests
//! can drive them without a socket.

#![deny(clippy::arithmetic_side_effects)]

mod envelope;
mod error;
mod frame;
#[cfg(unix)]
mod peer;

pub use envelope::{Envelope, PROTOCOL_VERSION, receive, send};
pub use error::IpcError;
pub use frame::{MAX_FRAME_LEN, PREFIX_LEN, payload_len, prefix_for, read_frame, write_frame};
#[cfg(unix)]
pub use peer::require_peer_uid;
