//! Asking a name server one question.

use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpStream, UdpSocket};
use tokio::time::timeout;

use crate::wire::{self, MESSAGE_MAX, Response, WireError};
use crate::{BoxFuture, Kind, RecordName};

/// How long one query waits for one answer.
pub(crate) const QUERY_TIMEOUT: Duration = Duration::from_secs(3);

/// How many times a query is sent over UDP before it counts as lost.
const UDP_ATTEMPTS: usize = 3;

/// Carries one DNS message to a server and brings the answer back. It
/// does not decode anything and has no timeout; [`Client`] adds both.
pub trait Transport: Send + Sync {
    /// One datagram out, one datagram in.
    fn udp<'a>(&'a self, server: SocketAddr, query: &'a [u8])
    -> BoxFuture<'a, io::Result<Vec<u8>>>;

    /// The same over a TCP connection, with the two-byte length prefix.
    fn tcp<'a>(&'a self, server: SocketAddr, query: &'a [u8])
    -> BoxFuture<'a, io::Result<Vec<u8>>>;
}

/// The real network.
#[derive(Debug, Default, Clone, Copy)]
pub struct Network;

impl Transport for Network {
    fn udp<'a>(
        &'a self,
        server: SocketAddr,
        query: &'a [u8],
    ) -> BoxFuture<'a, io::Result<Vec<u8>>> {
        Box::pin(async move {
            let local: SocketAddr = if server.is_ipv4() {
                ([0, 0, 0, 0], 0).into()
            } else {
                ([0_u16; 8], 0).into()
            };
            let socket = UdpSocket::bind(local).await?;
            // Connected: only the server's address can answer.
            socket.connect(server).await?;
            socket.send(query).await?;
            let mut buf = vec![0_u8; MESSAGE_MAX.saturating_add(1)];
            let n = socket.recv(&mut buf).await?;
            buf.truncate(n);
            Ok(buf)
        })
    }

    fn tcp<'a>(
        &'a self,
        server: SocketAddr,
        query: &'a [u8],
    ) -> BoxFuture<'a, io::Result<Vec<u8>>> {
        Box::pin(async move {
            let mut stream = TcpStream::connect(server).await?;
            let len = u16::try_from(query.len()).map_err(|_| io::ErrorKind::InvalidInput)?;
            stream.write_all(&len.to_be_bytes()).await?;
            stream.write_all(query).await?;
            let mut prefix = [0_u8; 2];
            stream.read_exact(&mut prefix).await?;
            let len = usize::from(u16::from_be_bytes(prefix));
            if len > MESSAGE_MAX {
                return Err(io::ErrorKind::InvalidData.into());
            }
            let mut buf = vec![0_u8; len];
            stream.read_exact(&mut buf).await?;
            Ok(buf)
        })
    }
}

/// Why a query got no usable answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum QueryError {
    /// No answer in time, after every attempt.
    #[error("the name server did not answer in time")]
    Timeout,
    /// The connection failed.
    #[error("the name server could not be reached")]
    Io,
    /// The answer is not a well-formed message.
    #[error("the name server sent a bad message: {0}")]
    Wire(#[from] WireError),
    /// The answer is for another question than the one asked.
    #[error("the answer is not for the question")]
    Mismatch,
}

/// Sends queries and checks what comes back.
#[derive(Clone)]
pub struct Client {
    transport: Arc<dyn Transport>,
}

impl Client {
    /// A client over `transport`.
    #[must_use]
    pub fn new(transport: Arc<dyn Transport>) -> Self {
        Self { transport }
    }

    /// Asks `server` for `kind` records of `name`. UDP first, three tries;
    /// TCP when the answer is cut. The answer must carry the query's id and
    /// repeat its question.
    ///
    /// # Errors
    ///
    /// [`QueryError`] when nothing usable comes back.
    pub async fn ask(
        &self,
        server: SocketAddr,
        name: &RecordName,
        kind: Kind,
        recursion: bool,
    ) -> Result<Response, QueryError> {
        let mut id = [0_u8; 2];
        // Without randomness the id is guessable, which only weakens the
        // check against stray datagrams; the socket is connected as well.
        let _ = getrandom::fill(&mut id);
        let id = u16::from_be_bytes(id);
        let query = wire::encode_query(id, name, kind, recursion);

        let mut bytes = None;
        for _ in 0..UDP_ATTEMPTS {
            match timeout(QUERY_TIMEOUT, self.transport.udp(server, &query)).await {
                Ok(Ok(got)) => {
                    bytes = Some(got);
                    break;
                }
                Ok(Err(_)) => return Err(QueryError::Io),
                Err(_) => {}
            }
        }
        let bytes = bytes.ok_or(QueryError::Timeout)?;
        // A cut answer can end in the middle of a record, so the flag is read
        // from the header before the body is decoded.
        let cut = bytes.get(2).is_some_and(|flags| flags & 0x02 != 0);
        let response = if cut {
            let got = timeout(QUERY_TIMEOUT, self.transport.tcp(server, &query))
                .await
                .map_err(|_| QueryError::Timeout)?
                .map_err(|_| QueryError::Io)?;
            wire::decode_response(&got)?
        } else {
            wire::decode_response(&bytes)?
        };
        if response.id != id
            || response.question != name.as_str()
            || response.question_type != kind.code()
        {
            return Err(QueryError::Mismatch);
        }
        Ok(response)
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use crate::wire::build;
    use crate::{Behavior, FakeDns};
    use std::net::IpAddr;
    use tokio::net::TcpListener;

    const NS: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(203, 0, 113, 1));

    fn name() -> RecordName {
        RecordName::parse("_acme-challenge.example.com").unwrap()
    }

    fn client(dns: &Arc<FakeDns>) -> Client {
        Client::new(dns.clone())
    }

    fn world() -> Arc<FakeDns> {
        let dns = Arc::new(FakeDns::new());
        dns.add_zone(
            &crate::ZoneName::parse("example.com").unwrap(),
            &[("ns1.example.net", NS)],
        );
        dns
    }

    #[tokio::test(start_paused = true)]
    async fn a_silent_server_is_asked_three_times_then_times_out() {
        let dns = world();
        dns.behave(
            NS,
            Behavior {
                silent: true,
                ..Behavior::default()
            },
        );
        let result = client(&dns)
            .ask(SocketAddr::new(NS, 53), &name(), Kind::Txt, false)
            .await;
        assert_eq!(result, Err(QueryError::Timeout));
        assert_eq!(dns.queries().len(), 3);
    }

    #[tokio::test(start_paused = true)]
    async fn a_bad_answer_is_not_retried() {
        let dns = world();
        dns.behave(
            NS,
            Behavior {
                garbage: true,
                ..Behavior::default()
            },
        );
        let result = client(&dns)
            .ask(SocketAddr::new(NS, 53), &name(), Kind::Txt, false)
            .await;
        assert_eq!(result, Err(QueryError::Wire(WireError::Malformed)));
        assert_eq!(dns.queries().len(), 1);
    }

    #[tokio::test]
    async fn a_datagram_reaches_a_server_on_ipv6() {
        let server = tokio::net::UdpSocket::bind("[::1]:0").await.unwrap();
        let addr = server.local_addr().unwrap();
        let echo = tokio::spawn(async move {
            let mut buf = [0_u8; 16];
            let (n, from) = server.recv_from(&mut buf).await.unwrap();
            server.send_to(&buf[..n], from).await.unwrap();
        });

        let answer = Network.udp(addr, b"ping").await.unwrap();

        assert_eq!(answer, b"ping");
        echo.await.unwrap();
    }

    /// Answers with the right id but for another question.
    struct Elsewhere {
        other_name: &'static str,
        other_type: u16,
    }

    impl Transport for Elsewhere {
        fn udp<'a>(&'a self, _: SocketAddr, query: &'a [u8]) -> BoxFuture<'a, io::Result<Vec<u8>>> {
            let id = u16::from_be_bytes([query[0], query[1]]);
            let mut message = build::header(id, 0x8400, [1, 0, 0, 0]);
            build::question(&mut message, self.other_name, self.other_type);
            Box::pin(async move { Ok(message) })
        }

        fn tcp<'a>(&'a self, _: SocketAddr, _: &'a [u8]) -> BoxFuture<'a, io::Result<Vec<u8>>> {
            Box::pin(async { Err(io::ErrorKind::ConnectionRefused.into()) })
        }
    }

    #[tokio::test]
    async fn an_answer_to_another_name_or_type_is_refused() {
        for (other_name, other_type) in [
            ("other.example.com", 16),
            ("_acme-challenge.example.com", 1),
        ] {
            let client = Client::new(Arc::new(Elsewhere {
                other_name,
                other_type,
            }));
            let result = client
                .ask(SocketAddr::new(NS, 53), &name(), Kind::Txt, false)
                .await;
            assert_eq!(
                result,
                Err(QueryError::Mismatch),
                "{other_name} {other_type}"
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_answer_with_another_id_is_refused() {
        let dns = world();
        dns.behave(
            NS,
            Behavior {
                wrong_id: true,
                ..Behavior::default()
            },
        );
        let result = client(&dns)
            .ask(SocketAddr::new(NS, 53), &name(), Kind::Txt, false)
            .await;
        assert_eq!(result, Err(QueryError::Mismatch));
    }

    struct Refusing;

    impl Transport for Refusing {
        fn udp<'a>(&'a self, _: SocketAddr, _: &'a [u8]) -> BoxFuture<'a, io::Result<Vec<u8>>> {
            Box::pin(async { Err(io::ErrorKind::ConnectionRefused.into()) })
        }

        fn tcp<'a>(&'a self, _: SocketAddr, _: &'a [u8]) -> BoxFuture<'a, io::Result<Vec<u8>>> {
            Box::pin(async { Err(io::ErrorKind::ConnectionRefused.into()) })
        }
    }

    #[tokio::test]
    async fn a_refused_connection_is_an_io_error_at_once() {
        let client = Client::new(Arc::new(Refusing));
        let result = client
            .ask(SocketAddr::new(NS, 53), &name(), Kind::Txt, false)
            .await;
        assert_eq!(result, Err(QueryError::Io));
    }

    /// A DNS server on loopback that answers one query with `answer(query)`.
    async fn udp_server(answer: fn(&[u8]) -> Vec<u8>) -> SocketAddr {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = socket.local_addr().unwrap();
        tokio::spawn(async move {
            let mut buf = [0_u8; 512];
            let (n, from) = socket.recv_from(&mut buf).await.unwrap();
            socket
                .send_to(&answer(buf.get(..n).unwrap()), from)
                .await
                .unwrap();
        });
        addr
    }

    fn echo(query: &[u8]) -> Vec<u8> {
        let id = u16::from_be_bytes([query[0], query[1]]);
        let mut out = build::header(id, 0x8400, [1, 0, 0, 0]);
        out.extend_from_slice(query.get(12..).unwrap());
        out
    }

    #[tokio::test]
    async fn udp_over_a_real_socket_round_trips() {
        let server = udp_server(echo).await;
        let client = Client::new(Arc::new(Network));
        let response = client.ask(server, &name(), Kind::Txt, false).await.unwrap();
        assert!(response.authoritative);
        assert_eq!(response.question, name().as_str());
    }

    #[tokio::test]
    async fn tcp_over_a_real_socket_uses_a_length_prefix() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut prefix = [0_u8; 2];
            stream.read_exact(&mut prefix).await.unwrap();
            let mut query = vec![0_u8; usize::from(u16::from_be_bytes(prefix))];
            stream.read_exact(&mut query).await.unwrap();
            let answer = echo(&query);
            stream
                .write_all(&u16::try_from(answer.len()).unwrap().to_be_bytes())
                .await
                .unwrap();
            stream.write_all(&answer).await.unwrap();
        });
        let query = wire::encode_query(9, &name(), Kind::Txt, false);
        let bytes = Network.tcp(addr, &query).await.unwrap();
        assert_eq!(wire::decode_response(&bytes).unwrap().id, 9);
    }

    #[tokio::test]
    async fn a_tcp_answer_longer_than_the_cap_is_refused() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut sink = [0_u8; 64];
            let _ = stream.read(&mut sink).await.unwrap();
            stream
                .write_all(
                    &u16::try_from(MESSAGE_MAX.saturating_add(1))
                        .unwrap()
                        .to_be_bytes(),
                )
                .await
                .unwrap();
        });
        let error = Network.tcp(addr, &[0; 12]).await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[tokio::test]
    async fn an_oversized_udp_datagram_is_too_large() {
        let server = udp_server(|_| vec![0x80; 4097]).await;
        let client = Client::new(Arc::new(Network));
        let result = client.ask(server, &name(), Kind::Txt, false).await;
        assert_eq!(result, Err(QueryError::Wire(WireError::TooLarge)));
    }

    /// A server on a local port that answers any query with a message of
    /// `size` bytes, framed for TCP.
    async fn serve_answer_of(size: usize) -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut prefix = [0_u8; 2];
            stream.read_exact(&mut prefix).await.unwrap();
            let mut query = vec![0_u8; usize::from(u16::from_be_bytes(prefix))];
            stream.read_exact(&mut query).await.unwrap();
            stream
                .write_all(&u16::try_from(size).unwrap().to_be_bytes())
                .await
                .unwrap();
            // The body may not be read when the prefix is refused.
            let _ = stream.write_all(&vec![7_u8; size]).await;
        });
        address
    }

    #[tokio::test]
    async fn a_tcp_answer_of_exactly_the_most_bytes_is_read_and_one_more_is_not() {
        let address = serve_answer_of(MESSAGE_MAX).await;
        let answer = Network.tcp(address, b"query").await.unwrap();
        assert_eq!(answer.len(), MESSAGE_MAX);

        let address = serve_answer_of(MESSAGE_MAX + 1).await;
        let error = Network.tcp(address, b"query").await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }
}
