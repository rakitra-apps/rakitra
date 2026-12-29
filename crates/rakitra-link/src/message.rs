//! The messages of the channel and how they travel.

use std::time::Duration;

use rakitra_core::{ImageRef, ReleasePath, Services};
use rakitra_ipc::helper::{BuildSpec, HelperRequest, HelperResponse};
use rakitra_ipc::proxy::{ProxyRequest, ProxyResponse};
use rakitra_ipc::{IpcError, Limits, read_frame, write_frame};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncWrite};

use crate::LinkError;

/// The ALPN protocol of the channel. The proxy sends a connection that
/// offers it to `rakitrad`, and every other visitor to the web.
pub const ALPN: &[u8] = b"rakitra-agent/1";

/// The version of the messages. A side that speaks another one is refused
/// ([`Refusal::UnsupportedVersion`]).
pub const PROTOCOL_VERSION: u32 = 18;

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
    /// Main asks the worker's `rakitra-helper` to do something (ADR 0030).
    /// The worker answers with a [`Message::Reply`] of the same `id`.
    Call {
        /// Chosen by main, unique on this channel while the call is open.
        id: u64,
        /// What to ask the helper.
        request: HelperRequest,
    },
    /// Main asks the worker to do something on its disk (ADR 0031). The
    /// worker answers with a [`Message::Worked`] of the same `id`.
    Work {
        /// Chosen by main, unique on this channel while the call is open.
        id: u64,
        /// What to do.
        request: DiskRequest,
    },
    /// The worker's answer to a [`Message::Work`].
    Worked {
        /// The `id` of the call.
        id: u64,
        /// What came of it.
        outcome: DiskOutcome,
    },
    /// Main asks the worker's `rakitra-proxy` to do something (ADR 0034):
    /// its route table, its certificates. The worker answers with a
    /// [`Message::Proxied`] of the same `id`.
    Proxy {
        /// Chosen by main, unique on this channel while the call is open.
        id: u64,
        /// What to ask the proxy.
        request: ProxyRequest,
    },
    /// The worker's answer to a [`Message::Proxy`].
    Proxied {
        /// The `id` of the call.
        id: u64,
        /// What came of it.
        outcome: ProxyOutcome,
    },
    /// The worker asks for a new certificate before its own runs out
    /// (ADR 0038), with a request made from the key it already has.
    /// Main answers with a [`Message::Renewed`].
    Renew {
        /// The PEM certificate request.
        csr_pem: String,
    },
    /// Main's answer to a [`Message::Renew`]: the new certificate, or
    /// `None` when main declines (too early, or not allowed).
    Renewed {
        /// The PEM certificate, when main issued one.
        certificate_pem: Option<String>,
    },
    /// The worker's answer to a [`Message::Call`].
    Reply {
        /// The `id` of the call.
        id: u64,
        /// What came of it.
        outcome: Outcome,
    },
}

/// How much a copy on the worker may write; the worker never copies more
/// than its own ceiling, whatever main asks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CopyBounds {
    /// The most bytes of file content.
    pub max_bytes: u64,
    /// The most entries of every kind.
    pub max_entries: u64,
}

/// The most bytes of an archive one `upload_chunk` carries before it is
/// written in hex: the hex text must fit a frame with room to spare.
pub const UPLOAD_CHUNK: usize = 24 * 1024;

/// `bytes` as lowercase hex.
#[must_use]
pub fn encode_chunk(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut text = String::with_capacity(bytes.len().saturating_mul(2));
    for byte in bytes {
        // Writing to a string cannot fail.
        let _ = write!(text, "{byte:02x}");
    }
    text
}

/// The bytes `text` writes in hex, or `None` when it is not lowercase hex of
/// an even length or holds more than [`UPLOAD_CHUNK`] bytes.
#[must_use]
pub fn decode_chunk(text: &str) -> Option<Vec<u8>> {
    let digits = text.as_bytes();
    if !digits.len().is_multiple_of(2) || digits.len() / 2 > UPLOAD_CHUNK {
        return None;
    }
    let value = |digit: u8| {
        if digit.is_ascii_uppercase() {
            return None;
        }
        char::from(digit)
            .to_digit(16)
            .and_then(|digit| u8::try_from(digit).ok())
    };
    digits
        .as_chunks::<2>()
        .0
        .iter()
        .map(|[high, low]| value(*high)?.checked_shl(4)?.checked_add(value(*low)?))
        .collect()
}

/// One env var of an app, sealed to the worker's key (ADR 0029).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SealedVar {
    /// The variable's name.
    pub name: String,
    /// `WorkerPublicKey::seal`'s bytes: only the worker opens them.
    pub sealed: Vec<u8>,
}

/// The most sealed bytes of one var in one part.
const ENV_PIECE: usize = 8 * 1024;

/// How large the vars of one part may be as JSON, leaving room in the frame
/// for the rest of the message.
const ENV_PART_BUDGET: usize = 48 * 1024;

/// What a var takes as JSON at most: a byte of `sealed` is up to four
/// characters.
const fn env_cost(name: &str, sealed: usize) -> usize {
    sealed
        .saturating_mul(4)
        .saturating_add(name.len())
        .saturating_add(32)
}

/// The [`DiskRequest::StageEnv`] messages that carry `vars`, each fitting a
/// frame. There is always at least one, so that an empty env is staged too.
#[must_use]
pub fn env_parts(server: &str, app: &str, vars: Vec<SealedVar>) -> Vec<DiskRequest> {
    let mut parts: Vec<Vec<SealedVar>> = Vec::new();
    let mut current: Vec<SealedVar> = Vec::new();
    let mut used = 0_usize;
    let mut push = |name: &str, sealed: &[u8]| {
        let cost = env_cost(name, sealed.len());
        if used.saturating_add(cost) > ENV_PART_BUDGET && used > 0 {
            parts.push(std::mem::take(&mut current));
            used = 0;
        }
        used = used.saturating_add(cost);
        current.push(SealedVar {
            name: name.to_owned(),
            sealed: sealed.to_vec(),
        });
    };
    for var in vars {
        if var.sealed.is_empty() {
            push(&var.name, &[]);
        }
        for piece in var.sealed.chunks(ENV_PIECE) {
            push(&var.name, piece);
        }
    }
    parts.push(current);
    let count = parts.len();
    parts
        .into_iter()
        .zip(0_u16..)
        .map(|(vars, part)| DiskRequest::StageEnv {
            server: server.to_owned(),
            app: app.to_owned(),
            vars,
            part,
            last: usize::from(part).saturating_add(1) == count,
        })
        .collect()
}

/// What main asks the worker to do on its own disk (ADR 0031). Names are
/// the text forms of the validated types; the worker parses them again and
/// refuses what does not parse.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, tag = "op", rename_all = "snake_case")]
pub enum DiskRequest {
    /// Points `<app>/current` at a release.
    PointCurrent {
        /// The app.
        app: String,
        /// The release.
        release: String,
    },
    /// Removes `<app>/current`.
    RemoveCurrent {
        /// The app.
        app: String,
    },
    /// Removes a release directory.
    RemoveRelease {
        /// The app.
        app: String,
        /// The release.
        release: String,
    },
    /// Whether a deployment's source is there.
    HasSource {
        /// The app.
        app: String,
        /// The deployment.
        deployment: String,
    },
    /// Removes a deployment's source.
    RemoveSource {
        /// The app.
        app: String,
        /// The deployment.
        deployment: String,
    },
    /// The deployments an app has a source for.
    Sources {
        /// The app.
        app: String,
    },
    /// The deployments an app has an unfinished upload for.
    PartialSources {
        /// The app.
        app: String,
    },
    /// The releases an app has.
    Releases {
        /// The app.
        app: String,
    },
    /// The apps that have a directory.
    Apps,
    /// The instances that have a unit.
    Units,
    /// Copies the repository the helper fetched into a deployment's source.
    CopyFetch {
        /// The app.
        app: String,
        /// The deployment.
        deployment: String,
        /// How much the copy may write.
        bounds: CopyBounds,
    },
    /// Copies the last build into a release.
    CopyBuild {
        /// The app.
        app: String,
        /// The release.
        release: String,
        /// How much the copy may write.
        bounds: CopyBounds,
    },
    /// Copies a source that needs no build into a release.
    CopySource {
        /// The app.
        app: String,
        /// The deployment.
        deployment: String,
        /// The release.
        release: String,
        /// How much the copy may write.
        bounds: CopyBounds,
    },
    /// Detects the project in a deployment's source, installs its
    /// toolchain, and answers how to build and start it.
    Plan {
        /// The app.
        app: String,
        /// The deployment.
        deployment: String,
    },
    /// One health check of the instance on a port of the worker itself
    /// (ADR 0021): `done` when it passes, `failed` with why when not.
    Probe {
        /// The instance's port.
        port: u16,
        /// The path to ask for, or `None` to only connect.
        path: Option<String>,
        /// Whether the port is one a container publishes: without a path,
        /// the connection must then not be closed at once.
        published: bool,
    },
    /// Finds the Dockerfile a container app is built with in a deployment's
    /// source: [`DiskOutcome::Dockerfile`].
    PlanImage {
        /// The app.
        app: String,
        /// The deployment.
        deployment: String,
    },
    /// Reads the services of a Compose app from a deployment's source:
    /// [`DiskOutcome::Services`].
    PlanCompose {
        /// The app.
        app: String,
        /// The deployment.
        deployment: String,
    },
    /// Reads the status of the instance of `app` on `port` from systemd on
    /// the worker (ADR 0035).
    Status {
        /// The app.
        app: String,
        /// The instance's port.
        port: u16,
    },
    /// Starts receiving a deployment's source as a `.tar.gz` in pieces
    /// (ADR 0033): the worker unpacks it as it arrives, with the same limits
    /// an upload to main has.
    UploadBegin {
        /// The app.
        app: String,
        /// The deployment.
        deployment: String,
    },
    /// The next piece of the archive, in lowercase hex ([`encode_chunk`]),
    /// at most [`UPLOAD_CHUNK`] bytes before encoding. Pieces are sent one at
    /// a time, each after the answer to the one before.
    UploadChunk {
        /// The app.
        app: String,
        /// The deployment.
        deployment: String,
        /// The piece, in hex.
        data: String,
    },
    /// The archive ended: the worker finishes unpacking and makes it the
    /// deployment's source.
    UploadFinish {
        /// The app.
        app: String,
        /// The deployment.
        deployment: String,
    },
    /// Drops a deployment's unfinished upload and what it unpacked. Nothing
    /// to drop is done as well.
    UploadAbort {
        /// The app.
        app: String,
        /// The deployment.
        deployment: String,
    },
    /// Removes an app's whole directory.
    RemoveApp {
        /// The app.
        app: String,
    },
    /// Removes an app's staged env file.
    RemoveEnv {
        /// The app.
        app: String,
    },
    /// Removes every staged env file.
    ClearEnvStaging,
    /// Opens the sealed vars and stages them as the app's env file. An env
    /// too large for one frame comes as several of these, in order, built
    /// by [`env_parts`].
    StageEnv {
        /// The worker's name, which the vars were sealed under.
        server: String,
        /// The app.
        app: String,
        /// The sealed vars. A var cut in two is named again at the start
        /// of the next part.
        vars: Vec<SealedVar>,
        /// Which part this is, from 0.
        part: u16,
        /// Whether it is the last one: the worker stages the file then.
        last: bool,
    },
}

/// Where the image of a Compose service comes from, as a worker read it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, tag = "from", rename_all = "snake_case")]
pub enum WireImageSource {
    /// Pulled from a registry.
    Pull {
        /// The image.
        image: ImageRef,
    },
    /// Built from the source.
    Build {
        /// The folder of the source given to the build, or all of it.
        context: Option<ReleasePath>,
        /// The Dockerfile, from the top of the source.
        dockerfile: ReleasePath,
    },
}

/// How to start what a plan builds, in text the worker's and main's parsers
/// both check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WireStart {
    /// Whether the program is a file of the toolchains directory, not of
    /// the release.
    pub in_toolchain: bool,
    /// The program's path, relative to that directory.
    pub program: String,
    /// Its arguments.
    pub args: Vec<String>,
}

/// What the worker found in a deployment's source and made ready to build:
/// the project detected, its toolchain installed (ADR 0031).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, tag = "kind", rename_all = "snake_case")]
pub enum WirePlan {
    /// A static site, published by the helper.
    Site {
        /// The folder of the source it serves, or the source itself.
        dir: Option<String>,
    },
    /// A finished program, copied into the release as it is.
    Binary {
        /// How to start it.
        start: WireStart,
        /// The path the health check asks for.
        health: Option<String>,
    },
    /// A program built by the helper.
    Program {
        /// The helper's build request.
        build: BuildSpec,
        /// How to start what it builds.
        start: WireStart,
        /// The path the health check asks for.
        health: Option<String>,
    },
}

/// What came of a [`DiskRequest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, tag = "kind", rename_all = "snake_case")]
pub enum DiskOutcome {
    /// Done, with nothing to tell.
    Done,
    /// Yes or no.
    Present {
        /// Whether it is.
        present: bool,
    },
    /// The status of an instance: what [`DiskRequest::Status`] asked.
    Status {
        /// The state's name, as `InstanceState::name` spells it.
        state: String,
        /// systemd's finer state.
        sub_state: String,
        /// The process id of its main process, while it has one.
        main_pid: Option<u32>,
        /// How often systemd restarted it.
        restarts: u32,
    },
    /// Names: deployments, releases or apps.
    Names {
        /// The names.
        names: Vec<String>,
    },
    /// Instances, as the app and its port.
    Units {
        /// The app of each instance and its port.
        units: Vec<(String, u16)>,
    },
    /// The answer to a [`DiskRequest::PlanImage`].
    Dockerfile {
        /// The Dockerfile, from the top of the source.
        path: ReleasePath,
    },
    /// The answer to a [`DiskRequest::PlanCompose`].
    Services {
        /// The services, in the order they start.
        services: Services<WireImageSource>,
    },
    /// The plan of a [`DiskRequest::Plan`].
    Planned {
        /// What to build and how to start it.
        plan: WirePlan,
    },
    /// It failed; `reason` says in a line, never with a secret in it.
    Failed {
        /// Why, in a line.
        reason: String,
    },
    /// The worker is already doing as much as it takes on at once.
    Busy,
}

/// What came of a [`Message::Proxy`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, tag = "kind", rename_all = "snake_case")]
pub enum ProxyOutcome {
    /// The proxy answered (which may itself be a refusal).
    Answered {
        /// The proxy's answer.
        response: ProxyResponse,
    },
    /// The worker has no proxy to reach, or it did not answer in time.
    Unavailable,
    /// The worker is already doing as much as it takes on at once.
    Busy,
}

/// What came of a [`Message::Call`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, tag = "kind", rename_all = "snake_case")]
pub enum Outcome {
    /// The helper answered.
    Answered {
        /// The helper's answer (which may itself be a refusal).
        response: HelperResponse,
    },
    /// The worker could not reach its helper in time.
    Unavailable,
    /// The worker does not pass this request on: it is one main may not
    /// make from a distance ([`may_relay`]).
    NotAllowed,
    /// The worker is already doing as much as it takes on at once.
    Busy,
}

/// Whether a worker passes `request` on to its helper. Firewall and host
/// hardening are confirmed from a second session on the host itself and
/// never travel the channel.
#[must_use]
pub const fn may_relay(request: &HelperRequest) -> bool {
    !matches!(
        request,
        HelperRequest::ApplyFirewall { .. }
            | HelperRequest::ConfirmFirewall
            | HelperRequest::Harden { .. }
    )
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
#[cfg_attr(coverage_nightly, coverage(off))]
fn limits() -> Limits {
    match Limits::new(FRAME_LIMIT, IDLE_LIMIT) {
        Ok(limits) => limits,
        Err(_) => unreachable!("the frame limit is within MAX_FRAME_LEN"),
    }
}

/// `message` as JSON. A message of this protocol always serializes; the
/// refusal is there for the type system.
#[cfg_attr(coverage_nightly, coverage(off))]
fn encode(message: &Message) -> Result<Vec<u8>, LinkError> {
    serde_json::to_vec(message).map_err(|_| LinkError::Malformed)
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
    let payload = encode(message)?;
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
    #[test]
    fn an_upload_chunk_is_24_kib() {
        assert_eq!(UPLOAD_CHUNK, 24_576);
    }

    use tokio::io::duplex;

    use super::*;

    #[test]
    fn a_var_too_large_for_the_budget_alone_still_goes_in_the_first_part() {
        let var = SealedVar {
            name: "N".repeat(ENV_PART_BUDGET),
            sealed: vec![1],
        };

        let parts = env_parts("s", "a", vec![var]);

        assert_eq!(parts.len(), 1);
        assert!(matches!(
            &parts[0],
            DiskRequest::StageEnv { vars, last: true, .. } if vars.len() == 1
        ));
    }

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
    async fn a_call_and_its_reply_travel_and_come_out_the_same() {
        let (mut a, mut b) = duplex(4096);
        let call = Message::Call {
            id: 3,
            request: HelperRequest::Version,
        };
        let replies = [
            Outcome::Answered {
                response: HelperResponse::Pong,
            },
            Outcome::Unavailable,
            Outcome::NotAllowed,
            Outcome::Busy,
        ];

        send(&mut a, &call).await.unwrap();
        assert_eq!(receive(&mut b).await.unwrap(), call);
        for outcome in replies {
            let reply = Message::Reply { id: 3, outcome };
            send(&mut a, &reply).await.unwrap();
            assert_eq!(receive(&mut b).await.unwrap(), reply);
        }
    }

    #[tokio::test]
    async fn a_disk_request_and_its_outcome_travel_and_come_out_the_same() {
        let (mut a, mut b) = duplex(8192);
        let bounds = CopyBounds {
            max_bytes: 10,
            max_entries: 2,
        };
        let requests = [
            DiskRequest::Apps,
            DiskRequest::UploadBegin {
                app: "shop".to_owned(),
                deployment: "d1".to_owned(),
            },
            DiskRequest::UploadChunk {
                app: "shop".to_owned(),
                deployment: "d1".to_owned(),
                data: encode_chunk(&[0, 15, 255]),
            },
            DiskRequest::UploadFinish {
                app: "shop".to_owned(),
                deployment: "d1".to_owned(),
            },
            DiskRequest::UploadAbort {
                app: "shop".to_owned(),
                deployment: "d1".to_owned(),
            },
            DiskRequest::PointCurrent {
                app: "shop".to_owned(),
                release: "3".to_owned(),
            },
            DiskRequest::CopyBuild {
                app: "shop".to_owned(),
                release: "3".to_owned(),
                bounds,
            },
            DiskRequest::StageEnv {
                server: "w1".to_owned(),
                app: "shop".to_owned(),
                vars: vec![SealedVar {
                    name: "KEY".to_owned(),
                    sealed: vec![1, 2, 3],
                }],
                part: 0,
                last: true,
            },
        ];
        let outcomes = [
            DiskOutcome::Done,
            DiskOutcome::Present { present: true },
            DiskOutcome::Names {
                names: vec!["a".to_owned()],
            },
            DiskOutcome::Units {
                units: vec![("shop".to_owned(), 3000)],
            },
            DiskOutcome::Failed {
                reason: "no".to_owned(),
            },
            DiskOutcome::Busy,
        ];

        for request in requests {
            let work = Message::Work { id: 4, request };
            send(&mut a, &work).await.unwrap();
            assert_eq!(receive(&mut b).await.unwrap(), work);
        }
        for outcome in outcomes {
            let worked = Message::Worked { id: 4, outcome };
            send(&mut a, &worked).await.unwrap();
            assert_eq!(receive(&mut b).await.unwrap(), worked);
        }
    }

    #[tokio::test]
    async fn a_status_crosses_the_wire() {
        let (mut a, mut b) = duplex(4096);
        let messages = [
            Message::Work {
                id: 1,
                request: DiskRequest::Status {
                    app: "shop".to_owned(),
                    port: 20001,
                },
            },
            Message::Worked {
                id: 1,
                outcome: DiskOutcome::Status {
                    state: "active".to_owned(),
                    sub_state: "running".to_owned(),
                    main_pid: Some(42),
                    restarts: 2,
                },
            },
        ];

        for message in messages {
            send(&mut a, &message).await.unwrap();
            assert_eq!(receive(&mut b).await.unwrap(), message);
        }
    }

    #[tokio::test]
    async fn renewals_cross_the_wire() {
        let (mut a, mut b) = duplex(4096);
        let messages = [
            Message::Renew {
                csr_pem: "csr".to_owned(),
            },
            Message::Renewed {
                certificate_pem: Some("pem".to_owned()),
            },
            Message::Renewed {
                certificate_pem: None,
            },
        ];

        for message in messages {
            send(&mut a, &message).await.unwrap();
            assert_eq!(receive(&mut b).await.unwrap(), message);
        }
    }

    #[tokio::test]
    async fn proxy_calls_cross_the_wire() {
        let (mut a, mut b) = duplex(4096);
        let messages = [
            Message::Proxy {
                id: 5,
                request: ProxyRequest::Status,
            },
            Message::Proxied {
                id: 5,
                outcome: ProxyOutcome::Answered {
                    response: ProxyResponse::Stored,
                },
            },
            Message::Proxied {
                id: 6,
                outcome: ProxyOutcome::Unavailable,
            },
            Message::Proxied {
                id: 7,
                outcome: ProxyOutcome::Busy,
            },
        ];

        for message in messages {
            send(&mut a, &message).await.unwrap();
            assert_eq!(receive(&mut b).await.unwrap(), message);
        }
    }

    #[tokio::test]
    async fn plans_and_probes_cross_the_wire() {
        let (mut a, mut b) = duplex(4096);
        let start = WireStart {
            in_toolchain: true,
            program: "node/bin/node".to_owned(),
            args: vec!["server.js".to_owned()],
        };
        let messages = [
            Message::Work {
                id: 1,
                request: DiskRequest::Plan {
                    app: "shop".to_owned(),
                    deployment: "d1".to_owned(),
                },
            },
            Message::Work {
                id: 3,
                request: DiskRequest::PlanImage {
                    app: "shop".to_owned(),
                    deployment: "d1".to_owned(),
                },
            },
            Message::Work {
                id: 4,
                request: DiskRequest::PlanCompose {
                    app: "shop".to_owned(),
                    deployment: "d1".to_owned(),
                },
            },
            Message::Worked {
                id: 3,
                outcome: DiskOutcome::Dockerfile {
                    path: "Dockerfile".parse().unwrap(),
                },
            },
            Message::Worked {
                id: 4,
                outcome: DiskOutcome::Services {
                    services: rakitra_core::Services::try_from(vec![rakitra_core::Service {
                        name: "web".parse().unwrap(),
                        image: WireImageSource::Build {
                            context: None,
                            dockerfile: "Dockerfile".parse().unwrap(),
                        },
                        command: Vec::new(),
                        env: Vec::new(),
                        volumes: Vec::new(),
                    }])
                    .unwrap(),
                },
            },
            Message::Work {
                id: 2,
                request: DiskRequest::Probe {
                    published: false,
                    port: 3000,
                    path: Some("/health".to_owned()),
                },
            },
            Message::Worked {
                id: 1,
                outcome: DiskOutcome::Planned {
                    plan: WirePlan::Site { dir: None },
                },
            },
            Message::Worked {
                id: 1,
                outcome: DiskOutcome::Planned {
                    plan: WirePlan::Binary {
                        start,
                        health: None,
                    },
                },
            },
        ];
        for message in messages {
            send(&mut a, &message).await.unwrap();
            assert_eq!(receive(&mut b).await.unwrap(), message);
        }
    }

    #[tokio::test]
    async fn a_disk_request_with_an_unknown_operation_is_malformed() {
        let (mut a, mut b) = duplex(1024);
        write_frame(
            &mut a,
            br#"{"type":"work","id":1,"request":{"op":"format_disk"}}"#,
            limits(),
        )
        .await
        .unwrap();

        assert!(matches!(receive(&mut b).await, Err(LinkError::Malformed)));
    }

    #[test]
    fn only_the_firewall_and_hardening_stay_on_the_host() {
        assert!(may_relay(&HelperRequest::Ping));
        assert!(may_relay(&HelperRequest::Version));
        assert!(!may_relay(&HelperRequest::ConfirmFirewall));
    }

    #[tokio::test]
    async fn an_unknown_field_or_type_is_malformed() {
        for body in [
            &br#"{"type":"ping","seq":1,"extra":true}"#[..],
            br#"{"type":"explode"}"#,
            br"[1]",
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

    #[test]
    fn a_chunk_comes_out_of_hex_as_it_went_in() {
        let all: Vec<u8> = (0..=255).collect();
        assert_eq!(decode_chunk(&encode_chunk(&all)), Some(all));
        assert_eq!(encode_chunk(&[0, 15, 255]), "000fff");
        assert_eq!(decode_chunk(""), Some(Vec::new()));
    }

    #[test]
    fn hex_that_is_odd_upper_case_or_not_hex_is_refused() {
        assert_eq!(decode_chunk("abc"), None);
        assert_eq!(decode_chunk("AB"), None);
        assert_eq!(decode_chunk("zz"), None);
        assert_eq!(decode_chunk("0 "), None);
    }

    #[test]
    fn a_chunk_over_the_limit_is_refused_and_one_at_it_is_not() {
        assert!(decode_chunk(&encode_chunk(&vec![7; UPLOAD_CHUNK])).is_some());
        assert_eq!(
            decode_chunk(&encode_chunk(&vec![7; UPLOAD_CHUNK + 1])),
            None
        );
    }

    #[test]
    fn a_large_env_is_cut_into_parts_that_each_fit_a_frame() {
        let vars: Vec<SealedVar> = (0..256)
            .map(|index| SealedVar {
                name: format!("{}{index}", "N".repeat(120)),
                sealed: vec![255; if index < 16 { 65_600 } else { 40 }],
            })
            .collect();

        let parts = env_parts("edge-1", "shop", vars.clone());

        let mut joined: Vec<SealedVar> = Vec::new();
        for (index, request) in parts.iter().enumerate() {
            let text = serde_json::to_vec(&Message::Work {
                id: u64::MAX,
                request: request.clone(),
            })
            .unwrap();
            assert!(text.len() < FRAME_LIMIT, "{} bytes", text.len());
            let DiskRequest::StageEnv {
                vars, part, last, ..
            } = request
            else {
                panic!("not a StageEnv: {request:?}");
            };
            assert_eq!(usize::from(*part), index);
            assert_eq!(*last, index + 1 == parts.len());
            for var in vars {
                match joined.last_mut() {
                    Some(before) if before.name == var.name => {
                        before.sealed.extend_from_slice(&var.sealed);
                    }
                    _ => joined.push(var.clone()),
                }
            }
        }
        assert!(parts.len() > 1);
        assert_eq!(joined, vars);
    }

    #[test]
    fn an_empty_env_is_one_last_part_and_an_empty_value_is_kept() {
        let empty = env_parts("edge-1", "shop", Vec::new());
        assert!(
            matches!(empty.as_slice(), [DiskRequest::StageEnv { part: 0, last: true, vars, .. }] if vars.is_empty())
        );

        let vars = vec![SealedVar {
            name: "A".to_owned(),
            sealed: Vec::new(),
        }];
        let one = env_parts("edge-1", "shop", vars.clone());
        assert!(
            matches!(one.as_slice(), [DiskRequest::StageEnv { vars: sent, .. }] if *sent == vars)
        );
    }

    #[test]
    fn a_full_chunk_fits_a_frame() {
        let request = DiskRequest::UploadChunk {
            app: "a".repeat(63),
            deployment: "d".repeat(40),
            data: encode_chunk(&vec![255; UPLOAD_CHUNK]),
        };
        let text = serde_json::to_vec(&Message::Work {
            id: u64::MAX,
            request,
        })
        .unwrap();
        assert!(text.len() < FRAME_LIMIT, "{} bytes", text.len());
    }

    #[test]
    fn a_chunk_of_hex_decodes_only_when_it_is_whole_lowercase_hex() {
        assert_eq!(decode_chunk("00ff10"), Some(vec![0, 255, 16]));
        assert_eq!(decode_chunk(""), Some(Vec::new()));
        assert_eq!(decode_chunk("abc"), None, "odd length");
        assert_eq!(decode_chunk("AB"), None, "upper case");
        assert_eq!(decode_chunk("zz"), None, "not hex");
        assert_eq!(decode_chunk("0g"), None, "one digit not hex");
        let largest = "ab".repeat(UPLOAD_CHUNK);
        assert_eq!(
            decode_chunk(&largest).map(|bytes| bytes.len()),
            Some(UPLOAD_CHUNK)
        );
        let too_large = "ab".repeat(UPLOAD_CHUNK + 1);
        assert_eq!(decode_chunk(&too_large), None, "one byte over");
    }

    #[tokio::test]
    async fn a_hello_that_is_not_a_hello_is_refused_and_told_so() {
        let (mut main, mut worker) = duplex(4096);
        send(&mut worker, &Message::Ping { seq: 1 }).await.unwrap();

        let outcome = accept_hello(&mut main, 5).await;

        assert!(matches!(
            outcome,
            Err(LinkError::Refused(Refusal::ExpectedHello))
        ));
        assert_eq!(
            receive(&mut worker).await.unwrap(),
            Message::Refused {
                reason: Refusal::ExpectedHello
            }
        );
    }

    #[tokio::test]
    async fn a_hello_of_another_version_is_refused_and_told_the_supported_one() {
        let (mut main, mut worker) = duplex(4096);
        let hello = Message::Hello {
            version: PROTOCOL_VERSION + 1,
            agent: "0.1.0".to_owned(),
        };
        send(&mut worker, &hello).await.unwrap();

        let outcome = accept_hello(&mut main, 5).await;

        let supported = Refusal::UnsupportedVersion {
            supported: PROTOCOL_VERSION,
        };
        assert!(matches!(outcome, Err(LinkError::Refused(ref reason)) if *reason == supported));
        assert_eq!(
            receive(&mut worker).await.unwrap(),
            Message::Refused { reason: supported }
        );
    }

    #[tokio::test]
    async fn a_hello_is_welcomed_with_the_agent_reported() {
        let (mut main, mut worker) = duplex(4096);
        let hello = Message::Hello {
            version: PROTOCOL_VERSION,
            agent: "0.1.0".to_owned(),
        };
        send(&mut worker, &hello).await.unwrap();

        assert_eq!(accept_hello(&mut main, 5).await.unwrap(), "0.1.0");
        assert_eq!(
            receive(&mut worker).await.unwrap(),
            Message::Welcome {
                version: PROTOCOL_VERSION,
                unix_ms: 5
            }
        );
    }

    #[tokio::test]
    async fn a_worker_that_leaves_before_the_answer_ends_the_greeting_in_an_error() {
        let wrong_version = Message::Hello {
            version: PROTOCOL_VERSION + 1,
            agent: "x".to_owned(),
        };
        let right_version = Message::Hello {
            version: PROTOCOL_VERSION,
            agent: "x".to_owned(),
        };
        for first in [Message::Ping { seq: 1 }, wrong_version, right_version] {
            // The buffer holds the hello but the worker's end is gone before
            // main writes: the write fails.
            let (mut main, mut worker) = duplex(4096);
            send(&mut worker, &first).await.unwrap();
            drop(worker);
            let outcome = accept_hello(&mut main, 5).await;
            assert!(matches!(outcome, Err(LinkError::Ipc(_))), "{first:?}");
        }
    }

    #[tokio::test]
    async fn a_worker_that_says_nothing_ends_the_greeting() {
        let (mut main, worker) = duplex(64);
        drop(worker);

        assert!(matches!(
            accept_hello(&mut main, 5).await,
            Err(LinkError::Ipc(IpcError::Closed))
        ));
    }

    #[test]
    fn a_frame_error_becomes_a_channel_error() {
        assert!(matches!(
            LinkError::from(IpcError::Closed),
            LinkError::Ipc(IpcError::Closed)
        ));
    }

    #[tokio::test]
    async fn a_frame_that_is_not_a_message_is_malformed() {
        let (mut a, mut b) = duplex(1024);
        rakitra_ipc::write_frame(&mut a, br#"{"type":"nope"}"#, limits())
            .await
            .unwrap();

        assert!(matches!(receive(&mut b).await, Err(LinkError::Malformed)));
    }
}
