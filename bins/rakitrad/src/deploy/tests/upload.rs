//! Receiving uploads: what is whole becomes the source and waits for the
//! engine; anything else fails the deployment and leaves nothing behind.

use std::collections::VecDeque;
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};

use axum::body::{Body, Bytes};
use hyper::body::Frame;
use rakitra_db::DeploymentFailure;
use tokio::sync::{Semaphore, mpsc};
use tokio::time::Instant;

use super::super::upload::{
    Chunks, MAX_UPLOADS, SOURCE_LIMITS, UPLOAD_IDLE, UPLOAD_LEASE, UPLOAD_TIMEOUT, UploadError,
    chain, pump,
};
use super::*;

/// What a tar entry is.
enum Entry<'a> {
    File(&'a [u8], u32),
    Dir,
    Symlink(&'a str),
    HardLink(&'a str),
}

/// A `.tar` holding `entries`, written by hand: the tests need no archive
/// crate.
fn tar(entries: &[(&str, Entry<'_>)]) -> Vec<u8> {
    let mut out = Vec::new();
    for (path, entry) in entries {
        let mut header = [0_u8; 512];
        header[..path.len()].copy_from_slice(path.as_bytes());
        let (mode, size, kind, link) = match entry {
            Entry::File(bytes, mode) => (*mode, bytes.len(), b'0', ""),
            Entry::Dir => (0o755, 0, b'5', ""),
            Entry::Symlink(target) => (0o777, 0, b'2', *target),
            Entry::HardLink(target) => (0o644, 0, b'1', *target),
        };
        header[100..108].copy_from_slice(format!("{mode:07o}\0").as_bytes());
        header[108..116].copy_from_slice(b"0000000\0");
        header[116..124].copy_from_slice(b"0000000\0");
        header[124..136].copy_from_slice(format!("{size:011o}\0").as_bytes());
        header[136..148].copy_from_slice(b"00000000000\0");
        header[148..156].copy_from_slice(b"        ");
        header[156] = kind;
        header[157..]
            .iter_mut()
            .zip(link.bytes())
            .for_each(|(at, byte)| *at = byte);
        header[257..263].copy_from_slice(b"ustar\0");
        header[263..265].copy_from_slice(b"00");
        let sum: u32 = header.iter().map(|&byte| u32::from(byte)).sum();
        header[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        out.extend_from_slice(&header);
        if let Entry::File(bytes, _) = entry {
            out.extend_from_slice(bytes);
            out.resize(out.len().next_multiple_of(512), 0);
        }
    }
    out.extend_from_slice(&[0; 1024]);
    out
}

/// `data` gzipped with stored (uncompressed) deflate blocks.
fn gzip(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 0xff];
    let mut blocks = data.chunks(65_535).peekable();
    if blocks.peek().is_none() {
        out.extend_from_slice(&[1, 0, 0, 0xff, 0xff]);
    }
    while let Some(block) = blocks.next() {
        out.push(u8::from(blocks.peek().is_none()));
        let len = u16::try_from(block.len()).unwrap();
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(!len).to_le_bytes());
        out.extend_from_slice(block);
    }
    out.extend_from_slice(&crc32(data).to_le_bytes());
    out.extend_from_slice(&u32::try_from(data.len()).unwrap().to_le_bytes());
    out
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0_u32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0xedb8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

fn targz(entries: &[(&str, Entry<'_>)]) -> Vec<u8> {
    gzip(&tar(entries))
}

/// A body of scripted frames; once they run out it ends, or, when
/// `hang`, never sends another.
struct Frames {
    frames: VecDeque<Result<Frame<Bytes>, io::Error>>,
    hang: bool,
}

impl hyper::body::Body for Frames {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, io::Error>>> {
        match self.frames.pop_front() {
            Some(frame) => Poll::Ready(Some(frame)),
            None if self.hang => Poll::Pending,
            None => Poll::Ready(None),
        }
    }
}

fn body(frames: Vec<Result<Frame<Bytes>, io::Error>>, hang: bool) -> Body {
    Body::new(Frames {
        frames: frames.into(),
        hang,
    })
}

/// `bytes` in chunks of `size`, then a trailer.
fn chunked(bytes: &[u8], size: usize) -> Body {
    let mut frames: Vec<_> = bytes
        .chunks(size)
        .map(|chunk| Ok(Frame::data(Bytes::copy_from_slice(chunk))))
        .collect();
    frames.push(Ok(Frame::trailers(axum::http::HeaderMap::new())));
    body(frames, false)
}

/// A small Go app as an upload would carry it.
pub(crate) fn app_go() -> Vec<u8> {
    targz(&[
        ("app", Entry::Dir),
        ("app/go.mod", Entry::File(b"module web\n", 0o644)),
        ("app/run", Entry::File(b"#!/bin/sh\n", 0o755)),
        ("app/link", Entry::Symlink("go.mod")),
    ])
}

impl Fixture {
    async fn queued_upload(&self) -> Deployment {
        self.db().queue_upload(&owner(), self.app.id).await.unwrap()
    }

    fn sources(&self) -> Vec<String> {
        let dir = self.dir.path().join("apps/web/sources");
        let mut names: Vec<_> = fs::read_dir(dir).map_or_else(
            |_| Vec::new(),
            |entries| {
                entries
                    .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                    .collect()
            },
        );
        names.sort();
        names
    }
}

#[tokio::test]
async fn a_whole_upload_becomes_the_source_and_waits_for_the_engine() {
    let f = fixture().await;
    let deployment = f.queued_upload().await;
    // Still being received: the engine does not take it.
    assert_eq!(f.db().take_queued_deployment(f.app.id).await.unwrap(), None);

    f.deployer
        .receive(&deployment, chunked(&app_go(), 7))
        .await
        .unwrap();

    let source = f
        .dir
        .path()
        .join("apps/web/sources")
        .join(deployment.id.to_string());
    assert_eq!(
        fs::read(source.join("app/go.mod")).unwrap(),
        b"module web\n"
    );
    let mode = fs::metadata(source.join("app/run"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o111, 0o111);
    assert_eq!(
        fs::read_link(source.join("app/link")).unwrap(),
        Path::new("go.mod")
    );
    assert_eq!(f.sources(), [deployment.id.to_string()]);
    assert_eq!(f.driver().calls(), ["prepare web"]);
    assert_eq!(f.stored(&deployment).await.state, DeploymentState::Queued);
    let taken = f.db().take_queued_deployment(f.app.id).await.unwrap();
    assert_eq!(taken.map(|taken| taken.id), Some(deployment.id));
    // The engine was woken for it.
    tokio::time::timeout(Duration::from_secs(5), f.deployer.wake.notified())
        .await
        .unwrap();
}

#[tokio::test]
async fn a_body_that_is_one_chunk_or_empty_of_trailers_is_received_too() {
    let f = fixture().await;
    let deployment = f.queued_upload().await;
    f.deployer
        .receive(&deployment, Body::from(app_go()))
        .await
        .unwrap();
    assert_eq!(f.sources(), [deployment.id.to_string()]);
}

/// Uploads that break a rule for archives, each with what it must leave
/// out of everything outside its directory.
#[tokio::test]
async fn hostile_archives_fail_the_deployment_and_leave_nothing() {
    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("traversal", targz(&[("../evil", Entry::File(b"x", 0o644))])),
        (
            "absolute",
            targz(&[("/tmp/evil", Entry::File(b"x", 0o644))]),
        ),
        (
            "deep traversal",
            targz(&[("a/../../evil", Entry::File(b"x", 0o644))]),
        ),
        ("symlink out", targz(&[("out", Entry::Symlink("../../.."))])),
        (
            "absolute symlink",
            targz(&[("etc", Entry::Symlink("/etc"))]),
        ),
        (
            "through a symlink",
            targz(&[
                ("dir", Entry::Symlink(".")),
                ("dir/x", Entry::File(b"x", 0o644)),
            ]),
        ),
        (
            "hard link",
            targz(&[("passwd", Entry::HardLink("/etc/passwd"))]),
        ),
        (
            "duplicate",
            targz(&[("a", Entry::File(b"x", 0o644)), ("a", Entry::Dir)]),
        ),
        ("not gzip", b"PK\x03\x04 a zip is no tar.gz".to_vec()),
        ("truncated", app_go()[..40].to_vec()),
        (
            "a second archive after the first",
            [app_go(), targz(&[("evil", Entry::File(b"x", 0o644))])].concat(),
        ),
        (
            "data after the end",
            gzip(&[tar(&[("a", Entry::File(b"x", 0o644))]), b"hidden".to_vec()].concat()),
        ),
        ("empty", Vec::new()),
        ("no end marker", {
            let whole = tar(&[("a", Entry::File(b"x", 0o644))]);
            gzip(&whole[..whole.len() - 1024])
        }),
    ];
    for (case, archive) in cases {
        let f = fixture().await;
        let deployment = f.queued_upload().await;

        let refused = f.deployer.receive(&deployment, Body::from(archive)).await;

        assert!(
            matches!(refused, Err(UploadError::Invalid(_))),
            "{case}: {refused:?}"
        );
        let stored = f.stored(&deployment).await;
        assert_eq!(stored.state, DeploymentState::Failed, "{case}");
        assert_eq!(
            stored.failure,
            Some(DeploymentFailure::BuildFailed),
            "{case}"
        );
        assert_eq!(f.sources(), Vec::<String>::new(), "{case}");
        assert!(!f.dir.path().join("apps/evil").exists(), "{case}");
        assert!(!f.dir.path().join("evil").exists(), "{case}");
        // The app can be deleted again.
        assert_eq!(f.db().take_queued_deployment(f.app.id).await.unwrap(), None);
    }
}

#[tokio::test]
async fn an_empty_archive_is_an_empty_source() {
    let f = fixture().await;
    let deployment = f.queued_upload().await;
    f.deployer
        .receive(&deployment, Body::from(targz(&[])))
        .await
        .unwrap();
    assert_eq!(f.sources(), [deployment.id.to_string()]);
}

#[tokio::test]
async fn a_client_that_goes_away_interrupts_the_deployment() {
    let f = fixture().await;
    let deployment = f.queued_upload().await;
    let archive = app_go();
    let cut = body(
        vec![
            Ok(Frame::data(Bytes::copy_from_slice(&archive[..100]))),
            Err(io::Error::from(io::ErrorKind::ConnectionReset)),
        ],
        false,
    );

    let refused = f.deployer.receive(&deployment, cut).await;

    assert!(matches!(refused, Err(UploadError::Gone)), "{refused:?}");
    let stored = f.stored(&deployment).await;
    assert_eq!(stored.failure, Some(DeploymentFailure::Interrupted));
    assert_eq!(f.sources(), Vec::<String>::new());
}

#[tokio::test]
async fn an_app_the_helper_cannot_prepare_fails_before_reading() {
    let f = fixture().await;
    f.driver().failing.lock().unwrap().push("prepare");
    let deployment = f.queued_upload().await;

    let refused = f.deployer.receive(&deployment, Body::from(app_go())).await;

    assert!(
        matches!(refused, Err(UploadError::Unprepared(_))),
        "{refused:?}"
    );
    let stored = f.stored(&deployment).await;
    assert_eq!(stored.failure, Some(DeploymentFailure::HelperFailed));
    assert!(!f.dir.path().join("apps/web/sources").exists());
}

#[tokio::test]
async fn an_app_directory_the_helper_did_not_make_is_an_internal_failure() {
    let f = fixture().await;
    fs::remove_dir_all(f.dir.path().join("apps/web")).unwrap();
    let deployment = f.queued_upload().await;

    let refused = f.deployer.receive(&deployment, Body::from(app_go())).await;

    assert!(
        matches!(refused, Err(UploadError::Internal(_))),
        "{refused:?}"
    );
    assert_eq!(
        f.stored(&deployment).await.failure,
        Some(DeploymentFailure::Interrupted)
    );
}

#[tokio::test]
async fn an_upload_no_longer_being_received_is_not_made_a_source() {
    let f = fixture().await;
    let deployment = f.queued_upload().await;
    // Failed behind the receiver's back: recording it fails, and what was
    // written goes.
    f.db()
        .fail_upload(&owner(), deployment.id, DeploymentFailure::Interrupted)
        .await
        .unwrap();

    let refused = f.deployer.receive(&deployment, Body::from(app_go())).await;

    assert!(
        matches!(refused, Err(UploadError::Internal(_))),
        "{refused:?}"
    );
    assert_eq!(f.sources(), Vec::<String>::new());
}

#[tokio::test]
async fn a_source_already_in_place_is_never_removed_by_a_failed_upload() {
    let f = fixture().await;
    let deployment = f.queued_upload().await;
    let source = f
        .dir
        .path()
        .join("apps/web/sources")
        .join(deployment.id.to_string());
    fs::create_dir_all(&source).unwrap();
    fs::write(source.join("kept"), "x").unwrap();

    let refused = f.deployer.receive(&deployment, Body::from(app_go())).await;

    assert!(
        matches!(refused, Err(UploadError::Internal(_))),
        "{refused:?}"
    );
    assert_eq!(
        f.stored(&deployment).await.failure,
        Some(DeploymentFailure::Interrupted)
    );
    assert_eq!(f.sources(), [deployment.id.to_string()]);
    assert!(source.join("kept").is_file());
    assert!(!source.join("app").exists());
}

#[tokio::test]
async fn recording_a_failed_upload_is_tried_again_then_left_to_the_next_start() {
    let log = rakitra_testkit::log::capture();
    let f = fixture().await;
    let deployment = f.queued_upload().await;
    f.db().clone().close().await.unwrap();
    let slots = Arc::new(Semaphore::new(1));
    let slot = Arc::clone(&slots).try_acquire_owned().unwrap();

    // Another upload may take the slot while the failure is recorded.
    let (refused, tries_when_freed) = tokio::join!(
        f.deployer
            .receive_in(&deployment, Body::from(app_go()), slot),
        async {
            let _slot = slots.acquire().await.unwrap();
            log.text()
                .matches("recording the deployment's outcome failed")
                .count()
        },
    );

    assert!(
        matches!(refused, Err(UploadError::Internal(_))),
        "{refused:?}"
    );
    assert!(tries_when_freed < 5, "{tries_when_freed}");
    let text = log.text();
    assert_eq!(
        text.matches("recording the deployment's outcome failed")
            .count(),
        5,
        "{text}"
    );
    assert!(
        text.contains("the upload stays queued until the next start fails it"),
        "{text}"
    );
    assert_eq!(f.sources(), Vec::<String>::new());
}

#[tokio::test]
async fn the_deployment_of_an_app_that_is_gone_is_an_internal_failure() {
    let f = fixture().await;
    let mut deployment = f.queued_upload().await;
    deployment.app_id = AppId::generate();

    let refused = f.deployer.receive(&deployment, Body::from(app_go())).await;

    assert!(
        matches!(refused, Err(UploadError::Internal(_))),
        "{refused:?}"
    );
    assert_eq!(f.driver().calls(), Vec::<String>::new());
}

#[tokio::test]
async fn uploads_left_from_a_stop_are_failed_and_their_files_removed() {
    let f = fixture().await;
    let left = f.queued_upload().await;
    let ready = f.queued_upload().await;
    f.db().upload_received(ready.id).await.unwrap();
    let web: AppName = "web".parse().unwrap();
    f.deployer.layout.begin_source(&web, left.id).unwrap();
    f.deployer.layout.begin_source(&web, ready.id).unwrap();
    f.deployer.layout.finish_source(&web, ready.id).unwrap();
    let stray = DeploymentId::generate();
    f.deployer.layout.begin_source(&web, stray).unwrap();

    f.deployer.fail_unreceived().await.unwrap();
    assert_eq!(
        f.stored(&left).await.failure,
        Some(DeploymentFailure::Interrupted)
    );
    assert_eq!(f.stored(&ready).await.state, DeploymentState::Queued);
    f.deployer.recover_sources(&web, f.app.id).await;

    assert_eq!(f.sources(), [ready.id.to_string()]);
}

#[tokio::test]
async fn an_upload_under_way_keeps_its_files_through_recovery() {
    let f = fixture().await;
    let under_way = f.queued_upload().await;
    let web: AppName = "web".parse().unwrap();
    f.deployer.layout.begin_source(&web, under_way.id).unwrap();

    f.deployer.recover_sources(&web, f.app.id).await;

    assert_eq!(f.sources(), [format!(".{}.part", under_way.id)]);
}

#[tokio::test]
async fn at_most_two_uploads_at_once_and_none_without_an_engine() {
    let f = fixture().await;
    let deploys = Arc::new(f.deployer).handle();
    let first = deploys.upload_slot().unwrap();
    let _second = deploys.upload_slot().unwrap();
    assert!(matches!(deploys.upload_slot(), Err(UploadError::Busy)));
    // Another handle shares nothing with this one: each engine has one.
    drop(first);
    let _third = deploys.upload_slot().unwrap();
    assert!(matches!(deploys.upload_slot(), Err(UploadError::Busy)));
    assert_eq!(MAX_UPLOADS, 2);

    assert!(matches!(
        Deploys::detached().upload_slot(),
        Err(UploadError::Busy)
    ));
}

#[tokio::test]
async fn a_slot_receives_in_a_task_of_its_own_and_frees_itself() {
    let log = rakitra_testkit::log::capture();
    let f = fixture().await;
    let deployment = f.queued_upload().await;
    let database = f.db().clone();
    let dir = f.dir;
    let deploys = Arc::new(f.deployer).handle();

    deploys
        .upload_slot()
        .unwrap()
        .receive(deployment.clone(), Body::from(app_go()))
        .await
        .unwrap();
    let refused = deploys
        .upload_slot()
        .unwrap()
        .receive(deployment.clone(), Body::from(app_go()))
        .await;

    // Received once; the second try finds the source there, and leaves
    // it, and nothing else.
    assert!(
        matches!(refused, Err(UploadError::Internal(_))),
        "{refused:?}"
    );
    let text = log.text();
    assert!(text.contains("the upload cannot fail now"), "{text}");
    let stored = database.deployment(deployment.id).await.unwrap().unwrap();
    assert_eq!(stored.state, DeploymentState::Queued);
    let sources = dir.path().join("apps/web/sources");
    assert!(
        sources
            .join(deployment.id.to_string())
            .join("app/go.mod")
            .is_file()
    );
    assert_eq!(fs::read_dir(&sources).unwrap().count(), 1);
    let _ = deploys.upload_slot().unwrap();
    let _ = deploys.upload_slot().unwrap();
    drop(dir);
}

#[tokio::test]
async fn pumping_stops_at_the_byte_limit() {
    let (sender, mut receiver) = mpsc::channel(16);
    let until = Instant::now() + UPLOAD_TIMEOUT;

    let at = pump(chunked(&[7; 10], 5), sender, until, 10).await;
    assert!(at.is_ok(), "{at:?}");
    let (sender, _receiver2) = mpsc::channel(16);
    let over = pump(chunked(&[7; 11], 5), sender, until, 10).await;
    assert!(matches!(over, Err(UploadError::TooLarge)), "{over:?}");

    let mut got = Vec::new();
    while let Some(chunk) = receiver.recv().await {
        got.extend_from_slice(&chunk);
    }
    assert_eq!(got, [7; 10]);
}

#[tokio::test]
async fn pumping_ends_quietly_once_the_extraction_stops_taking() {
    let (sender, receiver) = mpsc::channel(1);
    drop(receiver);
    let until = Instant::now() + UPLOAD_TIMEOUT;
    let stopped = pump(chunked(&[1; 64], 8), sender, until, 1024).await;
    assert!(stopped.is_ok(), "{stopped:?}");
}

#[tokio::test(start_paused = true)]
async fn a_body_that_sends_nothing_for_a_minute_stalls() {
    let (sender, _receiver) = mpsc::channel(16);
    let start = Instant::now();
    let silent = body(vec![Ok(Frame::data(Bytes::from_static(b"x")))], true);

    let stalled = pump(silent, sender, start + UPLOAD_TIMEOUT, 1024).await;

    assert!(matches!(stalled, Err(UploadError::Stalled)), "{stalled:?}");
    assert_eq!(start.elapsed(), UPLOAD_IDLE);
}

#[tokio::test(start_paused = true)]
async fn a_body_slower_than_the_whole_deadline_stalls_at_it() {
    let (sender, _receiver) = mpsc::channel(16);
    let start = Instant::now();
    let until = start + Duration::from_secs(10);

    let stalled = pump(body(Vec::new(), true), sender, until, 1024).await;

    assert!(matches!(stalled, Err(UploadError::Stalled)), "{stalled:?}");
    assert_eq!(start.elapsed(), Duration::from_secs(10));
}

#[tokio::test(start_paused = true)]
async fn an_extraction_that_takes_nothing_until_the_deadline_stalls() {
    // A full channel nobody reads.
    let (sender, _receiver) = mpsc::channel(1);
    let start = Instant::now();
    let until = start + Duration::from_secs(10);

    let stalled = pump(chunked(&[1; 4], 1), sender, until, 1024).await;

    assert!(matches!(stalled, Err(UploadError::Stalled)), "{stalled:?}");
    assert_eq!(start.elapsed(), Duration::from_secs(10));
}

#[test]
fn chunks_read_across_their_edges_and_end_with_the_sender() {
    let (sender, receiver) = mpsc::channel(4);
    sender.try_send(Bytes::from_static(b"abc")).unwrap();
    sender.try_send(Bytes::new()).unwrap();
    sender.try_send(Bytes::from_static(b"de")).unwrap();
    drop(sender);
    let mut chunks = Chunks::new(receiver);
    let mut buf = [0; 2];
    let mut read = Vec::new();
    let mut sizes = Vec::new();
    // Bounded, so that a reader that never ends fails instead of hanging.
    for _ in 0..8 {
        let n = io::Read::read(&mut chunks, &mut buf).unwrap();
        sizes.push(n);
        read.extend_from_slice(&buf[..n]);
        if n == 0 {
            break;
        }
    }
    assert_eq!(read, b"abcde");
    assert_eq!(sizes, [2, 1, 2, 0]);
}

#[test]
fn an_error_is_logged_with_its_causes() {
    let error = UploadError::Invalid(rakitra_build::ArchiveError::Read(io::Error::other(
        "bad header",
    )));

    assert_eq!(
        chain(&error),
        "the archive is not valid: reading the archive failed: bad header"
    );
    assert_eq!(chain(&UploadError::Gone), "the client went away");
}

#[test]
fn errors_say_what_went_wrong_and_how_the_deployment_fails() {
    use std::error::Error as _;

    let cases = [
        (
            UploadError::Busy,
            "no upload can be received now",
            DeploymentFailure::Interrupted,
            false,
        ),
        (
            UploadError::TooLarge,
            "the upload is too large",
            DeploymentFailure::BuildFailed,
            false,
        ),
        (
            UploadError::Invalid(rakitra_build::ArchiveError::BadPath),
            "the archive is not valid",
            DeploymentFailure::BuildFailed,
            true,
        ),
        (
            UploadError::Stalled,
            "the upload stalled or took too long",
            DeploymentFailure::Interrupted,
            false,
        ),
        (
            UploadError::Gone,
            "the client went away",
            DeploymentFailure::Interrupted,
            false,
        ),
        (
            UploadError::Unprepared(anyhow::anyhow!("x")),
            "the app could not be prepared",
            DeploymentFailure::HelperFailed,
            true,
        ),
        (
            UploadError::Internal(anyhow::anyhow!("x")),
            "receiving the upload failed",
            DeploymentFailure::Interrupted,
            true,
        ),
    ];
    for (error, text, failure, has_source) in cases {
        assert_eq!(error.to_string(), text);
        assert_eq!(error.failure(), failure, "{text}");
        assert_eq!(error.source().is_some(), has_source, "{text}");
    }
}

#[test]
fn limits_found_while_extracting_are_too_large_and_the_rest_invalid() {
    use rakitra_build::ArchiveError;

    for error in [
        ArchiveError::TooLarge { limit: 1 },
        ArchiveError::TooManyEntries { limit: 1 },
        ArchiveError::MetaTooLarge,
    ] {
        assert!(matches!(UploadError::from(error), UploadError::TooLarge));
    }
    for error in [
        ArchiveError::BadPath,
        ArchiveError::ThroughSymlink,
        ArchiveError::SymlinkRefused,
        ArchiveError::SymlinkOutside,
        ArchiveError::Unsupported("hard link"),
        ArchiveError::TrailingData,
        ArchiveError::Truncated,
        ArchiveError::Read(io::Error::other("x")),
        ArchiveError::Write(io::Error::other("x")),
    ] {
        assert!(matches!(UploadError::from(error), UploadError::Invalid(_)));
    }
}

#[test]
fn the_limits_are_fixed() {
    assert_eq!(UPLOAD_TIMEOUT, Duration::from_mins(15));
    assert_eq!(UPLOAD_IDLE, Duration::from_secs(60));
    assert_eq!(UPLOAD_LEASE, Duration::from_secs(15 * 60 + 30));
    assert_eq!(SOURCE_LIMITS.max_bytes, 2 << 30);
    assert_eq!(SOURCE_LIMITS.max_entries, 200_000);
    assert_eq!(SOURCE_LIMITS.strip, 0);
    assert_eq!(SOURCE_LIMITS.symlinks, rakitra_build::Symlinks::Inside);
}

// ---- uploads to an app on a worker (ADR 0033) ----

use rakitra_ipc::helper::HelperResponse;
use rakitra_link::DiskOutcome;

use crate::fleet::{Fleet, Task};

/// What the scripted worker says to the upload's disk steps.
#[derive(Clone, Copy)]
enum Worker {
    /// Every step is done.
    Accepting,
    /// The chunks are refused as an archive that is not acceptable.
    RejectingArchive,
    /// The last step fails for a reason that is not the archive's.
    FailingToFinish,
}

/// A fixture whose app `edge` lives on the worker `edge-1`, reached through
/// a scripted fleet; the tasks the worker is given are in the second part.
async fn on_a_worker(
    worker: Worker,
) -> (Fixture, Arc<Mutex<Vec<Task>>>, crate::fleet::Registration) {
    let f = fixture().await;
    let db = f.db();
    let actor = owner();
    let server = db
        .add_server(&actor, &"edge-1".parse().unwrap(), ServerRole::Worker)
        .await
        .unwrap();
    let project = db
        .create_project(&actor, &"far".parse().unwrap())
        .await
        .unwrap();
    let environment = db
        .create_environment(&actor, project.id, &"production".parse().unwrap())
        .await
        .unwrap();
    let app = db
        .create_app(
            &actor,
            &NewApp {
                environment_id: environment.id,
                server_id: server.id,
                name: "edge".parse().unwrap(),
                memory: None,
                cpu: None,
                runtime: rakitra_core::AppRuntime::Native,
            },
        )
        .await
        .unwrap();
    let fleet = Fleet::new();
    let (registration, mut incoming) = fleet.register(&"edge-1".parse().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&seen);
    tokio::spawn(async move {
        while let Some(call) = incoming.recv().await {
            record.lock().unwrap().push(call.task.clone());
            match call.task.clone() {
                Task::Disk(request) => {
                    use rakitra_link::DiskRequest as R;
                    let outcome = match (worker, request) {
                        (Worker::RejectingArchive, R::UploadChunk { .. }) => DiskOutcome::Failed {
                            reason: format!(
                                "{}a link leaves the source",
                                crate::worker_upload::ARCHIVE_PREFIX
                            ),
                        },
                        (Worker::FailingToFinish, R::UploadFinish { .. }) => DiskOutcome::Failed {
                            reason: "the disk is full".to_owned(),
                        },
                        (_, R::Units) => DiskOutcome::Units { units: Vec::new() },
                        _ => DiskOutcome::Done,
                    };
                    call.finish_disk(outcome);
                }
                _ => {
                    call.finish(rakitra_link::Outcome::Answered {
                        response: HelperResponse::Done,
                    });
                }
            }
        }
    });
    let f = Fixture {
        deployer: f.deployer.with_fleet(Some(fleet)),
        app,
        dir: f.dir,
    };
    (f, seen, registration)
}

fn steps(seen: &Mutex<Vec<Task>>) -> Vec<&'static str> {
    use rakitra_link::DiskRequest as R;
    seen.lock()
        .unwrap()
        .iter()
        .filter_map(|task| match task {
            Task::Disk(R::UploadBegin { .. }) => Some("begin"),
            Task::Disk(R::UploadChunk { .. }) => Some("chunk"),
            Task::Disk(R::UploadFinish { .. }) => Some("finish"),
            Task::Disk(R::UploadAbort { .. }) => Some("abort"),
            Task::Disk(R::RemoveSource { .. }) => Some("remove-source"),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn an_upload_for_an_app_on_a_worker_is_relayed_in_pieces() {
    let (f, seen, _link) = on_a_worker(Worker::Accepting).await;
    let deployment = f.queued_upload().await;

    f.deployer
        .receive(&deployment, chunked(&app_go(), 7))
        .await
        .unwrap();

    let steps = steps(&seen);
    assert_eq!(steps.first(), Some(&"begin"), "{steps:?}");
    assert_eq!(steps.last(), Some(&"finish"), "{steps:?}");
    assert!(steps.contains(&"chunk"), "{steps:?}");
    assert!(!steps.contains(&"abort"), "{steps:?}");
}

#[tokio::test]
async fn a_worker_that_refuses_the_archive_leaves_nothing_behind() {
    let (f, seen, _link) = on_a_worker(Worker::RejectingArchive).await;
    let deployment = f.queued_upload().await;

    let refused = f.deployer.receive(&deployment, Body::from(app_go())).await;

    assert!(
        matches!(refused, Err(UploadError::Rejected(_))),
        "{refused:?}"
    );
    assert!(steps(&seen).contains(&"abort"), "{:?}", steps(&seen));
    assert_eq!(
        f.stored(&deployment).await.failure,
        Some(DeploymentFailure::BuildFailed)
    );
}

#[tokio::test]
async fn a_worker_that_fails_to_finish_fails_the_upload_as_interrupted() {
    let (f, seen, _link) = on_a_worker(Worker::FailingToFinish).await;
    let deployment = f.queued_upload().await;

    let refused = f.deployer.receive(&deployment, Body::from(app_go())).await;

    assert!(
        matches!(refused, Err(UploadError::Internal(_))),
        "{refused:?}"
    );
    assert!(steps(&seen).contains(&"abort"), "{:?}", steps(&seen));
    assert_eq!(
        f.stored(&deployment).await.failure,
        Some(DeploymentFailure::Interrupted)
    );
}

#[tokio::test]
async fn a_body_that_breaks_on_the_way_to_a_worker_is_dropped_there() {
    let (f, seen, _link) = on_a_worker(Worker::Accepting).await;
    let deployment = f.queued_upload().await;
    let broken = body(
        vec![
            Ok(Frame::data(Bytes::from_static(b"abc"))),
            Err(io::Error::other("the client went away")),
        ],
        false,
    );

    let refused = f.deployer.receive(&deployment, broken).await;

    assert!(refused.is_err(), "{refused:?}");
    let steps = steps(&seen);
    assert!(!steps.contains(&"finish"), "{steps:?}");
    assert!(steps.contains(&"abort"), "{steps:?}");
}

#[tokio::test]
async fn a_database_call_that_fails_never_leaves_a_worker_upload_half_done() {
    let mut walked = false;
    for n in 0..100 {
        let (f, seen, _link) = on_a_worker(Worker::Accepting).await;
        let deployment = f.queued_upload().await;
        f.db().fail_call(n);

        let received = f.deployer.receive(&deployment, Body::from(app_go())).await;

        if f.db().calls_made() <= n {
            assert!(received.is_ok(), "{received:?}");
            walked = true;
            break;
        }
        let steps = steps(&seen);
        if received.is_err() {
            // What the worker was given is taken back, or was never made.
            assert!(
                !steps.contains(&"begin")
                    || steps.contains(&"abort")
                    || steps.contains(&"remove-source"),
                "{n}: {steps:?}"
            );
        }
    }
    assert!(walked);
}

#[tokio::test]
async fn a_deleted_apps_cleanup_reaches_its_worker_and_waits_while_it_is_away() {
    let (f, seen, registration) = on_a_worker(Worker::Accepting).await;
    let server = f.app.server_id;
    f.db().delete_app(&owner(), f.app.id).await.unwrap();
    drop(registration);

    // Away: nothing at home stands in for it, and the name stays taken.
    assert!(!f.deployer.clean_up().await);
    let waiting = f.db().app_cleanups().await.unwrap();
    assert_eq!(waiting.len(), 1);
    assert_eq!(waiting[0].server_id, Some(server));
    assert!(f.driver().calls().is_empty(), "{:?}", f.driver().calls());

    let (_registration, mut incoming) = f
        .deployer
        .fleet
        .as_ref()
        .unwrap()
        .register(&"edge-1".parse().unwrap());
    let record = Arc::clone(&seen);
    // A unit of the deleted app is still there.
    let unit = (f.app.name.as_str().to_owned(), 20001);
    tokio::spawn(async move {
        while let Some(call) = incoming.recv().await {
            record.lock().unwrap().push(call.task.clone());
            match call.task.clone() {
                Task::Disk(rakitra_link::DiskRequest::Units) => {
                    call.finish_disk(DiskOutcome::Units {
                        units: vec![unit.clone()],
                    });
                }
                Task::Disk(_) => {
                    call.finish_disk(DiskOutcome::Done);
                }
                _ => {
                    call.finish(rakitra_link::Outcome::Answered {
                        response: HelperResponse::Done,
                    });
                }
            }
        }
    });

    assert!(f.deployer.clean_up().await);

    assert_eq!(f.db().app_cleanups().await.unwrap(), []);
    assert!(f.driver().calls().is_empty(), "{:?}", f.driver().calls());
    let asked = format!("{:?}", seen.lock().unwrap());
    for wanted in [
        "RemoveUnit",
        "RemoveAppData",
        "DeleteAppUser",
        "RemoveApp",
        "RemoveEnv",
    ] {
        assert!(asked.contains(wanted), "{wanted}: {asked}");
    }
}

#[tokio::test]
async fn a_queued_deployment_waits_a_while_for_its_worker_to_call_back() {
    let (f, _seen, registration) = on_a_worker(Worker::Accepting).await;
    let deployment = f.queued_upload().await;
    f.deployer
        .receive(&deployment, Body::from(app_go()))
        .await
        .unwrap();
    drop(registration);
    let f = Fixture {
        deployer: f.deployer.with_worker_grace(Duration::from_secs(3600)),
        ..f
    };

    assert!(f.deployer.drain().await, "held, not run");
    assert_eq!(f.stored(&deployment).await.state, DeploymentState::Queued);

    let f = Fixture {
        deployer: f.deployer.with_worker_grace(Duration::ZERO),
        ..f
    };

    assert!(!f.deployer.drain().await);
    assert_eq!(f.stored(&deployment).await.state, DeploymentState::Failed);
}

#[tokio::test]
async fn nothing_is_held_for_a_connected_worker() {
    let (f, _seen, _link) = on_a_worker(Worker::Accepting).await;
    let deployment = f.queued_upload().await;
    f.deployer
        .receive(&deployment, Body::from(app_go()))
        .await
        .unwrap();
    let f = Fixture {
        deployer: f.deployer.with_worker_grace(Duration::from_secs(3600)),
        ..f
    };

    assert!(!f.deployer.drain().await);
    assert_ne!(f.stored(&deployment).await.state, DeploymentState::Queued);
}
