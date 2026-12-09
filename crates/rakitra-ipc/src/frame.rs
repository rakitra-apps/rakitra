//! Length-prefixed frames.
//!
//! A frame is a 4-byte big-endian payload length followed by the payload.
//! The length must be between 1 and [`MAX_FRAME_LEN`]. A reader checks the
//! length before it allocates or reads anything else, so a peer cannot make
//! it buffer more than one maximum-size frame.

use std::io::ErrorKind;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::IpcError;

/// The largest payload a frame may carry: 1 MiB.
pub const MAX_FRAME_LEN: usize = 1024 * 1024;

/// The number of bytes in the length prefix.
pub const PREFIX_LEN: usize = 4;

/// Accepts a payload length between 1 and [`MAX_FRAME_LEN`].
fn check_len(len: usize) -> Result<usize, IpcError> {
    match len {
        0 => Err(IpcError::EmptyFrame),
        1..=MAX_FRAME_LEN => Ok(len),
        _ => Err(IpcError::FrameTooLarge {
            len,
            max: MAX_FRAME_LEN,
        }),
    }
}

/// Checks the payload length announced by a prefix.
///
/// # Errors
///
/// [`IpcError::EmptyFrame`] for a zero length and
/// [`IpcError::FrameTooLarge`] for a length above [`MAX_FRAME_LEN`].
pub fn payload_len(prefix: [u8; PREFIX_LEN]) -> Result<usize, IpcError> {
    check_len(usize::try_from(u32::from_be_bytes(prefix)).unwrap_or(usize::MAX))
}

/// Builds the length prefix for a payload of `len` bytes.
///
/// # Errors
///
/// [`IpcError::EmptyFrame`] for a zero length and
/// [`IpcError::FrameTooLarge`] for a length above [`MAX_FRAME_LEN`].
pub fn prefix_for(len: usize) -> Result<[u8; PREFIX_LEN], IpcError> {
    let len = check_len(len)?;
    // check_len bounds len by MAX_FRAME_LEN, which fits in a u32.
    Ok(u32::try_from(len).unwrap_or(u32::MAX).to_be_bytes())
}

/// Reads one frame and returns its payload.
///
/// `limit` covers the whole frame, from waiting for its first byte to
/// receiving its last, so a peer that sends slowly cannot hold the reader
/// longer than that.
///
/// # Errors
///
/// - [`IpcError::Closed`] when the peer closed the connection before the frame began
/// - [`IpcError::Truncated`] when it closed the connection inside the frame
/// - [`IpcError::EmptyFrame`] or [`IpcError::FrameTooLarge`] for a bad length
/// - [`IpcError::TimedOut`] when the frame did not arrive within `limit`
/// - [`IpcError::Io`] when the socket fails
pub async fn read_frame<R>(reader: &mut R, limit: Duration) -> Result<Vec<u8>, IpcError>
where
    R: AsyncRead + Unpin + ?Sized,
{
    tokio::time::timeout(limit, read_frame_unbounded(reader))
        .await
        .map_err(|_| IpcError::TimedOut { after: limit })?
}

async fn read_frame_unbounded<R>(reader: &mut R) -> Result<Vec<u8>, IpcError>
where
    R: AsyncRead + Unpin + ?Sized,
{
    let mut prefix = [0_u8; PREFIX_LEN];
    let first = reader.read(&mut prefix).await.map_err(IpcError::Io)?;
    if first == 0 {
        return Err(IpcError::Closed);
    }
    if let Some(rest) = prefix.get_mut(first..) {
        reader.read_exact(rest).await.map_err(eof_is_truncation)?;
    }
    let mut payload = vec![0_u8; payload_len(prefix)?];
    reader
        .read_exact(&mut payload)
        .await
        .map_err(eof_is_truncation)?;
    Ok(payload)
}

fn eof_is_truncation(error: std::io::Error) -> IpcError {
    if error.kind() == ErrorKind::UnexpectedEof {
        IpcError::Truncated
    } else {
        IpcError::Io(error)
    }
}

/// Writes one complete frame (prefix and payload) and flushes it.
///
/// # Errors
///
/// [`IpcError::TimedOut`] when the peer did not take the frame within
/// `limit`, and [`IpcError::Io`] when the socket fails.
pub async fn write_frame<W>(writer: &mut W, frame: &[u8], limit: Duration) -> Result<(), IpcError>
where
    W: AsyncWrite + Unpin + ?Sized,
{
    let write = async {
        writer.write_all(frame).await?;
        writer.flush().await
    };
    tokio::time::timeout(limit, write)
        .await
        .map_err(|_| IpcError::TimedOut { after: limit })?
        .map_err(IpcError::Io)
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::pin::Pin;
    use std::task::{Context, Poll};

    use tokio::io::{BufReader, ReadBuf};

    use super::*;

    const LIMIT: Duration = Duration::from_secs(5);

    fn framed(payload: &[u8]) -> Vec<u8> {
        let mut bytes = prefix_for(payload.len()).unwrap().to_vec();
        bytes.extend_from_slice(payload);
        bytes
    }

    /// A reader whose every read fails.
    struct Broken;

    impl AsyncRead for Broken {
        fn poll_read(
            self: Pin<&mut Self>,
            _: &mut Context<'_>,
            _: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            Poll::Ready(Err(io::Error::new(ErrorKind::ConnectionReset, "reset")))
        }
    }

    #[test]
    fn payload_len_accepts_one_byte_up_to_the_limit() {
        assert_eq!(payload_len([0, 0, 0, 1]).unwrap(), 1);
        assert_eq!(payload_len([0, 0x10, 0, 0]).unwrap(), 1_048_576);
        assert_eq!(payload_len([0, 0x0f, 0xff, 0xff]).unwrap(), 1_048_575);
    }

    #[test]
    fn payload_len_rejects_zero_and_anything_above_the_limit() {
        assert!(matches!(payload_len([0; 4]), Err(IpcError::EmptyFrame)));
        assert!(matches!(
            payload_len([0, 0x10, 0, 1]),
            Err(IpcError::FrameTooLarge {
                len: 1_048_577,
                max: 1_048_576
            })
        ));
        assert!(matches!(
            payload_len([0xff; 4]),
            Err(IpcError::FrameTooLarge {
                len: 4_294_967_295,
                max: 1_048_576
            })
        ));
    }

    #[test]
    fn prefix_for_is_big_endian_and_bounded() {
        assert_eq!(prefix_for(1).unwrap(), [0, 0, 0, 1]);
        assert_eq!(prefix_for(0x0102).unwrap(), [0, 0, 1, 2]);
        assert_eq!(prefix_for(1_048_576).unwrap(), [0, 0x10, 0, 0]);
        assert!(matches!(prefix_for(0), Err(IpcError::EmptyFrame)));
        assert!(matches!(
            prefix_for(1_048_577),
            Err(IpcError::FrameTooLarge { len: 1_048_577, .. })
        ));
        assert!(matches!(
            prefix_for(usize::MAX),
            Err(IpcError::FrameTooLarge {
                len: usize::MAX,
                ..
            })
        ));
    }

    #[tokio::test]
    async fn written_frame_reads_back_unchanged() {
        let payload = br#"{"v":1}"#;
        let (mut client, mut server) = tokio::io::duplex(64);

        write_frame(&mut client, &framed(payload), LIMIT)
            .await
            .unwrap();
        let read = read_frame(&mut server, LIMIT).await.unwrap();

        assert_eq!(read, payload);
    }

    #[tokio::test]
    async fn frames_arriving_one_byte_at_a_time_are_reassembled() {
        let mut bytes = framed(b"first");
        bytes.extend(framed(b"second"));
        let mut reader = BufReader::with_capacity(1, bytes.as_slice());

        assert_eq!(read_frame(&mut reader, LIMIT).await.unwrap(), b"first");
        assert_eq!(read_frame(&mut reader, LIMIT).await.unwrap(), b"second");
        assert!(matches!(
            read_frame(&mut reader, LIMIT).await,
            Err(IpcError::Closed)
        ));
    }

    #[tokio::test]
    async fn largest_frame_is_accepted() {
        let payload = vec![b'x'; 1_048_576];
        let bytes = framed(&payload);

        assert_eq!(
            read_frame(&mut bytes.as_slice(), LIMIT)
                .await
                .unwrap()
                .len(),
            1_048_576
        );
    }

    #[tokio::test]
    async fn closing_before_a_frame_is_reported_as_closed() {
        assert!(matches!(
            read_frame(&mut &b""[..], LIMIT).await,
            Err(IpcError::Closed)
        ));
    }

    #[tokio::test]
    async fn closing_inside_a_frame_is_reported_as_truncated() {
        let full = framed(b"payload");
        for cut in 1..full.len() {
            let result = read_frame(&mut full.get(..cut).unwrap(), LIMIT).await;
            assert!(
                matches!(result, Err(IpcError::Truncated)),
                "cut at {cut}: {result:?}"
            );
        }
    }

    #[tokio::test]
    async fn bad_length_is_rejected_before_the_payload_is_read() {
        // Only the prefix is there: reading the payload would report truncation.
        assert!(matches!(
            read_frame(&mut &[0_u8, 0, 0, 0][..], LIMIT).await,
            Err(IpcError::EmptyFrame)
        ));
        assert!(matches!(
            read_frame(&mut &[0_u8, 0x10, 0, 1][..], LIMIT).await,
            Err(IpcError::FrameTooLarge { len: 1_048_577, .. })
        ));
    }

    #[tokio::test]
    async fn socket_errors_are_passed_on() {
        let result = read_frame(&mut Broken, LIMIT).await;

        assert!(matches!(result, Err(IpcError::Io(e)) if e.kind() == ErrorKind::ConnectionReset));
    }

    #[tokio::test]
    async fn socket_errors_inside_a_frame_are_not_truncation() {
        let mut reader = (&[0_u8, 0][..]).chain(Broken);

        let result = read_frame(&mut reader, LIMIT).await;

        assert!(matches!(result, Err(IpcError::Io(e)) if e.kind() == ErrorKind::ConnectionReset));
    }

    #[tokio::test(start_paused = true)]
    async fn silent_peer_times_out() {
        let (_client, mut server) = tokio::io::duplex(64);

        let result = read_frame(&mut server, Duration::from_millis(250)).await;

        assert!(
            matches!(result, Err(IpcError::TimedOut { after }) if after == Duration::from_millis(250))
        );
    }

    #[tokio::test(start_paused = true)]
    async fn peer_that_stops_inside_a_frame_times_out() {
        let (mut client, mut server) = tokio::io::duplex(64);
        client.write_all(&[0, 0, 0, 9, b'x']).await.unwrap();

        let result = read_frame(&mut server, LIMIT).await;

        assert!(matches!(result, Err(IpcError::TimedOut { .. })));
    }

    #[tokio::test(start_paused = true)]
    async fn peer_that_does_not_read_makes_the_write_time_out() {
        let (mut client, _server) = tokio::io::duplex(4);

        let result = write_frame(&mut client, &framed(b"more than four bytes"), LIMIT).await;

        assert!(matches!(result, Err(IpcError::TimedOut { after }) if after == LIMIT));
    }

    #[tokio::test]
    async fn writing_to_a_closed_peer_fails() {
        let (mut client, server) = tokio::io::duplex(64);
        drop(server);

        let result = write_frame(&mut client, &framed(b"x"), LIMIT).await;

        assert!(matches!(result, Err(IpcError::Io(e)) if e.kind() == ErrorKind::BrokenPipe));
    }
}
