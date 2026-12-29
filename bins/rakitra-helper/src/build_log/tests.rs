use rakitra_core::{AppName, DeploymentId};
use rakitra_ipc::helper::{BUILD_LOG_CHUNK, HelperResponse};

use super::*;
use crate::system::tests::Fixture;

fn web() -> AppName {
    "web".parse().unwrap()
}

fn answered(response: HelperResponse) -> (String, u64) {
    match response {
        HelperResponse::BuildLog { text, next } => (text, next),
        other => panic!("not a build log: {other:?}"),
    }
}

#[tokio::test]
async fn a_log_is_read_from_where_the_caller_stopped() {
    let fixture = Fixture::new();
    let id = DeploymentId::generate();
    let path = start(&fixture.system, &web(), id).await.unwrap();
    note(&path, "first".to_owned()).await;
    let (text, next) = answered(read(&fixture.system, &web(), id, 0).await.unwrap());
    assert_eq!((text.as_str(), next), ("first\n", 6));
    note(&path, "second".to_owned()).await;
    let (text, next) = answered(read(&fixture.system, &web(), id, next).await.unwrap());
    assert_eq!((text.as_str(), next), ("second\n", 13));
    let (text, next) = answered(read(&fixture.system, &web(), id, 99).await.unwrap());
    assert_eq!((text.as_str(), next), ("", 99));
}

#[tokio::test]
async fn a_deployment_without_a_log_has_an_empty_one() {
    let fixture = Fixture::new();
    let answer = read(&fixture.system, &web(), DeploymentId::generate(), 0)
        .await
        .unwrap();
    assert_eq!(answered(answer), (String::new(), 0));
}

#[tokio::test]
async fn a_long_log_keeps_its_start_and_its_end() {
    let fixture = Fixture::new();
    let id = DeploymentId::generate();
    let path = start(&fixture.system, &web(), id).await.unwrap();
    let mut log = Writer::open(&path).unwrap();
    log.append(&vec![b'a'; usize::try_from(LOG_CAP).unwrap()]);
    log.append(&vec![b'b'; TAIL]);
    log.append(b"the error");
    log.finish();
    let written = std::fs::read(&path).unwrap();
    assert!(written.starts_with(b"aaaa"));
    assert!(written.ends_with(b"the error"));
    let most = usize::try_from(LOG_CAP).unwrap() + CUT.len() + TAIL;
    assert_eq!(written.len(), most);
}

#[test]
fn a_character_is_not_cut_at_the_end_of_a_chunk() {
    let mut chunk = vec![b'a'; BUILD_LOG_CHUNK - 1];
    chunk.push("é".as_bytes()[0]);
    assert_eq!(whole_characters(&chunk), BUILD_LOG_CHUNK - 1);
    assert_eq!(whole_characters(&chunk[1..]), BUILD_LOG_CHUNK - 1);
    let mut broken = vec![0xff; BUILD_LOG_CHUNK];
    assert_eq!(whole_characters(&broken), BUILD_LOG_CHUNK);
    broken.clear();
    assert_eq!(whole_characters(&broken), 0);
}

#[tokio::test]
async fn only_the_newest_logs_of_an_app_are_kept_and_all_go_with_it() {
    let fixture = Fixture::new();
    for _ in 0..=KEPT {
        start(&fixture.system, &web(), DeploymentId::generate())
            .await
            .unwrap();
    }
    let dir = app_dir(&fixture.system, &web());
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), KEPT);
    remove(&fixture.system, &web()).await.unwrap();
    remove(&fixture.system, &web()).await.unwrap();
    assert!(!dir.exists());
}

#[tokio::test]
async fn a_log_that_cannot_be_made_or_read_says_so_and_a_note_goes_unwritten() {
    let fixture = Fixture::new();
    let deployment = DeploymentId::generate();
    let dir = app_dir(&fixture.system, &web());
    std::fs::create_dir_all(dir.parent().unwrap()).unwrap();
    // A file where the app's directory goes.
    std::fs::write(&dir, "").unwrap();

    let path = start(&fixture.system, &web(), deployment).await;
    let read = read(&fixture.system, &web(), deployment, 0).await;
    note(&dir.join("x.log"), "lost".to_owned()).await;
    prune(&dir);

    assert!(path.is_err());
    assert!(read.is_err());
    assert_eq!(std::fs::read_to_string(&dir).unwrap(), "");
}

#[test]
fn a_full_disk_stops_neither_the_program_nor_the_end_of_its_log() {
    let full = std::fs::OpenOptions::new()
        .write(true)
        .open("/dev/full")
        .unwrap();
    let mut log = Writer {
        file: full,
        written: 0,
        tail: std::collections::VecDeque::new(),
        left_out: false,
    };

    log.append(b"first");
    log.written = LOG_CAP;
    log.append(b"last");
    log.finish();

    assert_eq!(log.written, LOG_CAP);
    assert!(log.tail.is_empty());
}
