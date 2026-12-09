//! The message envelope and the protocol version check.
//!
//! Every payload is a JSON object `{"v":1,"id":"…","body":…}`. `v` is the
//! only field every version of the protocol keeps, so a receiver checks it
//! before reading anything else: a peer on another version gets a version
//! mismatch, never a confusing parse error or, worse, a misread message.

use std::time::Duration;

use rakitra_core::RequestId;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncWrite};

use crate::IpcError;
use crate::frame::{PREFIX_LEN, prefix_for, read_frame, write_frame};

/// The protocol version this build speaks.
///
/// Any change to the envelope or to any message type raises it. Both sides
/// must speak exactly the same version; there is no negotiation.
pub const PROTOCOL_VERSION: u16 = 1;

/// One message on the wire, with its protocol version and request id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Envelope<T> {
    v: u16,
    id: RequestId,
    body: T,
}

/// Reads only the version field and ignores the rest of the payload.
#[derive(Deserialize)]
struct VersionProbe {
    v: Option<u16>,
}

impl<T> Envelope<T> {
    /// Wraps a message for the current protocol version.
    #[must_use]
    pub const fn new(id: RequestId, body: T) -> Self {
        Self {
            v: PROTOCOL_VERSION,
            id,
            body,
        }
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
    /// Encodes the envelope as one complete frame, prefix included.
    ///
    /// # Errors
    ///
    /// [`IpcError::Serialize`] when the message cannot be expressed in JSON
    /// and [`IpcError::FrameTooLarge`] when it is larger than
    /// [`MAX_FRAME_LEN`](crate::MAX_FRAME_LEN).
    pub fn to_frame(&self) -> Result<Vec<u8>, IpcError> {
        let mut frame = vec![0_u8; PREFIX_LEN];
        serde_json::to_writer(&mut frame, self).map_err(IpcError::Serialize)?;
        let prefix = prefix_for(frame.len().saturating_sub(PREFIX_LEN))?;
        if let Some(head) = frame.first_chunk_mut::<PREFIX_LEN>() {
            *head = prefix;
        }
        Ok(frame)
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
    /// - [`IpcError::InvalidMessage`] for anything else that does not match:
    ///   bad JSON, a missing, duplicate or unknown field, a wrong type
    pub fn from_payload(payload: &[u8]) -> Result<Self, IpcError> {
        if payload.trim_ascii_start().first() != Some(&b'{') {
            return Err(IpcError::NotAnObject);
        }
        let probe: VersionProbe = serde_json::from_slice(payload).map_err(|e| invalid(&e))?;
        match probe.v {
            None => Err(IpcError::MissingVersion),
            Some(PROTOCOL_VERSION) => serde_json::from_slice(payload).map_err(|e| invalid(&e)),
            Some(theirs) => Err(IpcError::VersionMismatch {
                ours: PROTOCOL_VERSION,
                theirs,
            }),
        }
    }
}

/// Keeps only the position of a parse error; see [`IpcError::InvalidMessage`].
fn invalid(error: &serde_json::Error) -> IpcError {
    IpcError::InvalidMessage {
        line: error.line(),
        column: error.column(),
    }
}

/// Encodes a message and writes it as one frame.
///
/// # Errors
///
/// The errors of [`Envelope::to_frame`] and [`write_frame`].
pub async fn send<W, T>(
    writer: &mut W,
    envelope: &Envelope<T>,
    limit: Duration,
) -> Result<(), IpcError>
where
    W: AsyncWrite + Unpin + ?Sized,
    T: Serialize,
{
    write_frame(writer, &envelope.to_frame()?, limit).await
}

/// Reads one frame and decodes the message in it.
///
/// # Errors
///
/// The errors of [`read_frame`] and [`Envelope::from_payload`].
pub async fn receive<R, T>(reader: &mut R, limit: Duration) -> Result<Envelope<T>, IpcError>
where
    R: AsyncRead + Unpin + ?Sized,
    T: DeserializeOwned,
{
    Envelope::from_payload(&read_frame(reader, limit).await?)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::error::Error as _;

    use proptest::prelude::*;

    use super::*;

    const ID: &str = "0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e9f";
    const LIMIT: Duration = Duration::from_secs(5);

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

    fn decode(json: &str) -> Result<Envelope<Message>, IpcError> {
        Envelope::from_payload(json.as_bytes())
    }

    #[test]
    fn frame_holds_the_length_and_the_documented_json() {
        let frame = Envelope::new(
            id(),
            Message::Echo {
                text: "hi".to_owned(),
            },
        )
        .to_frame()
        .unwrap();

        let json = format!(r#"{{"v":1,"id":"{ID}","body":{{"echo":{{"text":"hi"}}}}}}"#);
        let mut expected = u32::try_from(json.len()).unwrap().to_be_bytes().to_vec();
        expected.extend_from_slice(json.as_bytes());
        assert_eq!(frame, expected);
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
            let frame = envelope.to_frame().unwrap();

            assert_eq!(
                Envelope::from_payload(frame.get(PREFIX_LEN..).unwrap()).unwrap(),
                envelope
            );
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
    fn leading_whitespace_before_the_object_is_allowed() {
        let envelope = decode(&format!(
            " \r\n\t{{\"v\":1,\"id\":\"{ID}\",\"body\":\"ping\"}}"
        ))
        .unwrap();

        assert_eq!(envelope, Envelope::new(id(), Message::Ping));
    }

    #[test]
    fn other_versions_are_reported_as_a_mismatch_whatever_the_payload() {
        let cases = [
            (r#"{"v":2,"id":"x","body":"ping"}"#.to_owned(), 2),
            (r#"{"v":0}"#.to_owned(), 0),
            (
                r#"{"v":65535,"future":{"shape":[1,2,3]}}"#.to_owned(),
                65535,
            ),
            (format!(r#"{{"body":"ping","id":"{ID}","v":2}}"#), 2),
        ];
        for (json, theirs) in cases {
            let result = decode(&json);
            assert!(
                matches!(result, Err(IpcError::VersionMismatch { ours: 1, theirs: t }) if t == theirs),
                "{json}: {result:?}"
            );
        }
    }

    #[test]
    fn version_mismatch_message_names_both_versions() {
        let error = decode(r#"{"v":2}"#).unwrap_err();

        assert_eq!(
            error.to_string(),
            "ipc protocol version mismatch: this side speaks version 1, the peer speaks version 2"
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
            format!("\u{feff}{{\"v\":1,\"id\":\"{ID}\",\"body\":\"ping\"}}"),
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
            r#"{{"v":1,"id":"{ID}","body":{}{}}}"#,
            "[".repeat(100_000),
            "]".repeat(100_000)
        );
        let cases = [
            r#"{"v":"1"}"#.to_owned(),
            r#"{"v":1.0}"#.to_owned(),
            r#"{"v":-1}"#.to_owned(),
            r#"{"v":65536}"#.to_owned(),
            r#"{"v":true}"#.to_owned(),
            r#"{"v":1,"v":1}"#.to_owned(),
            format!(r#"{{"v":1,"id":"{ID}","body":"ping","extra":0}}"#),
            format!(r#"{{"v":1,"id":"{ID}","id":"{ID}","body":"ping"}}"#),
            format!(r#"{{"v":1,"id":"{ID}"}}"#),
            r#"{"v":1,"body":"ping"}"#.to_owned(),
            r#"{"v":1,"id":"0190f3c4-7a1b-4c2d-8e3f-4a5b6c7d8e9f","body":"ping"}"#.to_owned(),
            format!(r#"{{"v":1,"id":"{ID}","body":"reboot"}}"#),
            format!(r#"{{"v":1,"id":"{ID}","body":{{"echo":{{"text":"hi","sudo":true}}}}}}"#),
            format!(r#"{{"v":1,"id":"{ID}","body":{{"count":18446744073709551616}}}}"#),
            format!(r#"{{"v":1,"id":"{ID}","body":{{"count":-1}}}}"#),
            format!(r#"{{"v":1,"id":"{ID}","body":"ping"}} trailing"#),
            format!(r#"{{"v":1,"id":"{ID}","body":"ping""#),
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
    fn invalid_utf8_is_invalid() {
        let mut payload = format!(r#"{{"v":1,"id":"{ID}","body":{{"echo":{{"text":"#).into_bytes();
        payload.extend_from_slice(b"\"\xff\xfe\"}}}");

        let result = Envelope::<Message>::from_payload(&payload);

        assert!(matches!(
            result,
            Err(IpcError::InvalidMessage { line: 1, .. })
        ));
    }

    #[test]
    fn invalid_message_errors_never_quote_the_payload() {
        let json = format!(r#"{{"v":1,"id":"{ID}","body":{{"count":"hunter2"}}}}"#);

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
    fn messages_above_the_frame_limit_are_not_encoded() {
        let envelope = Envelope::new(
            id(),
            Message::Echo {
                text: "x".repeat(1_048_576),
            },
        );

        assert!(matches!(
            envelope.to_frame(),
            Err(IpcError::FrameTooLarge { max: 1_048_576, .. })
        ));
    }

    #[test]
    fn messages_without_a_json_form_are_not_encoded() {
        let body = BTreeMap::from([(vec![1_u8], 1_u8)]);

        assert!(matches!(
            Envelope::new(id(), body).to_frame(),
            Err(IpcError::Serialize(_))
        ));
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

        send(&mut client, &envelope, LIMIT).await.unwrap();
        let received: Envelope<Message> = receive(&mut server, LIMIT).await.unwrap();

        assert_eq!(received, envelope);
    }

    #[tokio::test]
    async fn receive_passes_on_frame_and_decode_errors() {
        let closed = receive::<_, Message>(&mut &b""[..], LIMIT).await;
        let wrong_version = receive::<_, Message>(&mut &b"\0\0\0\x07{\"v\":9}"[..], LIMIT).await;

        assert!(matches!(closed, Err(IpcError::Closed)));
        assert!(matches!(
            wrong_version,
            Err(IpcError::VersionMismatch { theirs: 9, .. })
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

        let result = send(&mut written, &envelope, LIMIT).await;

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
        fn any_text_survives_a_round_trip(text in "\\PC*", count in any::<u64>()) {
            for body in [Message::Echo { text: text.clone() }, Message::Count(count)] {
                let envelope = Envelope::new(id(), body);
                let frame = envelope.to_frame().unwrap();
                prop_assert_eq!(Envelope::from_payload(frame.get(PREFIX_LEN..).unwrap()).unwrap(), envelope);
            }
        }
    }
}
