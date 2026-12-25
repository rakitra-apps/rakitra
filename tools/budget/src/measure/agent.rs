//! Measures `rakitrad --role agent`: it dials a fake main that answers its
//! hello and then pings it as fast as it will answer.

use std::ffi::{OsStr, OsString};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rakitra_link::{Message, accept_hello, receive, send, server_config};
use rakitra_pki::{Ca, WorkerRequest};

use super::{Fault, Measurement, Tally, memory, private_parent, start};

/// What the agent logs once it has its credentials and is about to dial.
const AGENT_READY: &str = "rakitrad agent started";

/// How many pings the fake main sends over one channel.
const PINGS: u64 = 2000;

/// Writes `contents` to `dir/name` with `mode`.
fn put(dir: &Path, name: &str, contents: &str, mode: u32) -> Result<(), Fault> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(dir.join(name))
        .and_then(|mut file| file.write_all(contents.as_bytes()))
        .map_err(Fault::io(format!("writing {name}")))
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| i64::try_from(since.as_secs()).unwrap_or(0))
}

/// What the fake main holds: its listener, its TLS configuration, and the
/// credentials the agent under test is given.
struct FakeMain {
    listener: std::net::TcpListener,
    port: u16,
    server: std::sync::Arc<rustls::ServerConfig>,
    ca: String,
    worker_pem: String,
    worker_key: String,
}

impl FakeMain {
    fn ca_pem(&self) -> &str {
        &self.ca
    }
}

/// `result` of a step of the test authority, its failure named `what`.
fn authority<T, E: std::fmt::Display>(result: Result<T, E>, what: &str) -> Result<T, Fault> {
    result.map_err(|error| Fault::WrongAnswer {
        who: "test authority",
        detail: format!("{what}: {error}"),
    })
}

/// A test authority, the agent's credentials from it, and a loopback listener
/// for the fake main.
// Left out of the shipped-coverage gate (coverage-exclusions.toml): every step
// fails only on a broken random source or a machine without loopback.
#[cfg_attr(coverage_nightly, coverage(off))]
fn fake_main(now: i64) -> Result<FakeMain, Fault> {
    let (ca, _key) = authority(Ca::generate(now), "creating the authority")?;
    let name: rakitra_core::ServerName = authority("edge-1".parse(), "naming")?;
    let request = authority(WorkerRequest::generate(&name), "creating a worker key")?;
    let issued = authority(
        ca.sign_worker(&request.csr_pem, &name, now),
        "signing the worker",
    )?;
    let (cert, key) = authority(
        ca.issue_endpoint(rakitra_link::SERVER_NAME, now),
        "issuing main's certificate",
    )?;
    let server = authority(
        server_config(ca.certificate_pem(), &cert, &key),
        "building main's configuration",
    )?;
    let listener = std::net::TcpListener::bind("127.0.0.1:0")
        .map_err(Fault::io("listening as the fake main"))?;
    listener
        .set_nonblocking(true)
        .map_err(Fault::io("making the listener non-blocking"))?;
    let port = listener
        .local_addr()
        .map_err(Fault::io("reading the listener's port"))?
        .port();
    Ok(FakeMain {
        listener,
        port,
        server,
        ca: ca.certificate_pem().to_owned(),
        worker_pem: issued.certificate_pem,
        worker_key: request.key_pem.as_str().to_owned(),
    })
}

/// The agent said something the fake main cannot accept.
fn wrong(detail: impl std::fmt::Display) -> Fault {
    Fault::WrongAnswer {
        who: "agent",
        detail: detail.to_string(),
    }
}

/// Accepts the agent on `listener`, greets it and pings it `PINGS` times;
/// the number of pongs that came back right.
async fn ping_agent(
    listener: std::net::TcpListener,
    acceptor: tokio_rustls::TlsAcceptor,
    now: i64,
    patience: Duration,
) -> Result<u64, Fault> {
    let listener = tokio::net::TcpListener::from_std(listener)
        .map_err(Fault::io("handing the listener to the runtime"))?;
    tokio::time::timeout(patience, async {
        let (tcp, _) = listener
            .accept()
            .await
            .map_err(Fault::io("accepting the agent"))?;
        // As the proxy does for a worker: a small answer must not wait
        // for the delayed ACK (40 ms a ping).
        let _ = tcp.set_nodelay(true);
        let mut tls = acceptor
            .accept(tcp)
            .await
            .map_err(Fault::io("handshaking with the agent"))?;
        accept_hello(&mut tls, now.saturating_mul(1000))
            .await
            .map_err(wrong)?;
        let mut answered = 0_u64;
        for seq in 0..PINGS {
            send(&mut tls, &Message::Ping { seq })
                .await
                .map_err(wrong)?;
            match receive(&mut tls).await {
                Ok(Message::Pong { seq: back }) if back == seq => {
                    answered = answered.saturating_add(1);
                }
                other => {
                    return Err(wrong(format!("{other:?}")));
                }
            }
        }
        Ok(answered)
    })
    .await
    .map_err(|_| Fault::NotReady { after: patience })?
}

/// Runs `program args… --role agent --agent-state-dir …` against a fake
/// main on loopback and measures it. The state directory is `state_dir`, or
/// a new one in a private temporary directory.
pub(crate) fn agent(
    program: &OsStr,
    args: &[OsString],
    state_dir: Option<PathBuf>,
    patience: Duration,
) -> Result<Measurement, Fault> {
    let parent = private_parent()?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(Fault::io("starting the fake main's runtime"))?;
    let now = now_secs();
    let main = fake_main(now)?;

    let state = state_dir.unwrap_or_else(|| parent.path().join("agent"));
    if !state.exists() {
        fs::create_dir(&state).map_err(Fault::io("creating the state directory"))?;
        put(&state, "main", &format!("127.0.0.1:{}", main.port), 0o644)?;
        put(&state, "ca.pem", main.ca_pem(), 0o644)?;
        put(&state, "worker.pem", &main.worker_pem, 0o644)?;
        put(&state, "worker.key", &main.worker_key, 0o600)?;
    }
    let (running, size) = start(
        program,
        Command::new(program)
            .args(args)
            .arg("--role")
            .arg("agent")
            .arg("--agent-state-dir")
            .arg(&state),
        AGENT_READY,
        patience,
    )?;

    let acceptor = tokio_rustls::TlsAcceptor::from(main.server);
    let answered = runtime.block_on(ping_agent(main.listener, acceptor, now, patience))?;
    if answered == 0 {
        return Err(Fault::NothingAnswered { who: "agent" });
    }
    let peak_kib = memory(&running, "VmHWM")?;
    let idle_kib = memory(&running, "VmRSS")?;
    Ok(Measurement {
        size_kib: size.div_ceil(1024),
        idle_kib,
        peak_kib,
        load: Tally {
            answered,
            ..Tally::default()
        },
    })
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn what_the_test_authority_could_not_do_is_named() {
        let failed = authority::<(), _>(Err("no entropy"), "creating the authority");

        let Err(Fault::WrongAnswer { who, detail }) = failed else {
            panic!("not a wrong answer");
        };
        assert_eq!(who, "test authority");
        assert_eq!(detail, "creating the authority: no entropy");
    }

    #[test]
    fn what_the_agent_got_wrong_is_named() {
        let Fault::WrongAnswer { who, detail } = wrong("boom") else {
            panic!("not a wrong answer");
        };
        assert_eq!((who, detail.as_str()), ("agent", "boom"));
    }

    /// Runs the fake main's pings against an agent that answers each ping
    /// with `answer(seq)`; the agent stops when the pings do.
    fn ping_with(answer: fn(u64) -> u64) -> Result<u64, Fault> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let now = now_secs();
        let main = fake_main(now).unwrap();
        let client =
            rakitra_link::client_config(&main.ca, &main.worker_pem, &main.worker_key).unwrap();
        let address = format!("127.0.0.1:{}", main.port);
        let acceptor = tokio_rustls::TlsAcceptor::from(main.server);
        runtime.block_on(async move {
            let far = tokio::spawn(async move {
                let mut stream =
                    rakitra_link::connect(&address, client, "test", Duration::from_secs(20))
                        .await
                        .unwrap();
                while let Ok(Message::Ping { seq }) = receive(&mut stream).await {
                    if send(&mut stream, &Message::Pong { seq: answer(seq) })
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
            });
            let answered = ping_agent(main.listener, acceptor, now, Duration::from_secs(20)).await;
            far.abort();
            answered
        })
    }

    #[test]
    fn every_pong_that_comes_back_right_is_counted() {
        assert_eq!(ping_with(|seq| seq).unwrap(), PINGS);
    }

    #[test]
    fn a_pong_for_another_ping_is_a_wrong_answer() {
        let Err(Fault::WrongAnswer { who, detail }) = ping_with(|seq| seq.saturating_add(1)) else {
            panic!("a wrong pong was accepted");
        };
        assert_eq!(who, "agent");
        assert!(detail.contains("Pong"), "{detail}");
    }
}
