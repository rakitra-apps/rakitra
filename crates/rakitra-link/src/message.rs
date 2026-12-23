//! The messages of the channel and how they travel.

use std::time::Duration;

use rakitra_ipc::{IpcError, Limits, read_frame, write_frame};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncWrite};

use crate::LinkError;

/// The ALPN protocol of the channel. The proxy sends a connection that
/// offers it to `rakitrad`, and every other visitor to the web.
pub const ALPN: &[u8] = b"rakitra-agent/1";

/// The version of the messages. A side that speaks another one is refused
/// ([`Refusal::UnsupportedVersion`]).
pub const PROTOCOL_VERSION: u32 = 1;

/// How often each side sends a [`Message::Ping`].
pub const HEARTBEAT_EVERY: Duration = Duration::from_secs(30);

/// How long a side waits for anything before it closes the channel: three
/// heartbeats.
pub const IDLE_LIMIT: Duration = Duration::from_secs(90);

/// The largest message: far more than any this version sends.
pub const FRAME_LIMIT: usize = 64 * 1024;

/// What a message says.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, tag = "type", rename_all = "snake_case")]
pub enum Message {
    /// The worker's first message.
    Hello {
        /// The version of the messages it speaks.
        version: u32,
        /// The version of the software it runs, for the logs of main.
        agent: String,
    },
    /// Main accepts the worker.
    Welcome {
        /// The version of the messages main speaks.
        version: u32,
        /// Main's clock, in Unix milliseconds.
        unix_ms: i64,
    },
    /// Main will not go on, and closes the channel.
    Refused {
        /// Why.
        reason: Refusal,
    },
    /// Are you there? Answer with a [`Message::Pong`] of the same `seq`.
    Ping {
        /// Told back in the answer.
        seq: u64,
    },
    /// Yes, I am.
    Pong {
        /// The `seq` of the [`Message::Ping`].
        seq: u64,
    },
}

/// Why main refuses a worker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, tag = "kind", rename_all = "snake_case")]
pub enum Refusal {
    /// The worker speaks a version main does not.
    UnsupportedVersion {
        /// The version main speaks.
        supported: u32,
    },
    /// The first message was not a [`Message::Hello`].
    ExpectedHello,
}

/// The limits of every frame of the channel.
///
/// # Panics
///
/// Never: the constants are valid limits, which a test checks.
fn limits() -> Limits {
    match Limits::new(FRAME_LIMIT, IDLE_LIMIT) {
        Ok(limits) => limits,
        Err(_) => unreachable!("the frame limit is within MAX_FRAME_LEN"),
    }
}

/// Sends `message`.
///
/// # Errors
///
/// [`LinkError::Ipc`] when the frame cannot be written.
pub async fn send<W>(writer: &mut W, message: &Message) -> Result<(), LinkError>
where
    W: AsyncWrite + Unpin + ?Sized,
{
    let payload = serde_json::to_vec(message).map_err(|_| LinkError::Malformed)?;
    write_frame(writer, &payload, limits())
        .await
        .map_err(LinkError::Ipc)
}

/// Waits for the next message, at most [`IDLE_LIMIT`].
///
/// # Errors
///
/// [`LinkError::Ipc`] when the peer closes the channel, is too slow or
/// breaks the framing, and [`LinkError::Malformed`] for a frame that is not
/// a message of this version.
pub async fn receive<R>(reader: &mut R) -> Result<Message, LinkError>
where
    R: AsyncRead + Unpin + ?Sized,
{
    let frame = read_frame(reader, limits()).await.map_err(LinkError::Ipc)?;
    serde_json::from_slice(&frame).map_err(|_| LinkError::Malformed)
}

/// Reads the worker's first message and answers it: [`Message::Welcome`]
/// with `now_ms`, or a [`Message::Refused`] and an error.
///
/// Returns the software version the worker reported.
///
/// # Errors
///
/// [`LinkError::Refused`] when the worker was refused, and the errors of
/// [`receive`] and [`send`].
pub async fn accept_hello<S>(stream: &mut S, now_ms: i64) -> Result<String, LinkError>
where
    S: AsyncRead + AsyncWrite + Unpin + ?Sized,
{
    let first = receive(stream).await?;
    let Message::Hello { version, agent } = first else {
        let reason = Refusal::ExpectedHello;
        send(
            stream,
            &Message::Refused {
                reason: reason.clone(),
            },
        )
        .await?;
        return Err(LinkError::Refused(reason));
    };
    if version != PROTOCOL_VERSION {
        let reason = Refusal::UnsupportedVersion {
            supported: PROTOCOL_VERSION,
        };
        send(
            stream,
            &Message::Refused {
                reason: reason.clone(),
            },
        )
        .await?;
        return Err(LinkError::Refused(reason));
    }
    send(
        stream,
        &Message::Welcome {
            version: PROTOCOL_VERSION,
            unix_ms: now_ms,
        },
    )
    .await?;
    Ok(agent)
}

impl From<IpcError> for LinkError {
    fn from(error: IpcError) -> Self {
        Self::Ipc(error)
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use tokio::io::duplex;

    use super::*;

    #[test]
    fn the_limits_are_valid() {
        assert_eq!(limits().max_len(), FRAME_LIMIT);
    }

    #[tokio::test]
    async fn a_message_travels_and_comes_out_the_same() {
        let (mut a, mut b) = duplex(1024);

        send(&mut a, &Message::Ping { seq: 7 }).await.unwrap();

        assert_eq!(receive(&mut b).await.unwrap(), Message::Ping { seq: 7 });
    }

    #[tokio::test]
    async fn an_unknown_field_or_type_is_malformed() {
        for body in [
            &br#"{"type":"ping","seq":1,"extra":true}"#[..],
            br#"{"type":"explode"}"#,
            br#"[1]"#,
        ] {
            let (mut a, mut b) = duplex(1024);
            write_frame(&mut a, body, limits()).await.unwrap();

            assert!(matches!(receive(&mut b).await, Err(LinkError::Malformed)));
        }
    }

    #[tokio::test]
    async fn a_hello_of_this_version_is_welcomed() {
        let (mut worker, mut main) = duplex(1024);
        send(
            &mut worker,
            &Message::Hello {
                version: PROTOCOL_VERSION,
                agent: "0.1.0".to_owned(),
            },
        )
        .await
        .unwrap();

        let agent = accept_hello(&mut main, 5).await.unwrap();

        assert_eq!(agent, "0.1.0");
        assert_eq!(
            receive(&mut worker).await.unwrap(),
            Message::Welcome {
                version: PROTOCOL_VERSION,
                unix_ms: 5
            }
        );
    }

    #[tokio::test]
    async fn another_version_is_refused_and_told_which_one_is_spoken() {
        let (mut worker, mut main) = duplex(1024);
        send(
            &mut worker,
            &Message::Hello {
                version: PROTOCOL_VERSION + 1,
                agent: "9.9.9".to_owned(),
            },
        )
        .await
        .unwrap();

        let outcome = accept_hello(&mut main, 5).await;

        assert!(matches!(
            outcome,
            Err(LinkError::Refused(Refusal::UnsupportedVersion { .. }))
        ));
        assert_eq!(
            receive(&mut worker).await.unwrap(),
            Message::Refused {
                reason: Refusal::UnsupportedVersion {
                    supported: PROTOCOL_VERSION
                }
            }
        );
    }

    #[tokio::test]
    async fn anything_but_a_hello_first_is_refused() {
        let (mut worker, mut main) = duplex(1024);
        send(&mut worker, &Message::Ping { seq: 1 }).await.unwrap();

        let outcome = accept_hello(&mut main, 5).await;

        assert!(matches!(
            outcome,
            Err(LinkError::Refused(Refusal::ExpectedHello))
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn a_silent_peer_is_given_up_on_after_the_idle_limit() {
        let (_worker, mut main) = duplex(1024);

        let outcome = receive(&mut main).await;

        assert!(matches!(
            outcome,
            Err(LinkError::Ipc(IpcError::TimedOut { .. }))
        ));
    }
}
