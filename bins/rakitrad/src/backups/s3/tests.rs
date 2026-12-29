//! The requests as a storage sees them, over plain TCP.

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

use super::*;

/// A storage that answers one request with `answer`; gives back what it read,
/// once `body` is its end.
async fn storage(answer: &'static str, body: &'static [u8]) -> (S3, JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut read = Vec::new();
        while !(read.windows(4).any(|w| w == b"\r\n\r\n") && read.ends_with(body)) {
            let mut chunk = [0; 1024];
            let got = stream.read(&mut chunk).await.unwrap();
            assert!(got > 0, "the request ended early");
            read.extend_from_slice(&chunk[..got]);
        }
        stream.write_all(answer.as_bytes()).await.unwrap();
        String::from_utf8(read).unwrap()
    });
    let target = BackupTarget {
        endpoint: format!("https://127.0.0.1:{port}").parse().unwrap(),
        region: "auto".parse().unwrap(),
        bucket: "backups".parse().unwrap(),
        prefix: "".parse().unwrap(),
        access_key: "AKIAEXAMPLE".parse().unwrap(),
    };
    let mut s3 = S3::new(target, SecretString::from("secret")).unwrap();
    s3.plain = true;
    (s3, seen)
}

#[tokio::test]
async fn a_put_sends_the_file_signed_by_path() {
    let (s3, seen) = storage("HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n", b"hello").await;
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(b"hello").unwrap();
    std::io::Seek::rewind(&mut file).unwrap();
    let hash = sigv4::sha256_hex(b"hello");

    s3.put("app db/1.rkbk", file, 5, &hash).await.unwrap();

    let seen = seen.await.unwrap();
    assert!(seen.starts_with("PUT /backups/app%20db/1.rkbk HTTP/1.1\r\n"));
    assert!(seen.contains("content-length: 5\r\n"));
    assert!(seen.contains(&format!("x-amz-content-sha256: {hash}\r\n")));
    assert!(seen.contains("authorization: AWS4-HMAC-SHA256 Credential=AKIAEXAMPLE/"));
    assert!(!seen.contains("secret"));
}

#[tokio::test]
async fn a_get_writes_the_object_and_a_redirect_is_not_followed() {
    let dir = tempfile::tempdir().unwrap();
    let to = dir.path().join("object");
    let (s3, _seen) = storage("HTTP/1.1 200 OK\r\ncontent-length: 4\r\n\r\ndata", b"").await;
    let (moved, _moved_seen) = storage(
        "HTTP/1.1 307 Temporary Redirect\r\nlocation: https://other.example.com/\r\n\
         content-length: 0\r\n\r\n",
        b"",
    )
    .await;

    s3.get("k", &to).await.unwrap();
    let refused = moved.get("k", &dir.path().join("other")).await;

    assert_eq!(std::fs::read(&to).unwrap(), b"data");
    assert_eq!(refused, Err(S3Error::Status(307)));
    assert!(!dir.path().join("other").exists());
}

#[tokio::test]
async fn a_delete_of_an_object_that_is_gone_succeeds() {
    let (s3, seen) = storage("HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\n\r\n", b"").await;

    s3.delete("k").await.unwrap();

    assert!(
        seen.await
            .unwrap()
            .starts_with("DELETE /backups/k HTTP/1.1\r\n")
    );
}
