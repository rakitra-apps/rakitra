//! Length-prefixed frames.
//!
//! A frame is a 4-byte big-endian payload length followed by the payload.
//! The length must be between 1 and the link's [`Limits::max_len`]. A
//! reader checks the length before it allocates or reads anything else, so
//! a peer cannot make it buffer more than one maximum-size frame.
//!
//! # Cancel safety
//!
//! None of the functions here are cancel-safe. After an error, a timeout or
//! a dropped future, the position in the byte stream is unknown, so the
//! connection must be closed. ADR 0002 makes every connection carry exactly
//! one request and one response, which keeps that rule natural.

use std::io::ErrorKind;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use zeroize::Zeroizing;

use crate::IpcError;

/// The largest payload any link may allow: 1 MiB.
pub const MAX_FRAME_LEN: usize = 1024 * 1024;

const _: () = assert!(MAX_FRAME_LEN <= 0xffff_ffff, "the length prefix is a u32");

/// The number of bytes in the length prefix.
pub const PREFIX_LEN: usize = 4;

/// The size and time limits of one link.
///
/// Each socket picks its own: the helper, whose memory budget is a few
/// megabytes, allows far smaller frames than the proxy configuration link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    max_len: usize,
    timeout: Duration,
}

impl Limits {
    /// Limits for frames of at most `max_len` payload bytes, each of which
    /// must be read or written completely within `timeout`.
    ///
    /// # Errors
    ///
    /// [`IpcError::InvalidLimit`] when `max_len` is zero or above
    /// [`MAX_FRAME_LEN`].
    pub const fn new(max_len: usize, timeout: Duration) -> Result<Self, IpcError> {
        if max_len == 0 || max_len > MAX_FRAME_LEN {
            return Err(IpcError::InvalidLimit { max_len });
        }
        Ok(Self { max_len, timeout })
    }

    /// The largest payload accepted or sent.
    #[must_use]
    pub const fn max_len(self) -> usize {
        self.max_len
    }

    /// The time allowed for one whole frame.
    #[must_use]
    pub const fn timeout(self) -> Duration {
        self.timeout
    }
}

/// Accepts a payload length between 1 and the limit.
fn check_len(len: usize, limits: Limits) -> Result<usize, IpcError> {
    if len == 0 {
        return Err(IpcError::EmptyFrame);
    }
    if len > limits.max_len {
        return Err(IpcError::FrameTooLarge {
            len,
            max: limits.max_len,
        });
    }
    Ok(len)
}

/// Checks the payload length announced by a prefix.
///
/// # Errors
///
/// [`IpcError::EmptyFrame`] for a zero length and
/// [`IpcError::FrameTooLarge`] for a length above the limit.
pub fn payload_len(prefix: [u8; PREFIX_LEN], limits: Limits) -> Result<usize, IpcError> {
    check_len(
        usize::try_from(u32::from_be_bytes(prefix)).unwrap_or(usize::MAX),
        limits,
    )
}

/// Builds the length prefix for a payload of `len` bytes.
///
/// # Errors
///
/// [`IpcError::EmptyFrame`] for a zero length and
/// [`IpcError::FrameTooLarge`] for a length above the limit.
pub fn prefix_for(len: usize, limits: Limits) -> Result<[u8; PREFIX_LEN], IpcError> {
    let len = check_len(len, limits)?;
    // The limit is at most MAX_FRAME_LEN, which the assertion above keeps
    // within a u32, so this never falls back.
    Ok(u32::try_from(len).unwrap_or(u32::MAX).to_be_bytes())
}

/// Reads one frame and returns its payload.
///
/// The timeout covers the whole frame, from waiting for its first byte to
/// receiving its last, so a peer that sends slowly cannot hold the reader
/// longer than that. Not cancel-safe; see the [crate docs](crate).
///
/// A peer that closes its end while our own data is still unread in its
/// buffer makes Linux report a reset: that arrives as [`IpcError::Io`],
/// not [`IpcError::Closed`].
///
/// # Errors
///
/// - [`IpcError::Closed`] when the peer closed the connection before the frame began
/// - [`IpcError::Truncated`] when it closed the connection inside the frame
/// - [`IpcError::EmptyFrame`] or [`IpcError::FrameTooLarge`] for a bad length
/// - [`IpcError::TimedOut`] when the frame did not arrive in time
/// - [`IpcError::Io`] when the socket fails
pub async fn read_frame<R>(reader: &mut R, limits: Limits) -> Result<Zeroizing<Vec<u8>>, IpcError>
where
    R: AsyncRead + Unpin + ?Sized,
{
    tokio::time::timeout(limits.timeout, read_frame_unbounded(reader, limits))
        .await
        .map_err(|_| IpcError::TimedOut {
            after: limits.timeout,
        })?
}

async fn read_frame_unbounded<R>(
    reader: &mut R,
    limits: Limits,
) -> Result<Zeroizing<Vec<u8>>, IpcError>
where
    R: AsyncRead + Unpin + ?Sized,
{
    let mut prefix = [0_u8; PREFIX_LEN];
    let first = reader.read(&mut prefix).await.map_err(IpcError::Io)?;
    if first == 0 {
        return Err(IpcError::Closed);
    }
    // `read` never returns more than the buffer holds, so `first..` is in
    // range; an empty rest reads nothing.
    let rest = prefix.get_mut(first..).unwrap_or_default();
    reader.read_exact(rest).await.map_err(eof_is_truncation)?;
    let mut payload = Zeroizing::new(vec![0_u8; payload_len(prefix, limits)?]);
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

/// Writes one frame, prefix and `payload`, and flushes it.
///
/// Not cancel-safe; see the [crate docs](crate).
///
/// # Errors
///
/// [`IpcError::EmptyFrame`] or [`IpcError::FrameTooLarge`] when the
/// payload does not fit the limit (nothing is written then),
/// [`IpcError::TimedOut`] when the peer did not take the frame in time, and
/// [`IpcError::Io`] when the socket fails.
pub async fn write_frame<W>(writer: &mut W, payload: &[u8], limits: Limits) -> Result<(), IpcError>
where
    W: AsyncWrite + Unpin + ?Sized,
{
    let prefix = prefix_for(payload.len(), limits)?;
    let write = async {
        writer.write_all(&prefix).await?;
        writer.write_all(payload).await?;
        writer.flush().await
    };
    tokio::time::timeout(limits.timeout, write)
        .await
        .map_err(|_| IpcError::TimedOut {
            after: limits.timeout,
        })?
        .map_err(IpcError::Io)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::io;
    use std::pin::Pin;
    use std::task::{Context, Poll};

    use tokio::io::{BufReader, ReadBuf};
    use tokio::net::UnixStream;

    use super::*;

    const TIMEOUT: Duration = Duration::from_secs(5);

    fn limits(max_len: usize) -> Limits {
        Limits::new(max_len, TIMEOUT).unwrap()
    }

    fn largest() -> Limits {
        limits(MAX_FRAME_LEN)
    }

    fn framed(payload: &[u8]) -> Vec<u8> {
        let mut bytes = prefix_for(payload.len(), largest()).unwrap().to_vec();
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
    fn limits_accept_one_byte_up_to_the_maximum() {
        let small = Limits::new(1, Duration::from_millis(10)).unwrap();
        let large = Limits::new(1_048_576, Duration::ZERO).unwrap();

        assert_eq!(
            (small.max_len(), small.timeout()),
            (1, Duration::from_millis(10))
        );
        assert_eq!(
            (large.max_len(), large.timeout()),
            (1_048_576, Duration::ZERO)
        );
    }

    #[test]
    fn limits_reject_zero_and_anything_above_the_maximum() {
        for max_len in [0, 1_048_577, usize::MAX] {
            let result = Limits::new(max_len, TIMEOUT);
            assert!(
                matches!(result, Err(IpcError::InvalidLimit { max_len: m }) if m == max_len),
                "{max_len}"
            );
        }
    }

    #[test]
    fn payload_len_accepts_one_byte_up_to_the_limit() {
        assert_eq!(payload_len([0, 0, 0, 1], largest()).unwrap(), 1);
        assert_eq!(
            payload_len([0, 0x0f, 0xff, 0xff], largest()).unwrap(),
            1_048_575
        );
        assert_eq!(payload_len([0, 0x10, 0, 0], largest()).unwrap(), 1_048_576);
        assert_eq!(payload_len([0, 0, 1, 0], limits(256)).unwrap(), 256);
    }

    #[test]
    fn payload_len_rejects_zero_and_anything_above_the_limit() {
        assert!(matches!(
            payload_len([0; 4], largest()),
            Err(IpcError::EmptyFrame)
        ));
        assert!(matches!(
            payload_len([0, 0x10, 0, 1], largest()),
            Err(IpcError::FrameTooLarge {
                len: 1_048_577,
                max: 1_048_576
            })
        ));
        assert!(matches!(
            payload_len([0xff; 4], largest()),
            Err(IpcError::FrameTooLarge {
                len: 4_294_967_295,
                max: 1_048_576
            })
        ));
        assert!(matches!(
            payload_len([0, 0, 1, 1], limits(256)),
            Err(IpcError::FrameTooLarge { len: 257, max: 256 })
        ));
    }

    #[test]
    fn prefix_for_is_big_endian_and_bounded() {
        assert_eq!(prefix_for(1, largest()).unwrap(), [0, 0, 0, 1]);
        assert_eq!(prefix_for(0x0102, largest()).unwrap(), [0, 0, 1, 2]);
        assert_eq!(prefix_for(1_048_576, largest()).unwrap(), [0, 0x10, 0, 0]);
        assert!(matches!(
            prefix_for(0, largest()),
            Err(IpcError::EmptyFrame)
        ));
        assert!(matches!(
            prefix_for(1_048_577, largest()),
            Err(IpcError::FrameTooLarge { len: 1_048_577, .. })
        ));
        assert!(matches!(
            prefix_for(usize::MAX, largest()),
            Err(IpcError::FrameTooLarge {
                len: usize::MAX,
                ..
            })
        ));
        assert!(matches!(
            prefix_for(9, limits(8)),
            Err(IpcError::FrameTooLarge { len: 9, max: 8 })
        ));
    }

    #[tokio::test]
    async fn written_frame_reads_back_unchanged() {
        let payload = br#"{"v":6}"#;
        let (mut client, mut server) = tokio::io::duplex(64);

        write_frame(&mut client, payload, largest()).await.unwrap();
        let read = read_frame(&mut server, largest()).await.unwrap();

        assert_eq!(read.as_slice(), payload);
    }

    #[tokio::test]
    async fn frames_cross_a_real_unix_socket() {
        let (mut client, mut server) = UnixStream::pair().unwrap();

        write_frame(&mut client, b"over the socket", largest())
            .await
            .unwrap();
        drop(client);

        assert_eq!(
            read_frame(&mut server, largest()).await.unwrap().as_slice(),
            b"over the socket"
        );
        assert!(matches!(
            read_frame(&mut server, largest()).await,
            Err(IpcError::Closed)
        ));
    }

    #[tokio::test]
    async fn frames_arriving_one_byte_at_a_time_are_reassembled() {
        let mut bytes = framed(b"first");
        bytes.extend(framed(b"second"));
        let mut reader = BufReader::with_capacity(1, bytes.as_slice());

        assert_eq!(
            read_frame(&mut reader, largest()).await.unwrap().as_slice(),
            b"first"
        );
        assert_eq!(
            read_frame(&mut reader, largest()).await.unwrap().as_slice(),
            b"second"
        );
        assert!(matches!(
            read_frame(&mut reader, largest()).await,
            Err(IpcError::Closed)
        ));
    }

    #[tokio::test]
    async fn largest_frame_is_accepted() {
        let bytes = framed(&vec![b'x'; 1_048_576]);

        assert_eq!(
            read_frame(&mut bytes.as_slice(), largest())
                .await
                .unwrap()
                .len(),
            1_048_576
        );
    }

    #[tokio::test]
    async fn frame_above_the_link_limit_is_rejected() {
        let bytes = framed(&[b'x'; 65]);

        let result = read_frame(&mut bytes.as_slice(), limits(64)).await;

        assert!(matches!(
            result,
            Err(IpcError::FrameTooLarge { len: 65, max: 64 })
        ));
    }

    #[tokio::test]
    async fn closing_before_a_frame_is_reported_as_closed() {
        assert!(matches!(
            read_frame(&mut &b""[..], largest()).await,
            Err(IpcError::Closed)
        ));
    }

    #[tokio::test]
    async fn closing_inside_a_frame_is_reported_as_truncated() {
        let full = framed(b"payload");
        for cut in 1..full.len() {
            let result = read_frame(&mut full.get(..cut).unwrap(), largest()).await;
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
            read_frame(&mut &[0_u8, 0, 0, 0][..], largest()).await,
            Err(IpcError::EmptyFrame)
        ));
        assert!(matches!(
            read_frame(&mut &[0_u8, 0x10, 0, 1][..], largest()).await,
            Err(IpcError::FrameTooLarge { len: 1_048_577, .. })
        ));
    }

    #[tokio::test]
    async fn socket_errors_are_passed_on() {
        let result = read_frame(&mut Broken, largest()).await;

        assert!(matches!(result, Err(IpcError::Io(e)) if e.kind() == ErrorKind::ConnectionReset));
    }

    #[tokio::test]
    async fn socket_errors_inside_a_frame_are_not_truncation() {
        for prefix in [&[0_u8, 0][..], &[0, 0, 0, 5, b'x'][..]] {
            let mut reader = prefix.chain(Broken);

            let result = read_frame(&mut reader, largest()).await;

            assert!(
                matches!(result, Err(IpcError::Io(e)) if e.kind() == ErrorKind::ConnectionReset)
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn silent_peer_times_out() {
        let (_client, mut server) = tokio::io::duplex(64);
        let limits = Limits::new(64, Duration::from_millis(250)).unwrap();

        let result = read_frame(&mut server, limits).await;

        assert!(
            matches!(result, Err(IpcError::TimedOut { after }) if after == Duration::from_millis(250))
        );
    }

    #[tokio::test(start_paused = true)]
    async fn peer_that_stops_inside_a_frame_times_out() {
        let (mut client, mut server) = tokio::io::duplex(64);
        client.write_all(&[0, 0, 0, 9, b'x']).await.unwrap();

        let result = read_frame(&mut server, largest()).await;

        assert!(matches!(result, Err(IpcError::TimedOut { .. })));
    }

    #[tokio::test(start_paused = true)]
    async fn trickling_peer_cannot_stretch_the_frame_past_the_timeout() {
        let (mut client, mut server) = tokio::io::duplex(64);
        let started = tokio::time::Instant::now();
        // One byte every quarter of the timeout: each read succeeds quickly,
        // so only a deadline for the whole frame stops it.
        tokio::spawn(async move {
            for byte in framed(b"0123456789") {
                tokio::time::sleep(TIMEOUT / 4).await;
                if client.write_all(&[byte]).await.is_err() {
                    break;
                }
            }
        });

        let result = read_frame(&mut server, largest()).await;

        assert!(
            matches!(result, Err(IpcError::TimedOut { .. })),
            "{result:?}"
        );
        assert_eq!(started.elapsed(), TIMEOUT);
    }

    #[tokio::test(start_paused = true)]
    async fn peer_that_does_not_read_makes_the_write_time_out() {
        let (mut client, _server) = tokio::io::duplex(4);

        let result = write_frame(&mut client, b"more than four bytes", largest()).await;

        assert!(matches!(result, Err(IpcError::TimedOut { after }) if after == TIMEOUT));
    }

    #[tokio::test]
    async fn payload_above_the_limit_is_not_written_at_all() {
        let mut written = Vec::new();

        let too_large = write_frame(&mut written, &[b'x'; 9], limits(8)).await;
        let empty = write_frame(&mut written, b"", limits(8)).await;

        assert!(matches!(
            too_large,
            Err(IpcError::FrameTooLarge { len: 9, max: 8 })
        ));
        assert!(matches!(empty, Err(IpcError::EmptyFrame)));
        assert_eq!(written, b"");
    }

    #[tokio::test]
    async fn a_peer_that_leaves_after_the_prefix_fails_the_payload_write() {
        let (mut client, mut server) = tokio::io::duplex(4);
        // Takes the four-byte prefix, then hangs up.
        let reader = tokio::spawn(async move {
            let mut prefix = [0_u8; 4];
            server.read_exact(&mut prefix).await.unwrap();
            prefix
        });

        let result = write_frame(&mut client, &[b'x'; 16], largest()).await;

        assert!(
            matches!(&result, Err(IpcError::Io(e)) if e.kind() == ErrorKind::BrokenPipe),
            "{result:?}"
        );
        assert_eq!(reader.await.unwrap(), 16_u32.to_be_bytes());
    }

    #[tokio::test]
    async fn writing_to_a_closed_peer_fails() {
        let (mut client, server) = tokio::io::duplex(64);
        drop(server);

        let result = write_frame(&mut client, b"x", largest()).await;

        assert!(matches!(result, Err(IpcError::Io(e)) if e.kind() == ErrorKind::BrokenPipe));
    }
}
