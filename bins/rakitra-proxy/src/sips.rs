//! Reading from an app a little at a time.
//!
//! hyper doubles the buffer of a connection each time a read fills it, up to
//! the longest head it takes. An app on the same server always has more to
//! give, so every answer would end up in a buffer of 24 KiB, and those are
//! what a proxy with many requests spends most of its memory on. A read that
//! never fills the first buffer keeps it at its first size.

use std::io::{self, IoSlice};
use std::pin::Pin;
use std::task::{Context, Poll, ready};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

/// The most bytes one read gives: one less than hyper's first buffer.
const SIP: usize = 8 * 1024 - 1;

/// A stream that gives at most [`SIP`] bytes a read, and writes as before.
#[derive(Debug)]
pub(crate) struct Sips<S>(S);

impl<S> Sips<S> {
    pub(crate) const fn new(stream: S) -> Self {
        Self(stream)
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for Sips<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let most = buffer.remaining().min(SIP);
        let mut sip = ReadBuf::new(buffer.initialize_unfilled_to(most));
        ready!(Pin::new(&mut self.0).poll_read(context, &mut sip))?;
        let read = sip.filled().len();
        buffer.advance(read);
        Poll::Ready(Ok(()))
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Sips<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(context, bytes)
    }

    fn poll_flush(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(context)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(context)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        parts: &[IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.0).poll_write_vectored(context, parts)
    }

    /// hyper copies bodies into one buffer when this is false.
    fn is_write_vectored(&self) -> bool {
        self.0.is_write_vectored()
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use http_body_util::{BodyExt, Empty};
    use hyper::Request;
    use hyper::body::Bytes;
    use hyper_util::rt::TokioIo;
    use tokio::io::{AsyncReadExt, AsyncWriteExt, BufWriter};
    use tokio::net::{UnixStream, unix};
    use tokio::sync::mpsc;

    use super::*;
    use crate::forward::tests::soon;

    /// A stream and its other end, with room for all the tests send.
    fn pair() -> (Sips<UnixStream>, unix::OwnedReadHalf, unix::OwnedWriteHalf) {
        let (ours, theirs) = UnixStream::pair().unwrap();
        let (read, write) = theirs.into_split();
        (Sips::new(ours), read, write)
    }

    #[tokio::test]
    async fn a_read_gives_one_sip_however_much_there_is() {
        let (mut ours, _read, mut theirs) = pair();
        let sent: Vec<u8> = (0..=u8::MAX).cycle().take(SIP + 10).collect();
        theirs.write_all(&sent).await.unwrap();

        let mut buffer = vec![0; 32 * 1024];
        assert_eq!(ours.read(&mut buffer).await.unwrap(), 8191);
        assert_eq!(buffer[..SIP], sent[..SIP]);
        assert_eq!(ours.read(&mut buffer).await.unwrap(), 10);
        assert_eq!(buffer[..10], sent[SIP..]);
    }

    /// Notes how much room each read has.
    struct Rooms<S>(S, mpsc::UnboundedSender<usize>);

    impl<S: AsyncRead + Unpin> AsyncRead for Rooms<S> {
        fn poll_read(
            mut self: Pin<&mut Self>,
            context: &mut Context<'_>,
            buffer: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            self.1.send(buffer.remaining()).unwrap();
            Pin::new(&mut self.0).poll_read(context, buffer)
        }
    }

    impl<S: AsyncWrite + Unpin> AsyncWrite for Rooms<S> {
        fn poll_write(
            mut self: Pin<&mut Self>,
            context: &mut Context<'_>,
            bytes: &[u8],
        ) -> Poll<io::Result<usize>> {
            Pin::new(&mut self.0).poll_write(context, bytes)
        }

        fn poll_flush(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
            Pin::new(&mut self.0).poll_flush(context)
        }

        fn poll_shutdown(
            mut self: Pin<&mut Self>,
            context: &mut Context<'_>,
        ) -> Poll<io::Result<()>> {
            Pin::new(&mut self.0).poll_shutdown(context)
        }
    }

    #[tokio::test]
    async fn hyper_reads_a_large_answer_into_its_first_buffer() {
        let (ours, mut read, mut theirs) = pair();
        let (note, mut rooms) = mpsc::unbounded_channel();
        let stream = TokioIo::new(Rooms(ours, note));
        let (mut sender, connection) = hyper::client::conn::http1::handshake(stream).await.unwrap();
        tokio::spawn(connection);
        tokio::spawn(async move {
            read.read_exact(&mut [0; 16]).await.unwrap();
            let mut answer = b"HTTP/1.1 200 OK\r\nContent-Length: 1048576\r\n\r\n".to_vec();
            answer.resize(answer.len().strict_add(1024 * 1024), b'a');
            theirs.write_all(&answer).await.unwrap();
        });

        let request = Request::new(Empty::<Bytes>::new());
        let answer = soon(sender.send_request(request)).await.unwrap();
        let body = soon(answer.into_body().collect()).await.unwrap().to_bytes();

        assert_eq!(body.len(), 1024 * 1024);
        rooms.close();
        while let Some(room) = rooms.recv().await {
            assert!(room <= 8 * 1024, "a buffer grew to {room}");
        }
    }

    #[tokio::test]
    async fn a_read_adds_to_what_a_small_buffer_already_holds() {
        let (mut ours, _read, mut theirs) = pair();
        theirs.write_all(b"cdefg").await.unwrap();

        let mut room = [0; 4];
        let mut buffer = ReadBuf::new(&mut room);
        buffer.put_slice(b"ab");
        std::future::poll_fn(|context| Pin::new(&mut ours).poll_read(context, &mut buffer))
            .await
            .unwrap();

        assert_eq!(buffer.filled(), b"abcd");
    }

    #[tokio::test]
    async fn the_end_of_the_stream_is_passed_on() {
        let (mut ours, read, write) = pair();
        drop((read, write));

        assert_eq!(ours.read(&mut [0; 8]).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn writes_go_through_whole_and_end_with_a_shutdown() {
        let (mut ours, mut theirs, _write) = pair();
        assert!(ours.is_write_vectored());
        let parts = [IoSlice::new(b"one "), IoSlice::new(b"two ")];

        assert_eq!(ours.write_vectored(&parts).await.unwrap(), 8);
        ours.write_all(b"three").await.unwrap();
        ours.shutdown().await.unwrap();

        let mut heard = String::new();
        soon(theirs.read_to_string(&mut heard)).await.unwrap();
        assert_eq!(heard, "one two three");
    }

    #[test]
    fn a_stream_that_writes_one_part_at_a_time_says_so() {
        let stream = Rooms(tokio::io::sink(), mpsc::unbounded_channel().0);

        assert!(!Sips::new(stream).is_write_vectored());
    }

    #[tokio::test]
    async fn a_flush_reaches_the_stream() {
        let (ours, mut theirs) = UnixStream::pair().unwrap();
        let mut ours = Sips::new(BufWriter::new(ours));
        ours.write_all(b"held").await.unwrap();

        ours.flush().await.unwrap();

        drop(ours);
        let mut heard = String::new();
        theirs.read_to_string(&mut heard).await.unwrap();
        assert_eq!(heard, "held");
    }
}
