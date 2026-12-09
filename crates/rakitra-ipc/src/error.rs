//! The one error type of the IPC layer.

use std::io;
use std::time::Duration;

use crate::Rejection;

/// Everything that can go wrong while talking to another Rakitra binary.
///
/// Messages are lowercase and never contain message contents: a frame may
/// carry secrets, and errors end up in logs.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum IpcError {
    /// The peer closed the connection between two frames.
    #[error("ipc peer closed the connection")]
    Closed,
    /// The peer closed the connection in the middle of a frame.
    #[error("ipc peer closed the connection in the middle of a frame")]
    Truncated,
    /// A frame announced a payload of zero bytes.
    #[error("ipc frame is empty")]
    EmptyFrame,
    /// A frame is larger than the link allows.
    #[error("ipc frame of {len} bytes exceeds the limit of {max} bytes")]
    FrameTooLarge {
        /// The payload length that was announced; for an outgoing message,
        /// the length reached when encoding passed the limit.
        len: usize,
        /// The largest payload length allowed.
        max: usize,
    },
    /// Reading or writing a whole frame took longer than allowed.
    #[error("ipc frame was not completed within {after:?}")]
    TimedOut {
        /// The time limit that ran out.
        after: Duration,
    },
    /// [`Limits`](crate::Limits) were asked for a maximum frame length of
    /// zero or above [`MAX_FRAME_LEN`](crate::MAX_FRAME_LEN).
    #[error(
        "ipc frame limit must be between 1 and {} bytes, got {max_len}",
        crate::MAX_FRAME_LEN
    )]
    InvalidLimit {
        /// The maximum length that was asked for.
        max_len: usize,
    },
    /// The socket failed.
    #[error("ipc socket i/o failed")]
    Io(#[source] io::Error),
    /// The payload is not a JSON object.
    #[error("ipc message is not a json object")]
    NotAnObject,
    /// The payload has no protocol version field.
    #[error("ipc message carries no protocol version")]
    MissingVersion,
    /// The peer speaks another protocol version.
    #[error(
        "ipc protocol version mismatch: this side speaks version {ours}, the peer speaks version {theirs}"
    )]
    VersionMismatch {
        /// The version this binary speaks.
        ours: u16,
        /// The version found in the peer's message.
        theirs: u16,
    },
    /// The payload does not match the message type expected here.
    ///
    /// Only the position is kept: the JSON parser's own message can quote
    /// values from the payload, and the payload may carry secrets.
    #[error("ipc message does not match the expected message type at line {line}, column {column}")]
    InvalidMessage {
        /// The line of the payload where parsing stopped (1-based).
        line: usize,
        /// The column of that line where parsing stopped (1-based).
        column: usize,
    },
    /// The peer refused our message and said why.
    #[error("ipc peer rejected the message: {reason}")]
    Rejected {
        /// The reason the peer gave.
        reason: Rejection,
    },
    /// A message could not be turned into JSON.
    #[error("ipc message could not be serialized")]
    Serialize(#[source] serde_json::Error),
    /// The operating system did not report who is on the other end.
    #[error("could not read the credentials of the ipc peer")]
    PeerCredentials(#[source] io::Error),
    /// The peer runs as a user that may not use this socket.
    #[error("ipc peer runs as uid {uid}, only uid {allowed} is allowed")]
    PeerNotAllowed {
        /// The peer's user id.
        uid: u32,
        /// The only user id accepted on this socket.
        allowed: u32,
    },
}
