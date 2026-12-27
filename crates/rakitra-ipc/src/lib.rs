//! Versioned protocol for the Unix domain sockets between Rakitra binaries.
//!
//! The wire format is fixed by ADR 0002 (`docs/adr/0002-ipc-wire-format.md`):
//!
//! - a frame is a 4-byte big-endian length and a JSON payload
//!   ([`read_frame`], [`write_frame`]); each link sets its own [`Limits`],
//!   at most 1 MiB per frame;
//! - the payload is an [`Envelope`], `{"v":21,"id":"…","body":…}`, whose
//!   version must equal [`PROTOCOL_VERSION`] exactly, or a refusal
//!   ([`Rejection`], [`send_rejection`]);
//! - one connection carries one request and one response;
//! - both ends check who is on the other side ([`require_peer_uid`]) before
//!   they read or write anything, and every frame has a time limit.
//!
//! Nothing here is cancel-safe: after any error or cancellation, close the
//! connection.
//!
//! The decoding functions take plain byte slices, so fuzz targets and tests
//! can drive them without a socket.

// Lets the branch coverage job leave test code out (docs/dev/testing.md#coverage).
#![cfg_attr(all(coverage_nightly, test), feature(coverage_attribute))]
#![deny(clippy::arithmetic_side_effects)]

mod build;
mod certificate;
mod challenge;
mod create;
mod envelope;
mod error;
mod frame;
pub mod helper;
mod images;
mod inventory;
mod items;
mod manage;
pub mod network;
#[cfg(unix)]
mod peer;
pub mod proxy;
mod services;
mod terminal;

pub use create::{
    BadSpec, ContainerSpec, EnvPair, EnvValue, PodSpec, PortMapping, PortProtocol, RestartChoice,
    VolumeMount,
};
pub use envelope::{Envelope, PROTOCOL_VERSION, Rejection, receive, send, send_rejection};
pub use error::IpcError;
pub use frame::{
    Limits, MAX_FRAME_LEN, PREFIX_LEN, payload_len, prefix_for, read_frame, write_frame,
};
pub use images::{BadImageText, ImageSelector, RegistryHost, RegistryPassword, RegistryUser};
pub use inventory::{
    InventoryItem, InventorySource, MAX_INVENTORY_BYTES, MAX_INVENTORY_ITEMS, ResourceKind,
};
pub use items::{ContainerItem, ItemBytes, ItemData, ItemTooLong, MAX_CONTAINER_ITEMS};
pub use manage::{
    ActionTarget, BadResourceName, ContainerAction, ContainerDetail, ContainerLogLine,
    ContainerUsage, Engine, MAX_CONTAINER_LOG_LINES, MAX_RESOURCE_NAME, ResourceName,
};
#[cfg(unix)]
pub use peer::require_peer_uid;
pub use services::{BadUnitName, MAX_SERVICE_UNIT, UnitAction, UnitInfo, UnitName};
pub use terminal::{
    BadSize, ChunkTooLong, MAX_TERMINAL_CHUNK, MAX_TERMINAL_SIDE, TerminalData, TerminalSize,
};
