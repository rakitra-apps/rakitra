//! Receiving an uploaded artifact (step 3.5, ADR 0011): a `.tar.gz` sent
//! as the body of `POST /v1/apps/{id}/deployments`.
//!
//! The deployment is queued first, marked as still being received, so the
//! engine leaves it alone and recovery keeps what is written for it. The
//! helper then prepares the app (its user and directory), and the archive
//! is extracted, as it arrives, into `<app>/sources/.<id>.part`, checked
//! as hostile ([`extract_tar_gz`]). Once it is whole it is renamed to the
//! deployment's source and the mark goes: the engine builds it from there.
//! An upload that fails fails its deployment and leaves nothing behind.
//!
//! Every upload is bounded: in bytes sent ([`MAX_UPLOAD_BYTES`]) and
//! unpacked ([`SOURCE_LIMITS`]), in time ([`UPLOAD_TIMEOUT`], and
//! [`UPLOAD_IDLE`] between two chunks), and in how many run at once
//! ([`MAX_UPLOADS`]). The body is read on the runtime and handed to the
//! extraction, on the blocking pool, through a bounded channel.

use std::io::{self, Read};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, Bytes};
use hyper::body::Body as _;
use rakitra_api::MAX_UPLOAD_BYTES;
use rakitra_build::{ArchiveError, Extract, Symlinks, extract_tar_gz};
use rakitra_core::{AppName, DeploymentId};
use rakitra_db::{Deployment, DeploymentFailure};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};
use tokio::time::Instant;
use tracing::{info, warn};

use super::seat::Seat;
use super::{Deployer, Deploys, Tried, log_failure, on_disk};
use crate::server::deadline_in;

/// How many uploads may be received at once; more are refused.
pub(crate) const MAX_UPLOADS: usize = 2;

/// How long one upload may take in all.
pub(crate) const UPLOAD_TIMEOUT: Duration = Duration::from_mins(15);

/// How long an upload may send nothing.
pub(crate) const UPLOAD_IDLE: Duration = Duration::from_secs(60);

/// How long the request and its connection may last once an upload is
/// allowed: the upload, and time to record how it ended.
pub(crate) const UPLOAD_LEASE: Duration = UPLOAD_TIMEOUT.saturating_add(Duration::from_secs(30));

/// How many chunks of the body wait for the extraction at most.
const CHUNKS: usize = 8;

/// What an upload may unpack to: as much as a release may hold.
pub(crate) const SOURCE_LIMITS: Extract = Extract {
    // 2 GiB.
    max_bytes: 2_147_483_648,
    max_entries: 200_000,
    strip: 0,
    symlinks: Symlinks::Inside,
};

/// Why an upload did not become a deployment's source.
#[derive(Debug)]
pub(crate) enum UploadError {
    /// More than [`MAX_UPLOADS`] at once, or no engine to build it.
    Busy,
    /// The body is larger than [`MAX_UPLOAD_BYTES`], or unpacks to more
    /// than [`SOURCE_LIMITS`] allow.
    TooLarge,
    /// The archive does not unpack, or breaks a rule for archives.
    Invalid(ArchiveError),
    /// The worker that unpacked the archive refused it.
    Rejected(anyhow::Error),
    /// The client sent nothing for [`UPLOAD_IDLE`], or took longer than
    /// [`UPLOAD_TIMEOUT`].
    Stalled,
    /// The client went away before the body ended.
    Gone,
    /// The helper did not prepare the app.
    Unprepared(anyhow::Error),
    /// Writing the upload or recording it failed.
    Internal(anyhow::Error),
}

impl std::fmt::Display for UploadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Busy => "no upload can be received now",
            Self::TooLarge => "the upload is too large",
            Self::Invalid(_) | Self::Rejected(_) => "the archive is not valid",
            Self::Stalled => "the upload stalled or took too long",
            Self::Gone => "the client went away",
            Self::Unprepared(_) => "the app could not be prepared",
            Self::Internal(_) => "receiving the upload failed",
        })
    }
}

impl std::error::Error for UploadError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Invalid(error) => Some(error),
            Self::Rejected(error) | Self::Unprepared(error) | Self::Internal(error) => {
                Some(error.as_ref())
            }
            Self::Busy | Self::TooLarge | Self::Stalled | Self::Gone => None,
        }
    }
}

impl UploadError {
    /// How the deployment fails.
    pub(crate) fn failure(&self) -> DeploymentFailure {
        match self {
            Self::TooLarge | Self::Invalid(_) | Self::Rejected(_) => DeploymentFailure::BuildFailed,
            Self::Unprepared(_) => DeploymentFailure::HelperFailed,
            Self::Busy | Self::Stalled | Self::Gone | Self::Internal(_) => {
                DeploymentFailure::Interrupted
            }
        }
    }
}

impl From<ArchiveError> for UploadError {
    fn from(error: ArchiveError) -> Self {
        match error {
            ArchiveError::TooLarge { .. }
            | ArchiveError::TooManyEntries { .. }
            | ArchiveError::MetaTooLarge => Self::TooLarge,
            other => Self::Invalid(other),
        }
    }
}

/// The right to receive one upload, held until it ends.
#[derive(Debug)]
pub(crate) struct UploadSlot {
    engine: Arc<Deployer>,
    permit: OwnedSemaphorePermit,
}

impl Deploys {
    /// A slot for one upload.
    ///
    /// # Errors
    ///
    /// [`UploadError::Busy`] when [`MAX_UPLOADS`] are under way, or there
    /// is no engine to build what is uploaded.
    pub(crate) fn upload_slot(&self) -> Result<UploadSlot, UploadError> {
        let engine = self.engine.clone().ok_or(UploadError::Busy)?;
        let permit = Arc::clone(&self.uploads)
            .try_acquire_owned()
            .map_err(|_| UploadError::Busy)?;
        Ok(UploadSlot { engine, permit })
    }
}

impl UploadSlot {
    /// Receives `body` as the source of `deployment`, an upload just
    /// queued as still being received, and wakes the engine to build it.
    /// It runs in a task of its own: the request going away cannot leave
    /// it half done.
    ///
    /// # Errors
    ///
    /// [`UploadError`]: the deployment is failed then, and what was
    /// written of it removed.
    pub(crate) async fn receive(
        self,
        deployment: Deployment,
        body: Body,
    ) -> Result<(), UploadError> {
        let task = tokio::spawn(async move {
            let Self { engine, permit } = self;
            engine.receive_in(&deployment, body, permit).await
        });
        task.await
            .map_err(|error| UploadError::Internal(error.into()))?
    }
}

impl Deployer {
    /// Fails the uploads a previous run left being received. Before the
    /// API opens, so none of them is still under way.
    pub(crate) async fn fail_unreceived(&self) -> anyhow::Result<()> {
        for failed in self.database.fail_unreceived_uploads(&self.actor).await? {
            info!(deployment = %failed.id, "failed an upload cut short by a stop");
        }
        Ok(())
    }

    /// [`UploadSlot::receive`] in a slot of its own, for tests.
    #[cfg(test)]
    pub(super) async fn receive(
        &self,
        deployment: &Deployment,
        body: Body,
    ) -> Result<(), UploadError> {
        let slot = upload_slots()
            .try_acquire_owned()
            .map_err(|error| UploadError::Internal(error.into()))?;
        self.receive_in(deployment, body, slot).await
    }

    /// See [`UploadSlot::receive`]; `slot` is freed once the upload is
    /// received or cleaned away.
    pub(super) async fn receive_in(
        &self,
        deployment: &Deployment,
        body: Body,
        slot: OwnedSemaphorePermit,
    ) -> Result<(), UploadError> {
        let received = self.take_and_clean(deployment, body).await;
        // Recording a failure may take a while if the database is in
        // trouble: other uploads need not wait for it.
        drop(slot);
        if let Err(error) = &received {
            self.record_upload_failure(deployment.id, error.failure())
                .await;
        }
        received
    }

    /// Receives `body` as the source of `deployment`, and on failure
    /// removes what was written of it: the failure is not recorded yet.
    async fn take_and_clean(&self, deployment: &Deployment, body: Body) -> Result<(), UploadError> {
        let id = deployment.id;
        let name = match self.database.app(deployment.app_id).await {
            Ok(Some(app)) => Some(app.name),
            Ok(None) => None,
            Err(error) => {
                warn!(deployment = %id, %error, "reading the app of an upload failed");
                None
            }
        };
        let received = match &name {
            Some(name) => self.take_in(name, id, body).await,
            None => Err(UploadError::Internal(anyhow::anyhow!(
                "the app of the upload is not there"
            ))),
        };
        match &received {
            Ok(()) => {
                info!(deployment = %id, "an upload was received");
                self.wake.notify_one();
            }
            Err(error) => {
                warn!(deployment = %id, error = chain(error), "an upload failed");
                // What was extracted goes first: it may be what filled the
                // disk that recording the failure needs. A source in place
                // is never this failure's to remove: `take_in` removes its
                // own, and any other is not this upload's.
                if let Some(name) = name {
                    let removed = self.seat_named(&name).await.remove_partial(&name, id).await;
                    log_failure("removing what an upload left", removed);
                }
            }
        }
        received
    }

    /// Fails the upload `id` with `failure`, trying again a few times as a
    /// failed deployment is: until it is, it holds a place in its app's
    /// queue, up to the next start.
    async fn record_upload_failure(&self, id: DeploymentId, failure: DeploymentFailure) {
        match self
            .with_tries(id, || self.database.fail_upload(&self.actor, id, failure))
            .await
        {
            Tried::Done(_) => {}
            Tried::Refused(error) => warn!(%error, deployment = %id, "the upload cannot fail now"),
            Tried::GaveUp => {
                warn!(deployment = %id, "the upload stays queued until the next start fails it");
            }
        }
    }

    /// Prepares the app, extracts `body` beside its sources, and makes it
    /// the deployment's source.
    pub(super) async fn take_in(
        &self,
        name: &AppName,
        id: DeploymentId,
        body: Body,
    ) -> Result<(), UploadError> {
        let until = deadline_in(UPLOAD_TIMEOUT);
        let seat = self.seat_named(name).await;
        seat.prepare_app(name)
            .await
            .map_err(|error| UploadError::Unprepared(error.into()))?;
        if seat.is_home() {
            self.unpack_here(name, id, body, until).await?;
        } else {
            self.send_to_worker(&seat, name, id, body, until).await?;
        }
        if let Err(error) = self.database.upload_received(id).await {
            // The source is this upload's own: it was just renamed there.
            let removed = seat.remove_source(name, id).await;
            log_failure("removing an upload not recorded", removed);
            return Err(UploadError::Internal(error.into()));
        }
        Ok(())
    }

    /// Unpacks `body` into the source of `id` on this server.
    async fn unpack_here(
        &self,
        name: &AppName,
        id: DeploymentId,
        body: Body,
        until: Instant,
    ) -> Result<(), UploadError> {
        let app = name.clone();
        let partial = on_disk(&self.layout, move |layout| layout.begin_source(&app, id))
            .await
            .map_err(UploadError::Internal)?;
        let (sender, receiver) = mpsc::channel(CHUNKS);
        let extracting = tokio::task::spawn_blocking(move || {
            extract_tar_gz(Chunks::new(receiver), &partial, &SOURCE_LIMITS)
        });
        // Whatever the body did comes first: the extraction only saw what
        // got through.
        let pumped = pump(body, sender, until, MAX_UPLOAD_BYTES).await;
        let extracted = extracting
            .await
            .map_err(|error| UploadError::Internal(error.into()))?;
        pumped?;
        extracted?;
        let app = name.clone();
        on_disk(&self.layout, move |layout| layout.finish_source(&app, id))
            .await
            .map_err(UploadError::Internal)
    }

    /// Streams `body` to the worker `seat` is on, which unpacks it with the
    /// same limits (ADR 0033).
    async fn send_to_worker(
        &self,
        seat: &Seat<'_>,
        name: &AppName,
        id: DeploymentId,
        body: Body,
        until: Instant,
    ) -> Result<(), UploadError> {
        seat.begin_upload(name, id).await?;
        let (sender, mut receiver) = mpsc::channel::<Bytes>(CHUNKS);
        let forwarding = async {
            while let Some(piece) = receiver.recv().await {
                seat.send_upload(name, id, &piece).await?;
            }
            Ok::<(), UploadError>(())
        };
        // As at home, what the body did comes first.
        let (pumped, forwarded) =
            tokio::join!(pump(body, sender, until, MAX_UPLOAD_BYTES), forwarding);
        let sent = match pumped {
            Ok(()) => match forwarded {
                Ok(()) => seat.finish_upload(name, id).await,
                Err(error) => Err(error),
            },
            Err(error) => Err(error),
        };
        if sent.is_err() {
            // Best effort: the worker drops it by itself when it goes quiet.
            log_failure(
                "dropping an upload on a worker",
                seat.remove_partial(name, id).await,
            );
        }
        sent
    }
}

/// Hands the chunks of `body` to `sender` until the body ends, or the
/// extraction stops taking them, by `until` and with at most
/// [`UPLOAD_IDLE`] between two chunks. More than `max` bytes in all is
/// [`UploadError::TooLarge`].
pub(super) async fn pump(
    body: Body,
    sender: mpsc::Sender<Bytes>,
    until: Instant,
    max: u64,
) -> Result<(), UploadError> {
    let mut body = body;
    let mut sent: u64 = 0;
    loop {
        let wait = until.min(deadline_in(UPLOAD_IDLE));
        let next = std::future::poll_fn(|cx| Pin::new(&mut body).poll_frame(cx));
        let frame = match tokio::time::timeout_at(wait, next).await {
            Err(_) => return Err(UploadError::Stalled),
            Ok(None) => return Ok(()),
            Ok(Some(Err(_))) => return Err(UploadError::Gone),
            Ok(Some(Ok(frame))) => frame,
        };
        // Trailers carry nothing to extract.
        let Ok(chunk) = frame.into_data() else {
            continue;
        };
        sent = sent.saturating_add(u64::try_from(chunk.len()).unwrap_or(u64::MAX));
        if sent > max {
            return Err(UploadError::TooLarge);
        }
        match tokio::time::timeout_at(until, sender.send(chunk)).await {
            Err(_) => return Err(UploadError::Stalled),
            // The extraction ended: it says why, or the archive ended
            // before the body did.
            Ok(Err(_)) => return Ok(()),
            Ok(Ok(())) => {}
        }
    }
}

/// The chunks of a body, read on the blocking pool. It ends when the
/// sender is dropped.
pub(crate) struct Chunks {
    receiver: mpsc::Receiver<Bytes>,
    current: Bytes,
}

impl Chunks {
    pub(crate) fn new(receiver: mpsc::Receiver<Bytes>) -> Self {
        Self {
            receiver,
            current: Bytes::new(),
        }
    }
}

impl Read for Chunks {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while self.current.is_empty() {
            match self.receiver.blocking_recv() {
                Some(chunk) => self.current = chunk,
                None => return Ok(0),
            }
        }
        let read = buf.len().min(self.current.len());
        let chunk = self.current.split_to(read);
        // `read` is at most `buf.len()`.
        let (into, _) = buf.split_at_mut(read);
        into.copy_from_slice(&chunk);
        Ok(read)
    }
}

/// `error` and its causes, one after the other.
pub(super) fn chain(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut cause = error.source();
    while let Some(next) = cause {
        text.push_str(": ");
        text.push_str(&next.to_string());
        cause = next.source();
    }
    text
}

/// The semaphore that bounds uploads.
pub(crate) fn upload_slots() -> Arc<Semaphore> {
    Arc::new(Semaphore::new(MAX_UPLOADS))
}
