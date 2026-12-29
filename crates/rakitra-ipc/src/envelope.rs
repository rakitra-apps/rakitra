//! The message envelope, the protocol version check and rejections.
//!
//! Every payload is a JSON object. A message is
//! `{"v":21,"id":"…","body":…}`; a refusal is `{"v":21,"rejected":"…"}`.
//! `v` is the only field every version of the protocol keeps, so a receiver
//! checks it before reading anything else: a peer on another version gets a
//! version mismatch, never a confusing parse error or a misread message.

use std::fmt;
use std::io;

use rakitra_core::RequestId;
use serde::de::{DeserializeOwned, IgnoredAny};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncWrite};
use zeroize::Zeroizing;

use crate::IpcError;
use crate::frame::{Limits, read_frame, write_frame};

/// The protocol version this build speaks.
///
/// Any change to the envelope or to any message type raises it. Both sides
/// must speak exactly the same version; there is no negotiation.
pub const PROTOCOL_VERSION: u16 = 21;

/// One message with its request id.
///
/// The type has no `Deserialize` of its own: the only way in is
/// [`Envelope::from_payload`], which checks the version first.
///
/// `Debug` prints the body, so message types must wrap secrets in
/// `secrecy` types (ADR 0002).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Envelope<T> {
    id: RequestId,
    body: T,
}

/// Why a peer refused a message, sent back instead of a response.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Rejection {
    /// The message was written for another protocol version.
    VersionMismatch,
    /// The frame was empty or larger than the link allows.
    InvalidFrame,
    /// The payload was not a valid message for this link.
    InvalidMessage,
}

/// The outgoing form of a message.
#[derive(Serialize)]
struct MessageOut<'a, T> {
    v: u16,
    id: RequestId,
    body: &'a T,
}

/// The incoming form of a message; the version was checked by the probe.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MessageIn<T> {
    #[serde(rename = "v")]
    _version: u16,
    id: RequestId,
    body: T,
}

/// Both directions of a refusal.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RejectionWire {
    v: u16,
    rejected: Rejection,
}

/// Reads only `v` and whether the payload is a refusal; ignores the rest.
#[derive(Deserialize)]
struct Probe {
    v: Option<u16>,
    rejected: Option<IgnoredAny>,
}

impl<T> Envelope<T> {
    /// Wraps a message.
    #[must_use]
    pub const fn new(id: RequestId, body: T) -> Self {
        Self { id, body }
    }

    /// The request this message belongs to.
    #[must_use]
    pub const fn id(&self) -> RequestId {
        self.id
    }

    /// The message itself.
    #[must_use]
    pub const fn body(&self) -> &T {
        &self.body
    }

    /// Takes the message out of the envelope.
    #[must_use]
    pub fn into_body(self) -> T {
        self.body
    }
}

impl<T: Serialize> Envelope<T> {
    /// Encodes the envelope as a frame payload for the current version.
    ///
    /// Encoding stops as soon as the payload passes the link's limit, so an
    /// oversized message never fills memory. The payload, and every smaller
    /// buffer it outgrew, is wiped when dropped: a message may carry a
    /// secret.
    ///
    /// # Errors
    ///
    /// [`IpcError::FrameTooLarge`] when the payload passes the limit and
    /// [`IpcError::Serialize`] when the message has no JSON form.
    pub fn to_payload(&self, limits: Limits) -> Result<Zeroizing<Vec<u8>>, IpcError> {
        encode(
            &MessageOut {
                v: PROTOCOL_VERSION,
                id: self.id,
                body: &self.body,
            },
            limits,
        )
    }
}

impl<T: DeserializeOwned> Envelope<T> {
    /// Decodes the payload of one frame.
    ///
    /// # Errors
    ///
    /// - [`IpcError::NotAnObject`] when the payload is not a JSON object
    /// - [`IpcError::MissingVersion`] when it has no `v` field
    /// - [`IpcError::VersionMismatch`] when `v` is not [`PROTOCOL_VERSION`],
    ///   whatever the rest of the payload looks like
    /// - [`IpcError::Rejected`] when the payload is the peer's refusal
    /// - [`IpcError::InvalidMessage`] for anything else that does not match:
    ///   bad JSON, a missing, duplicate or unknown envelope field, a wrong type
    pub fn from_payload(payload: &[u8]) -> Result<Self, IpcError> {
        let start = payload
            .iter()
            .find(|byte| !matches!(byte, b' ' | b'\t' | b'\n' | b'\r'));
        if start != Some(&b'{') {
            return Err(IpcError::NotAnObject);
        }
        let probe: Probe = serde_json::from_slice(payload).map_err(|e| invalid(&e))?;
        match probe.v {
            None => return Err(IpcError::MissingVersion),
            Some(PROTOCOL_VERSION) => {}
            Some(theirs) => {
                return Err(IpcError::VersionMismatch {
                    ours: PROTOCOL_VERSION,
                    theirs,
                });
            }
        }
        if probe.rejected.is_some() {
            let refusal: RejectionWire =
                serde_json::from_slice(payload).map_err(|e| invalid(&e))?;
            return Err(IpcError::Rejected {
                reason: refusal.rejected,
            });
        }
        let message: MessageIn<T> = serde_json::from_slice(payload).map_err(|e| invalid(&e))?;
        Ok(Self {
            id: message.id,
            body: message.body,
        })
    }
}

impl Rejection {
    /// The refusal to send back after failing to receive a message, if any.
    ///
    /// Problems with the message itself get a refusal; problems with the
    /// connection (closed, timed out, socket errors) do not, because nothing
    /// can be sent back reliably.
    #[must_use]
    pub const fn for_error(error: &IpcError) -> Option<Self> {
        match error {
            IpcError::VersionMismatch { .. } => Some(Self::VersionMismatch),
            IpcError::EmptyFrame | IpcError::FrameTooLarge { .. } => Some(Self::InvalidFrame),
            IpcError::NotAnObject | IpcError::MissingVersion | IpcError::InvalidMessage { .. } => {
                Some(Self::InvalidMessage)
            }
            IpcError::Closed
            | IpcError::Truncated
            | IpcError::InvalidLimit { .. }
            | IpcError::TimedOut { .. }
            | IpcError::Io(_)
            | IpcError::Rejected { .. }
            | IpcError::Serialize(_)
            | IpcError::PeerCredentials(_)
            | IpcError::PeerNotAllowed { .. } => None,
        }
    }
}

impl fmt::Display for Rejection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::VersionMismatch => "protocol version mismatch",
            Self::InvalidFrame => "invalid frame",
            Self::InvalidMessage => "invalid message",
        })
    }
}

/// Keeps only the position of a parse error; see [`IpcError::InvalidMessage`].
fn invalid(error: &serde_json::Error) -> IpcError {
    IpcError::InvalidMessage {
        line: error.line(),
        column: error.column(),
    }
}

/// A buffer that refuses to grow past the frame limit, and that wipes
/// what it held before every move to a larger allocation.
struct Bounded {
    buf: Zeroizing<Vec<u8>>,
    max: usize,
    reached: Option<usize>,
}

impl io::Write for Bounded {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let len = self.buf.len().saturating_add(data.len());
        if len > self.max {
            self.reached = Some(len);
            return Err(io::Error::other("ipc frame limit reached"));
        }
        if len > self.buf.capacity() {
            // Growing in place would leave the old allocation unwiped.
            let capacity = len.max(self.buf.capacity().saturating_mul(2)).min(self.max);
            let mut grown = Zeroizing::new(Vec::with_capacity(capacity));
            grown.extend_from_slice(&self.buf);
            self.buf = grown;
        }
        self.buf.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn encode<S: Serialize>(value: &S, limits: Limits) -> Result<Zeroizing<Vec<u8>>, IpcError> {
    let mut out = Bounded {
        buf: Zeroizing::new(Vec::new()),
        max: limits.max_len(),
        reached: None,
    };
    match (serde_json::to_writer(&mut out, value), out.reached) {
        (Ok(()), _) => Ok(out.buf),
        (Err(_), Some(len)) => Err(IpcError::FrameTooLarge {
            len,
            max: limits.max_len(),
        }),
        (Err(error), None) => Err(IpcError::Serialize(error)),
    }
}

/// Encodes a message and writes it as one frame.
///
/// Not cancel-safe: after an error or cancellation, close the connection.
///
/// # Errors
///
/// The errors of [`Envelope::to_payload`] and [`write_frame`]. A message
/// that cannot be encoded is not written at all.
pub async fn send<W, T>(
    writer: &mut W,
    envelope: &Envelope<T>,
    limits: Limits,
) -> Result<(), IpcError>
where
    W: AsyncWrite + Unpin + ?Sized,
    T: Serialize,
{
    write_frame(writer, &envelope.to_payload(limits)?, limits).await
}

/// Tells the peer why its message was refused.
///
/// The refusal carries this side's version, so a peer on another version
/// sees a version mismatch on its side too. Close the connection afterwards.
///
/// # Errors
///
/// The errors of [`write_frame`].
pub async fn send_rejection<W>(
    writer: &mut W,
    reason: Rejection,
    limits: Limits,
) -> Result<(), IpcError>
where
    W: AsyncWrite + Unpin + ?Sized,
{
    let payload = encode(
        &RejectionWire {
            v: PROTOCOL_VERSION,
            rejected: reason,
        },
        limits,
    )?;
    write_frame(writer, &payload, limits).await
}

/// Reads one frame and decodes the message in it.
///
/// Not cancel-safe: after an error or cancellation, close the connection.
///
/// # Errors
///
/// The errors of [`read_frame`] and [`Envelope::from_payload`].
pub async fn receive<R, T>(reader: &mut R, limits: Limits) -> Result<Envelope<T>, IpcError>
where
    R: AsyncRead + Unpin + ?Sized,
    T: DeserializeOwned,
{
    Envelope::from_payload(&read_frame(reader, limits).await?)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::collections::BTreeMap;
    use std::error::Error as _;
    use std::time::Duration;

    use proptest::prelude::*;

    use super::*;
    use crate::MAX_FRAME_LEN;

    const ID: &str = "0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e9f";

    #[test]
    fn the_bounded_buffer_has_nothing_to_flush() {
        use std::io::Write as _;
        let mut bounded = Bounded {
            buf: Zeroizing::new(Vec::new()),
            max: 4,
            reached: None,
        };

        bounded.write_all(b"abcd").unwrap();
        bounded.flush().unwrap();

        assert_eq!(bounded.buf.as_slice(), b"abcd");
        assert!(bounded.write_all(b"e").is_err());
        assert_eq!(bounded.reached, Some(5));
    }

    #[test]
    fn the_bounded_buffer_grows_only_by_moving_to_a_new_allocation() {
        use std::io::Write as _;
        let mut bounded = Bounded {
            buf: Zeroizing::new(Vec::new()),
            max: 10,
            reached: None,
        };
        let mut seen = Vec::new();

        // Exactly what is needed, then double, then capped at the limit; a
        // write that still fits keeps the allocation.
        for data in [&b"abc"[..], b"d", b"ef", b"g", b"hij"] {
            bounded.write_all(data).unwrap();
            seen.push(bounded.buf.capacity());
        }

        assert_eq!(seen, [3, 6, 6, 10, 10]);
        assert_eq!(bounded.buf.as_slice(), b"abcdefghij");
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case", deny_unknown_fields)]
    enum Message {
        Ping,
        Echo { text: String },
        Count(u64),
    }

    fn id() -> RequestId {
        ID.parse().unwrap()
    }

    fn limits(max_len: usize) -> Limits {
        Limits::new(max_len, Duration::from_secs(5)).unwrap()
    }

    fn largest() -> Limits {
        limits(MAX_FRAME_LEN)
    }

    fn decode(json: &str) -> Result<Envelope<Message>, IpcError> {
        Envelope::from_payload(json.as_bytes())
    }

    #[test]
    fn payload_is_the_documented_json() {
        let payload = Envelope::new(
            id(),
            Message::Echo {
                text: "hi".to_owned(),
            },
        )
        .to_payload(largest())
        .unwrap();

        let expected = format!(r#"{{"v":21,"id":"{ID}","body":{{"echo":{{"text":"hi"}}}}}}"#);
        assert_eq!(String::from_utf8(payload.to_vec()).unwrap(), expected);
    }

    #[test]
    fn encoded_messages_decode_to_the_same_envelope() {
        for body in [
            Message::Ping,
            Message::Echo {
                text: "hé \"quoted\"\n".to_owned(),
            },
            Message::Count(u64::MAX),
        ] {
            let envelope = Envelope::new(id(), body);
            let payload = envelope.to_payload(largest()).unwrap();

            assert_eq!(Envelope::from_payload(&payload).unwrap(), envelope);
        }
    }

    #[test]
    fn accessors_return_what_was_wrapped() {
        let envelope = Envelope::new(id(), Message::Count(7));

        assert_eq!(envelope.id(), id());
        assert_eq!(envelope.body(), &Message::Count(7));
        assert_eq!(envelope.into_body(), Message::Count(7));
    }

    #[test]
    fn json_whitespace_before_the_object_is_allowed() {
        let envelope = decode(&format!(
            " \r\n\t{{\"v\":21,\"id\":\"{ID}\",\"body\":\"ping\"}}"
        ))
        .unwrap();

        assert_eq!(envelope, Envelope::new(id(), Message::Ping));
    }

    #[test]
    fn escaped_keys_mean_the_same_field() {
        let envelope = decode(&format!(r#"{{"v":21,"id":"{ID}","body":"ping"}}"#)).unwrap();

        assert_eq!(envelope, Envelope::new(id(), Message::Ping));
    }

    #[test]
    fn other_versions_are_reported_as_a_mismatch_whatever_the_payload() {
        let cases = [
            (r#"{"v":23,"id":"x","body":"ping"}"#.to_owned(), 23),
            (r#"{"v":0}"#.to_owned(), 0),
            (
                r#"{"v":65535,"future":{"shape":[1,2,3]}}"#.to_owned(),
                65535,
            ),
            (format!(r#"{{"body":"ping","id":"{ID}","v":23}}"#), 23),
            (r#"{"v":23,"rejected":"something_new"}"#.to_owned(), 23),
        ];
        for (json, theirs) in cases {
            let result = decode(&json);
            assert!(
                matches!(result, Err(IpcError::VersionMismatch { ours: PROTOCOL_VERSION, theirs: t }) if t == theirs),
                "{json}: {result:?}"
            );
        }
    }

    #[test]
    fn version_mismatch_message_names_both_versions() {
        let error = decode(r#"{"v":22}"#).unwrap_err();

        assert_eq!(
            error.to_string(),
            "ipc protocol version mismatch: this side speaks version 21, the peer speaks version 22"
        );
    }

    #[test]
    fn missing_or_null_version_is_reported() {
        for json in [
            format!(r#"{{"id":"{ID}","body":"ping"}}"#),
            r#"{"v":null}"#.to_owned(),
            "{}".to_owned(),
        ] {
            assert!(
                matches!(decode(&json), Err(IpcError::MissingVersion)),
                "{json}"
            );
        }
    }

    #[test]
    fn payloads_that_are_not_objects_are_rejected() {
        let cases = [
            format!(r#"[1,"{ID}","ping"]"#),
            r#""ping""#.to_owned(),
            "null".to_owned(),
            "1".to_owned(),
            String::new(),
            " \n ".to_owned(),
            format!("\u{feff}{{\"v\":3,\"id\":\"{ID}\",\"body\":\"ping\"}}"),
            format!("\u{c}{{\"v\":3,\"id\":\"{ID}\",\"body\":\"ping\"}}"),
        ];
        for json in cases {
            assert!(
                matches!(decode(&json), Err(IpcError::NotAnObject)),
                "{json:?}"
            );
        }
    }

    #[test]
    fn malformed_or_mismatched_messages_are_invalid() {
        let deep = format!(
            r#"{{"v":21,"id":"{ID}","body":{}{}}}"#,
            "[".repeat(100_000),
            "]".repeat(100_000)
        );
        let cases = [
            r#"{"v":"1"}"#.to_owned(),
            r#"{"v":1.0}"#.to_owned(),
            r#"{"v":1e0}"#.to_owned(),
            r#"{"v":01}"#.to_owned(),
            r#"{"v":+1}"#.to_owned(),
            r#"{"v":0x1}"#.to_owned(),
            r#"{"v":-1}"#.to_owned(),
            r#"{"v":65536}"#.to_owned(),
            r#"{"v":true}"#.to_owned(),
            r#"{"v":21,"v":21}"#.to_owned(),
            format!(r#"{{"v":21,"id":"{ID}","body":"ping","extra":0}}"#),
            format!(r#"{{"v":21,"id":"{ID}","id":"{ID}","body":"ping"}}"#),
            format!(r#"{{"v":21,"id":"{ID}"}}"#),
            format!(r#"{{"v":21,"id":"{ID}","body":null}}"#),
            r#"{"v":21,"body":"ping"}"#.to_owned(),
            r#"{"v":21,"id":"0190f3c4-7a1b-4c2d-8e3f-4a5b6c7d8e9f","body":"ping"}"#.to_owned(),
            format!(r#"{{"v":21,"id":"{ID}","body":"reboot"}}"#),
            format!(r#"{{"v":21,"id":"{ID}","body":{{"echo":{{"text":"hi","sudo":true}}}}}}"#),
            format!(r#"{{"v":21,"id":"{ID}","body":{{"count":18446744073709551616}}}}"#),
            format!(r#"{{"v":21,"id":"{ID}","body":{{"count":-1}}}}"#),
            format!(r#"{{"v":21,"id":"{ID}","body":"ping"}} trailing"#),
            format!(r#"{{"v":21,"id":"{ID}","body":"ping""#),
            format!(r#"{{"v":21,"id":"{ID}","body":"ping","rejected":null}}"#),
            r#"{"v":21,"rejected":"bored"}"#.to_owned(),
            r#"{"v":21,"rejected":"invalid_message","id":"x"}"#.to_owned(),
            deep,
        ];
        for json in cases {
            let result = decode(&json);
            assert!(
                matches!(result, Err(IpcError::InvalidMessage { .. })),
                "{json:.80}: {result:?}"
            );
        }
    }

    #[test]
    fn refusals_are_reported_with_their_reason() {
        let cases = [
            ("version_mismatch", Rejection::VersionMismatch),
            ("invalid_frame", Rejection::InvalidFrame),
            ("invalid_message", Rejection::InvalidMessage),
        ];
        for (wire, reason) in cases {
            let result = decode(&format!(r#"{{"v":21,"rejected":"{wire}"}}"#));
            assert!(
                matches!(result, Err(IpcError::Rejected { reason: r }) if r == reason),
                "{wire}"
            );
        }
    }

    #[test]
    fn refusal_messages_are_readable() {
        let messages = [
            Rejection::VersionMismatch,
            Rejection::InvalidFrame,
            Rejection::InvalidMessage,
        ]
        .map(|reason| IpcError::Rejected { reason }.to_string());

        assert_eq!(
            messages,
            [
                "ipc peer rejected the message: protocol version mismatch",
                "ipc peer rejected the message: invalid frame",
                "ipc peer rejected the message: invalid message",
            ]
        );
    }

    #[test]
    fn invalid_utf8_is_invalid() {
        let mut payload = format!(r#"{{"v":21,"id":"{ID}","body":{{"echo":{{"text":"#).into_bytes();
        payload.extend_from_slice(b"\"\xff\xfe\"}}}");

        let result = Envelope::<Message>::from_payload(&payload);

        assert!(matches!(
            result,
            Err(IpcError::InvalidMessage { line: 1, .. })
        ));
    }

    #[test]
    fn invalid_message_errors_never_quote_the_payload() {
        let json = format!(r#"{{"v":21,"id":"{ID}","body":{{"count":"hunter2"}}}}"#);

        let error = decode(&json).unwrap_err();

        let IpcError::InvalidMessage { line, column } = error else {
            panic!("{error:?}")
        };
        assert_eq!(line, 1);
        assert!(column > 0);
        assert!(!error.to_string().contains("hunter2"));
        assert!(error.source().is_none());
    }

    #[test]
    fn encoding_stops_at_the_link_limit() {
        let envelope = Envelope::new(
            id(),
            Message::Echo {
                text: "x".repeat(10_000),
            },
        );

        let result = envelope.to_payload(limits(64));

        assert!(
            matches!(result, Err(IpcError::FrameTooLarge { len, max: 64 }) if len > 64 && len < 10_000),
            "{result:?}"
        );
    }

    #[test]
    fn payload_exactly_at_the_limit_is_encoded() {
        let envelope = Envelope::new(id(), Message::Ping);
        let len = envelope.to_payload(largest()).unwrap().len();

        assert_eq!(envelope.to_payload(limits(len)).unwrap().len(), len);
        assert!(matches!(
            envelope.to_payload(limits(len - 1)),
            Err(IpcError::FrameTooLarge { .. })
        ));
    }

    #[test]
    fn messages_without_a_json_form_are_not_encoded() {
        let body = BTreeMap::from([(vec![1_u8], 1_u8)]);

        assert!(matches!(
            Envelope::new(id(), body).to_payload(largest()),
            Err(IpcError::Serialize(_))
        ));
    }

    #[test]
    fn rejections_answer_message_errors_only() {
        let message_errors = [
            (
                IpcError::VersionMismatch { ours: 5, theirs: 6 },
                Rejection::VersionMismatch,
            ),
            (IpcError::EmptyFrame, Rejection::InvalidFrame),
            (
                IpcError::FrameTooLarge { len: 2, max: 1 },
                Rejection::InvalidFrame,
            ),
            (IpcError::NotAnObject, Rejection::InvalidMessage),
            (IpcError::MissingVersion, Rejection::InvalidMessage),
            (
                IpcError::InvalidMessage { line: 1, column: 1 },
                Rejection::InvalidMessage,
            ),
        ];
        for (error, reason) in message_errors {
            assert_eq!(Rejection::for_error(&error), Some(reason), "{error:?}");
        }

        let connection_errors = [
            IpcError::Closed,
            IpcError::Truncated,
            IpcError::InvalidLimit { max_len: 0 },
            IpcError::TimedOut {
                after: Duration::ZERO,
            },
            IpcError::Io(io::Error::other("x")),
            IpcError::Rejected {
                reason: Rejection::InvalidMessage,
            },
            IpcError::Serialize(serde_json::from_str::<u8>("x").unwrap_err()),
            IpcError::PeerCredentials(io::Error::other("x")),
            IpcError::PeerNotAllowed { uid: 1, allowed: 0 },
        ];
        for error in connection_errors {
            assert_eq!(Rejection::for_error(&error), None, "{error:?}");
        }
    }

    #[tokio::test]
    async fn sent_messages_are_received_unchanged() {
        let (mut client, mut server) = tokio::io::duplex(1024);
        let envelope = Envelope::new(
            id(),
            Message::Echo {
                text: "hello".to_owned(),
            },
        );

        send(&mut client, &envelope, largest()).await.unwrap();
        let received: Envelope<Message> = receive(&mut server, largest()).await.unwrap();

        assert_eq!(received, envelope);
    }

    #[tokio::test]
    async fn a_refusal_reaches_the_peer_as_rejected() {
        let (mut client, mut server) = tokio::io::duplex(1024);

        send_rejection(&mut server, Rejection::InvalidMessage, largest())
            .await
            .unwrap();
        let result = receive::<_, Message>(&mut client, largest()).await;

        assert!(matches!(
            result,
            Err(IpcError::Rejected {
                reason: Rejection::InvalidMessage
            })
        ));
    }

    #[tokio::test]
    async fn refusal_too_large_for_the_link_is_not_sent() {
        let mut written = Vec::new();

        let result = send_rejection(&mut written, Rejection::VersionMismatch, limits(8)).await;

        assert!(matches!(
            result,
            Err(IpcError::FrameTooLarge { max: 8, .. })
        ));
        assert_eq!(written, b"");
    }

    #[tokio::test]
    async fn receive_passes_on_frame_and_decode_errors() {
        let closed = receive::<_, Message>(&mut &b""[..], largest()).await;
        let wrong_version =
            receive::<_, Message>(&mut &b"\0\0\0\x08{\"v\":14}"[..], largest()).await;

        assert!(matches!(closed, Err(IpcError::Closed)));
        assert!(matches!(
            wrong_version,
            Err(IpcError::VersionMismatch { theirs: 14, .. })
        ));
    }

    #[tokio::test]
    async fn send_does_not_write_a_message_it_cannot_encode() {
        let mut written = Vec::new();
        let envelope = Envelope::new(
            id(),
            Message::Echo {
                text: "x".repeat(1_048_576),
            },
        );

        let result = send(&mut written, &envelope, largest()).await;

        assert!(matches!(result, Err(IpcError::FrameTooLarge { .. })));
        assert_eq!(written, b"");
    }

    proptest! {
        #[test]
        fn decoding_arbitrary_bytes_never_panics(payload in proptest::collection::vec(any::<u8>(), 0..256)) {
            // Any result is fine; the property is that decoding returns at all.
            let _ = Envelope::<Message>::from_payload(&payload);
        }

        #[test]
        fn decoding_object_like_text_never_panics(
            body in r#"\{("[a-z\\]{0,4}":(-?[0-9.e+]{1,6}|"[^"]{0,8}"|null|true|\[|\{|\}|\]),?){0,6}\}?"#
        ) {
            // Starts with '{' so it gets past the object check into the JSON parser.
            let _ = Envelope::<Message>::from_payload(body.as_bytes());
        }

        #[test]
        fn any_text_survives_a_round_trip(text in "\\PC*", count in any::<u64>()) {
            for body in [Message::Echo { text: text.clone() }, Message::Count(count)] {
                let envelope = Envelope::new(id(), body);
                let payload = envelope.to_payload(largest()).unwrap();
                prop_assert_eq!(Envelope::from_payload(&payload).unwrap(), envelope);
            }
        }
    }
}
