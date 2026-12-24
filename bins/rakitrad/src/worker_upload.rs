//! A source that arrives in pieces from main (step 7.5c-3, ADR 0033).
//!
//! Main streams the `.tar.gz` of an upload through the channel instead of
//! unpacking it itself, because the source has to be where the build is.
//! The worker unpacks it as it arrives, with the same limits an upload to
//! main has ([`SOURCE_LIMITS`], [`MAX_UPLOAD_BYTES`]), so a cut or a lie
//! from main cannot make the worker write more than an upload may. At most
//! [`MAX_UPLOADS`] are open; one that goes quiet for [`UPLOAD_IDLE`] is
//! dropped, with what it unpacked, when the next one begins.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use axum::body::Bytes;
use rakitra_api::MAX_UPLOAD_BYTES;
use rakitra_build::{ArchiveError, Extracted, extract_tar_gz};
use rakitra_core::{AppName, DeploymentId};
use rakitra_link::{DiskOutcome, decode_chunk};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tracing::warn;

use crate::deploy::layout::Layout;
use crate::deploy::upload::{Chunks, MAX_UPLOADS, SOURCE_LIMITS, UPLOAD_IDLE};

/// How many pieces wait for the unpacking at most.
const PIECES: usize = 8;

/// How long finishing the unpacking of what was received may take.
const FINISH: Duration = Duration::from_mins(5);

/// What the worker answers when the archive is what is wrong, so main can
/// tell it from a failure of the worker: the text after it is the reason.
pub(crate) const ARCHIVE_PREFIX: &str = "archive: ";

type Unpacking = JoinHandle<Result<Extracted, ArchiveError>>;

struct Open {
    app: AppName,
    deployment: DeploymentId,
    sender: mpsc::Sender<Bytes>,
    unpacking: Unpacking,
    received: u64,
    touched: Instant,
}

/// The uploads under way on this worker.
#[derive(Default)]
pub(crate) struct Uploads {
    open: Mutex<HashMap<String, Open>>,
}

fn key(app: &AppName, deployment: DeploymentId) -> String {
    format!("{app}/{deployment}")
}

fn failed(reason: impl Into<String>) -> DiskOutcome {
    DiskOutcome::Failed {
        reason: reason.into(),
    }
}

fn archive_failed(error: &ArchiveError) -> DiskOutcome {
    failed(format!("{ARCHIVE_PREFIX}{error}"))
}

async fn on_disk<T: Send + 'static>(
    layout: &Layout,
    work: impl FnOnce(&Layout) -> anyhow::Result<T> + Send + 'static,
) -> anyhow::Result<T> {
    let layout = layout.clone();
    tokio::task::spawn_blocking(move || work(&layout))
        .await
        .map_err(|_| anyhow::anyhow!("the work on the disk stopped"))?
}

async fn remove_partial(layout: &Layout, app: AppName, deployment: DeploymentId) {
    if let Err(error) = on_disk(layout, move |l| l.remove_partial(&app, deployment)).await {
        warn!(%error, %deployment, "removing what an upload left failed");
    }
}

impl Uploads {
    fn take(&self, key: &str) -> Option<Open> {
        self.open
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(key)
    }

    /// Opens the upload of `deployment`.
    pub(crate) async fn begin(
        &self,
        layout: &Layout,
        app: AppName,
        deployment: DeploymentId,
    ) -> DiskOutcome {
        let name = key(&app, deployment);
        let stale = {
            let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
            let quiet: Vec<String> = open
                .iter()
                .filter(|(_, upload)| upload.touched.elapsed() > UPLOAD_IDLE)
                .map(|(name, _)| name.clone())
                .collect();
            let stale: Vec<Open> = quiet.iter().filter_map(|name| open.remove(name)).collect();
            if open.contains_key(&name) {
                return failed("this upload is already under way");
            }
            if open.len() >= MAX_UPLOADS {
                return failed("the worker is receiving as many uploads as it may");
            }
            stale
        };
        for upload in stale {
            Self::drop_open(layout, upload).await;
        }
        let begun = app.clone();
        let partial = match on_disk(layout, move |l| l.begin_source(&begun, deployment)).await {
            Ok(partial) => partial,
            Err(error) => return failed(format!("{error:#}")),
        };
        let (sender, receiver) = mpsc::channel(PIECES);
        let unpacking = tokio::task::spawn_blocking(move || {
            extract_tar_gz(Chunks::new(receiver), &partial, &SOURCE_LIMITS)
        });
        self.open
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(
                name,
                Open {
                    app,
                    deployment,
                    sender,
                    unpacking,
                    received: 0,
                    touched: Instant::now(),
                },
            );
        DiskOutcome::Done
    }

    /// Hands the next piece to the unpacking.
    pub(crate) async fn chunk(
        &self,
        layout: &Layout,
        app: &AppName,
        deployment: DeploymentId,
        data: &str,
    ) -> DiskOutcome {
        let Some(bytes) = decode_chunk(data) else {
            self.cancel(layout, app, deployment).await;
            return failed("a piece of the upload is not valid");
        };
        let name = key(app, deployment);
        let sender = {
            let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(upload) = open.get_mut(&name) else {
                return failed("no such upload is under way");
            };
            let len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
            upload.received = upload.received.saturating_add(len);
            upload.touched = Instant::now();
            if upload.received > MAX_UPLOAD_BYTES {
                None
            } else {
                Some(upload.sender.clone())
            }
        };
        let Some(sender) = sender else {
            self.cancel(layout, app, deployment).await;
            return archive_failed(&ArchiveError::TooLarge {
                limit: MAX_UPLOAD_BYTES,
            });
        };
        match tokio::time::timeout(UPLOAD_IDLE, sender.send(Bytes::from(bytes))).await {
            Ok(Ok(())) => DiskOutcome::Done,
            Err(_) => {
                self.cancel(layout, app, deployment).await;
                failed("the unpacking stalled")
            }
            // The unpacking ended before the archive did: it says why.
            Ok(Err(_)) => match self.take(&name) {
                Some(upload) => self.ended(layout, upload).await,
                None => failed("no such upload is under way"),
            },
        }
    }

    /// The unpacking of `upload` ended with its sender still open.
    async fn ended(&self, layout: &Layout, upload: Open) -> DiskOutcome {
        let Open {
            app,
            deployment,
            unpacking,
            ..
        } = upload;
        let outcome = match unpacking.await {
            Ok(Err(error)) => archive_failed(&error),
            _ => failed("the unpacking ended before the archive did"),
        };
        remove_partial(layout, app, deployment).await;
        outcome
    }

    /// The archive ended: finishes the unpacking and makes it the source.
    pub(crate) async fn finish(
        &self,
        layout: &Layout,
        app: &AppName,
        deployment: DeploymentId,
    ) -> DiskOutcome {
        let Some(upload) = self.take(&key(app, deployment)) else {
            return failed("no such upload is under way");
        };
        let Open {
            sender, unpacking, ..
        } = upload;
        drop(sender);
        let unpacked = tokio::time::timeout(FINISH, unpacking).await;
        let error = match unpacked {
            Ok(Ok(Ok(_))) => {
                let app = app.clone();
                return match on_disk(layout, move |l| l.finish_source(&app, deployment)).await {
                    Ok(()) => DiskOutcome::Done,
                    Err(error) => failed(format!("{error:#}")),
                };
            }
            Ok(Ok(Err(error))) => archive_failed(&error),
            Ok(Err(_)) => failed("the unpacking stopped"),
            Err(_) => failed("the unpacking took too long"),
        };
        let app = app.clone();
        remove_partial(layout, app, deployment).await;
        error
    }

    /// Drops the upload and what it unpacked; nothing to drop is done too.
    pub(crate) async fn cancel(
        &self,
        layout: &Layout,
        app: &AppName,
        deployment: DeploymentId,
    ) -> DiskOutcome {
        if let Some(upload) = self.take(&key(app, deployment)) {
            Self::drop_open(layout, upload).await;
        } else {
            let app = app.clone();
            return match on_disk(layout, move |l| l.remove_partial(&app, deployment)).await {
                Ok(()) => DiskOutcome::Done,
                Err(error) => failed(format!("{error:#}")),
            };
        }
        DiskOutcome::Done
    }

    async fn drop_open(layout: &Layout, upload: Open) {
        let Open {
            app,
            deployment,
            sender,
            unpacking,
            ..
        } = upload;
        // Without its sender the unpacking sees the end of the archive and
        // stops; what it left goes next.
        drop(sender);
        drop(tokio::time::timeout(FINISH, unpacking).await);
        remove_partial(layout, app, deployment).await;
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::path::Path;

    use rakitra_link::{UPLOAD_CHUNK, encode_chunk};

    use super::*;
    use crate::deploy::tests::upload::app_go;

    fn layout_in(root: &Path) -> Layout {
        // The helper makes an app's directory when the app is created, so
        // an upload always finds it.
        std::fs::create_dir_all(root.join("apps").join("web")).unwrap();
        Layout {
            apps: root.join("apps"),
            units: root.join("units"),
            env_staging: root.join("env-staging"),
            toolchains: root.join("toolchains"),
            build_cache: root.join("cache"),
        }
    }

    fn web() -> AppName {
        "web".parse().unwrap()
    }

    fn deployment() -> DeploymentId {
        DeploymentId::generate()
    }

    async fn send(
        uploads: &Uploads,
        layout: &Layout,
        id: DeploymentId,
        bytes: &[u8],
    ) -> DiskOutcome {
        let mut last = DiskOutcome::Done;
        for piece in bytes.chunks(UPLOAD_CHUNK) {
            last = uploads
                .chunk(layout, &web(), id, &encode_chunk(piece))
                .await;
            if last != DiskOutcome::Done {
                break;
            }
        }
        last
    }

    #[tokio::test]
    async fn an_archive_in_pieces_becomes_the_source() {
        rakitra_testkit::log::init();
        let dir = tempfile::tempdir().unwrap();
        let layout = layout_in(dir.path());
        let uploads = Uploads::default();
        let id = deployment();
        let archive = app_go();

        assert_eq!(uploads.begin(&layout, web(), id).await, DiskOutcome::Done);
        // One byte at a time is the hardest way to cut it.
        for byte in archive.chunks(1) {
            let sent = uploads
                .chunk(&layout, &web(), id, &encode_chunk(byte))
                .await;
            assert_eq!(sent, DiskOutcome::Done);
        }
        assert_eq!(uploads.finish(&layout, &web(), id).await, DiskOutcome::Done);

        assert!(layout.has_source(&web(), id).unwrap());
        assert!(
            layout.partial_sources(&web()).unwrap().is_empty(),
            "{:?}",
            layout.partial_sources(&web()).unwrap()
        );
    }

    #[tokio::test]
    async fn a_piece_for_an_upload_never_begun_is_refused() {
        rakitra_testkit::log::init();
        let dir = tempfile::tempdir().unwrap();
        let layout = layout_in(dir.path());
        let uploads = Uploads::default();
        let outcome = uploads
            .chunk(&layout, &web(), deployment(), &encode_chunk(b"x"))
            .await;
        assert!(matches!(outcome, DiskOutcome::Failed { .. }), "{outcome:?}");
        let outcome = uploads.finish(&layout, &web(), deployment()).await;
        assert!(matches!(outcome, DiskOutcome::Failed { .. }), "{outcome:?}");
    }

    #[tokio::test]
    async fn text_that_is_not_hex_drops_the_upload() {
        rakitra_testkit::log::init();
        let dir = tempfile::tempdir().unwrap();
        let layout = layout_in(dir.path());
        let uploads = Uploads::default();
        let id = deployment();
        uploads.begin(&layout, web(), id).await;

        let outcome = uploads.chunk(&layout, &web(), id, "not hex").await;

        assert!(matches!(outcome, DiskOutcome::Failed { .. }), "{outcome:?}");
        assert!(
            layout.partial_sources(&web()).unwrap().is_empty(),
            "{:?}",
            layout.partial_sources(&web()).unwrap()
        );
        assert!(!layout.has_source(&web(), id).unwrap());
    }

    #[tokio::test]
    async fn an_archive_that_is_not_one_fails_as_the_archive_and_leaves_nothing() {
        rakitra_testkit::log::init();
        let dir = tempfile::tempdir().unwrap();
        let layout = layout_in(dir.path());
        let uploads = Uploads::default();
        let id = deployment();
        uploads.begin(&layout, web(), id).await;
        send(&uploads, &layout, id, b"this is not a gzip stream at all").await;

        let outcome = uploads.finish(&layout, &web(), id).await;

        let DiskOutcome::Failed { reason } = outcome else {
            panic!("{outcome:?}");
        };
        assert!(reason.starts_with(ARCHIVE_PREFIX), "{reason}");
        assert!(!layout.has_source(&web(), id).unwrap());
        assert!(
            layout.partial_sources(&web()).unwrap().is_empty(),
            "{:?}",
            layout.partial_sources(&web()).unwrap()
        );
    }

    #[tokio::test]
    async fn an_abort_removes_what_was_unpacked_and_is_done_twice() {
        rakitra_testkit::log::init();
        let dir = tempfile::tempdir().unwrap();
        let layout = layout_in(dir.path());
        let uploads = Uploads::default();
        let id = deployment();
        uploads.begin(&layout, web(), id).await;
        let archive = app_go();
        send(&uploads, &layout, id, &archive[..archive.len() / 2]).await;

        assert_eq!(uploads.cancel(&layout, &web(), id).await, DiskOutcome::Done);
        assert_eq!(uploads.cancel(&layout, &web(), id).await, DiskOutcome::Done);

        assert!(
            layout.partial_sources(&web()).unwrap().is_empty(),
            "{:?}",
            layout.partial_sources(&web()).unwrap()
        );
        assert!(!layout.has_source(&web(), id).unwrap());
    }

    #[tokio::test]
    async fn no_more_than_the_allowed_uploads_are_open_and_none_twice() {
        rakitra_testkit::log::init();
        let dir = tempfile::tempdir().unwrap();
        let layout = layout_in(dir.path());
        let uploads = Uploads::default();
        let first = deployment();
        assert_eq!(
            uploads.begin(&layout, web(), first).await,
            DiskOutcome::Done
        );
        let again = uploads.begin(&layout, web(), first).await;
        assert!(matches!(again, DiskOutcome::Failed { .. }), "{again:?}");
        for _ in 1..MAX_UPLOADS {
            let id = deployment();
            assert_eq!(uploads.begin(&layout, web(), id).await, DiskOutcome::Done);
        }
        let over = uploads.begin(&layout, web(), deployment()).await;
        assert!(matches!(over, DiskOutcome::Failed { .. }), "{over:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn an_upload_that_went_quiet_is_dropped_when_the_next_begins() {
        rakitra_testkit::log::init();
        let dir = tempfile::tempdir().unwrap();
        let layout = layout_in(dir.path());
        let uploads = Uploads::default();
        let quiet = deployment();
        uploads.begin(&layout, web(), quiet).await;
        for _ in 1..MAX_UPLOADS {
            uploads.begin(&layout, web(), deployment()).await;
        }
        tokio::time::advance(UPLOAD_IDLE + Duration::from_secs(1)).await;

        let next = deployment();
        assert_eq!(uploads.begin(&layout, web(), next).await, DiskOutcome::Done);
        let gone = uploads
            .chunk(&layout, &web(), quiet, &encode_chunk(b"x"))
            .await;
        assert!(matches!(gone, DiskOutcome::Failed { .. }), "{gone:?}");
    }

    #[tokio::test]
    async fn an_upload_for_an_app_without_a_directory_does_not_begin() {
        rakitra_testkit::log::init();
        let dir = tempfile::tempdir().unwrap();
        let layout = layout_in(dir.path());
        std::fs::remove_dir_all(dir.path().join("apps")).unwrap();
        let uploads = Uploads::default();

        let outcome = uploads.begin(&layout, web(), deployment()).await;

        assert!(matches!(outcome, DiskOutcome::Failed { .. }), "{outcome:?}");
    }

    #[tokio::test]
    async fn an_upload_that_grows_past_the_limit_is_dropped_with_what_it_unpacked() {
        rakitra_testkit::log::init();
        let dir = tempfile::tempdir().unwrap();
        let layout = layout_in(dir.path());
        let uploads = Uploads::default();
        let id = deployment();
        uploads.begin(&layout, web(), id).await;
        uploads
            .open
            .lock()
            .unwrap()
            .get_mut(&key(&web(), id))
            .unwrap()
            .received = MAX_UPLOAD_BYTES;

        let outcome = uploads
            .chunk(&layout, &web(), id, &encode_chunk(b"one byte too many"))
            .await;

        let DiskOutcome::Failed { reason } = outcome else {
            panic!("{outcome:?}");
        };
        assert!(reason.starts_with(ARCHIVE_PREFIX), "{reason}");
        assert!(uploads.open.lock().unwrap().is_empty());
        assert_eq!(
            layout.partial_sources(&web()).unwrap(),
            Vec::<rakitra_core::DeploymentId>::new()
        );
    }

    #[tokio::test]
    async fn an_upload_that_reaches_the_limit_exactly_goes_on() {
        rakitra_testkit::log::init();
        let dir = tempfile::tempdir().unwrap();
        let layout = layout_in(dir.path());
        let uploads = Uploads::default();
        let id = deployment();
        uploads.begin(&layout, web(), id).await;
        uploads
            .open
            .lock()
            .unwrap()
            .get_mut(&key(&web(), id))
            .unwrap()
            .received = MAX_UPLOAD_BYTES - 1;

        let outcome = uploads
            .chunk(&layout, &web(), id, &encode_chunk(b"x"))
            .await;

        assert_eq!(outcome, DiskOutcome::Done);
        assert_eq!(uploads.open.lock().unwrap().len(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn an_upload_is_not_quiet_until_the_idle_time_has_passed() {
        rakitra_testkit::log::init();
        let dir = tempfile::tempdir().unwrap();
        let layout = layout_in(dir.path());
        let uploads = Uploads::default();
        let first = deployment();
        uploads.begin(&layout, web(), first).await;
        for _ in 1..MAX_UPLOADS {
            uploads.begin(&layout, web(), deployment()).await;
        }
        tokio::time::advance(UPLOAD_IDLE).await;

        let refused = uploads.begin(&layout, web(), deployment()).await;

        assert!(matches!(refused, DiskOutcome::Failed { .. }), "{refused:?}");
        assert_eq!(uploads.open.lock().unwrap().len(), MAX_UPLOADS);
    }

    #[tokio::test]
    async fn an_unpacking_that_ends_early_says_why_on_the_next_piece() {
        rakitra_testkit::log::init();
        let dir = tempfile::tempdir().unwrap();
        let layout = layout_in(dir.path());
        let uploads = Uploads::default();
        let id = deployment();
        uploads.begin(&layout, web(), id).await;

        // Not a gzip stream: the unpacking gives up at the first piece,
        // and a later piece finds it gone.
        let mut outcome = DiskOutcome::Done;
        for _ in 0..200 {
            outcome = uploads
                .chunk(&layout, &web(), id, &encode_chunk(&[0x42; 512]))
                .await;
            if outcome != DiskOutcome::Done {
                break;
            }
            tokio::task::yield_now().await;
        }

        let DiskOutcome::Failed { reason } = outcome else {
            panic!("{outcome:?}");
        };
        assert!(reason.starts_with(ARCHIVE_PREFIX), "{reason}");
        assert!(uploads.open.lock().unwrap().is_empty());
        assert_eq!(
            layout.partial_sources(&web()).unwrap(),
            Vec::<rakitra_core::DeploymentId>::new()
        );
    }

    #[tokio::test]
    async fn a_directory_that_cannot_be_read_does_not_fail_the_drop() {
        use std::os::unix::fs::PermissionsExt as _;
        rakitra_testkit::log::init();
        let dir = tempfile::tempdir().unwrap();
        let layout = layout_in(dir.path());
        let uploads = Uploads::default();
        let id = deployment();
        uploads.begin(&layout, web(), id).await;
        let apps = dir.path().join("apps").join("web");
        std::fs::set_permissions(&apps, std::fs::Permissions::from_mode(0o000)).unwrap();

        // The upload is dropped, what it left cannot be removed: the log
        // says so and the call still ends.
        let dropped = uploads.cancel(&layout, &web(), id).await;
        // Nothing is under way, and the directory still cannot be used.
        let unknown = uploads.cancel(&layout, &web(), deployment()).await;

        std::fs::set_permissions(&apps, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(dropped, DiskOutcome::Done);
        assert!(matches!(unknown, DiskOutcome::Failed { .. }), "{unknown:?}");
    }
}
