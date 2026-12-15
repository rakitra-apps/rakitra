//! Entry points for the fuzz targets in `fuzz/`. Compiled only with the
//! `fuzzing` feature, which no release build has (see lib.rs).

use std::io;

use rakitra_db::Database;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::sync::watch;

use axum::http::{HeaderMap, HeaderName, HeaderValue};
use rakitra_core::{GitBranch, WebhookProvider};

use crate::hooks;
use crate::server::{Deadlines, Peer, connection};
use crate::{CONNECTION_TIMEOUT, HEADER_TIMEOUT, REQUEST_TIMEOUT};

/// Sends `request` on one connection that is served exactly like one on
/// the API socket (the same router, limits and deadlines), and returns
/// every byte of the answer. The peer is always uid 1000, whoever runs
/// the fuzzer, so an input reaches the same code everywhere.
///
/// # Errors
///
/// When the socket pair or the test key cannot be created.
pub async fn answer(database: Database, request: &[u8]) -> io::Result<Vec<u8>> {
    let (client, server) = UnixStream::pair()?;
    let app = crate::api::App::with_test_key(database).map_err(io::Error::other)?;
    let router = crate::api::router(app, REQUEST_TIMEOUT);
    let deadlines = Deadlines {
        header: HEADER_TIMEOUT,
        connection: CONNECTION_TIMEOUT,
    };
    // Kept until the end: a dropped sender would start a shutdown.
    let (_stop, stopping) = watch::channel(false);
    let peer = Peer::new(1000);
    let serving = tokio::spawn(connection(server, router, peer, deadlines, stopping));
    let (mut read, mut write) = client.into_split();
    // Written and read at once: the server may answer, and close, before it
    // has read everything. Errors on either side end the exchange.
    let writing = async move {
        let _ = write.write_all(request).await;
        let _ = write.shutdown().await;
    };
    let reading = async move {
        let mut bytes = Vec::new();
        let _ = read.read_to_end(&mut bytes).await;
        bytes
    };
    let ((), bytes) = tokio::join!(writing, reading);
    // The connection task ends with the connection; it returns nothing.
    let _ = serving.await;
    Ok(bytes)
}

/// Reads `input` as a signed delivery would be read once its signature
/// matched: the first byte picks the Git host (even for GitHub), the lines
/// up to the first empty one are `name: value` headers (lines that are not
/// a valid header are left out), and the rest is the payload, for a Git
/// source on `main`. Returns whether it is a push to `main` and its
/// delivery id, after checking what holds for any input: a payload taken
/// as a push to `main` is JSON naming that branch, and an id is 1 to 64
/// ASCII letters, digits and `-`.
///
/// # Panics
///
/// When one of those does not hold: that is the bug the target looks for.
#[must_use]
pub fn webhook(input: &[u8]) -> (bool, Option<String>) {
    let Some((&first, rest)) = input.split_first() else {
        return (false, None);
    };
    let provider = if first % 2 == 0 {
        WebhookProvider::Github
    } else {
        WebhookProvider::Gitlab
    };
    let end = rest.windows(2).position(|pair| pair == b"\n\n");
    let head = end.and_then(|at| rest.get(..at)).unwrap_or(rest);
    let payload = end
        .and_then(|at| rest.get(at..))
        .and_then(|tail| tail.strip_prefix(b"\n\n"))
        .unwrap_or_default();
    let mut headers = HeaderMap::new();
    for line in head.split(|&byte| byte == b'\n') {
        let mut halves = line.splitn(2, |&byte| byte == b':');
        if let (Some(name), Some(value)) = (halves.next(), halves.next())
            && let (Ok(name), Ok(value)) = (
                HeaderName::from_bytes(name),
                HeaderValue::from_bytes(value.trim_ascii_start()),
            )
        {
            headers.append(name, value);
        }
    }
    let pushed = hooks::is_push(provider, &headers).unwrap_or(false)
        && "main"
            .parse::<GitBranch>()
            .is_ok_and(|main| hooks::pushes_to(payload, &main) == Ok(true));
    if pushed {
        let text = String::from_utf8_lossy(payload);
        assert!(
            text.contains("refs/heads/main") || text.contains('\\'),
            "{text}"
        );
    }
    let id = hooks::delivery(provider, &headers)
        .ok()
        .map(|id| id.to_string());
    if let Some(id) = &id {
        assert!((1..=64).contains(&id.len()), "{id}");
        assert!(
            id.bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-'),
            "{id}"
        );
    }
    (pushed, id)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    fn text(bytes: &[u8]) -> String {
        String::from_utf8_lossy(bytes).into_owned()
    }

    async fn ask(request: &[u8]) -> String {
        let dir = rakitra_testkit::private_dir().unwrap();
        let database = Database::open(&dir.path().join("data")).unwrap();
        let answer = answer(database.clone(), request).await.unwrap();
        database.close().await.unwrap();
        text(&answer)
    }

    #[test]
    fn a_webhook_input_is_read_as_a_signed_delivery() {
        let push = b"\x00x-github-event: push\nx-github-delivery: d-1\nbad line\n\n{\"ref\":\"refs/heads/main\"}";
        assert_eq!(webhook(push), (true, Some("d-1".to_owned())));

        let gitlab = b"\x01x-gitlab-event: Push Hook\nx-gitlab-event-uuid: u-2\n\n{\"ref\":\"refs/heads/dev\"}";
        assert_eq!(webhook(gitlab), (false, Some("u-2".to_owned())));

        assert_eq!(webhook(b"\x00x-github-event: push"), (false, None));
        assert_eq!(webhook(b""), (false, None));
    }

    #[tokio::test]
    async fn a_request_is_answered_like_one_on_the_socket() {
        let answer = ask(b"GET /v1/health HTTP/1.1\r\nHost: x\r\n\r\n").await;

        assert!(answer.starts_with("HTTP/1.1 200 OK\r\n"), "{answer}");
        assert!(answer.contains("cache-control: no-store\r\n"), "{answer}");
        assert!(answer.ends_with(r#"{"status":"ok"}"#), "{answer}");
    }

    #[tokio::test]
    async fn the_api_limits_apply() {
        let body = ask(b"GET /v1/health HTTP/1.1\r\nHost: x\r\nContent-Length: 1\r\n\r\nx").await;
        assert!(body.starts_with("HTTP/1.1 413 "), "{body}");

        // One request per connection: the second is never answered.
        let two = ask(
            b"GET /v1/version HTTP/1.1\r\nHost: x\r\n\r\nGET /v1/health HTTP/1.1\r\nHost: x\r\n\r\n",
        )
        .await;
        assert_eq!(two.matches("HTTP/1.1 ").count(), 1, "{two}");
    }

    #[tokio::test]
    async fn an_http_1_0_request_is_answered_in_http_1_0() {
        // Found by the api_request fuzz target, whose check expected 1.1.
        let answer = ask(b"GET /v1/health HTTP/1.0\r\nHost: x\r\n\r\n").await;

        assert!(answer.starts_with("HTTP/1.0 200 OK\r\n"), "{answer}");
        assert!(answer.ends_with(r#"{"status":"ok"}"#), "{answer}");
    }

    #[tokio::test]
    async fn nothing_or_garbage_gets_no_route() {
        assert_eq!(ask(b"").await, "");

        let garbage = ask(b"\x00\xff\r\n\r\n").await;
        assert!(
            garbage.is_empty() || garbage.starts_with("HTTP/1.1 400 "),
            "{garbage}"
        );
    }

    #[tokio::test]
    async fn an_oversized_head_is_cut_off() {
        let request = format!(
            "GET /v1/health HTTP/1.1\r\nHost: x\r\nX-Long: {}\r\n\r\n",
            "a".repeat(64 * 1024)
        );

        let answer = ask(request.as_bytes()).await;

        assert!(
            answer.is_empty() || answer.starts_with("HTTP/1.1 431 "),
            "{answer}"
        );
    }
}
