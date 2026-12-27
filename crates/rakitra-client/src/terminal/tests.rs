//! The terminal against a rakitrad that is one end of a pipe.

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _, DuplexStream, duplex};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

use super::*;

/// The key of the WebSocket the client asks for, from the request on `io`.
async fn asked_key(io: &mut DuplexStream) -> String {
    let mut head = Vec::new();
    let mut byte = [0_u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        assert_eq!(io.read(&mut byte).await.unwrap(), 1, "the head ended early");
        head.extend_from_slice(&byte);
    }
    // The key is base64, so only a copy of the head is lowered.
    let head = String::from_utf8(head).unwrap();
    let lower = head.to_ascii_lowercase();
    assert!(lower.starts_with("get /v1/terminal http/1.1\r\n"), "{head}");
    assert!(lower.contains("\r\nupgrade: websocket\r\n"), "{head}");
    assert!(
        lower.contains("\r\nsec-websocket-version: 13\r\n"),
        "{head}"
    );
    head.lines()
        .find(|line| line.to_ascii_lowercase().starts_with("sec-websocket-key: "))
        .and_then(|line| line.split_once(": "))
        .unwrap()
        .1
        .to_owned()
}

/// The answer that switches to the WebSocket `accept` belongs to.
fn switching(accept: &str) -> String {
    format!(
        "HTTP/1.1 101 Switching Protocols\r\nconnection: upgrade\r\n\
         upgrade: websocket\r\nsec-websocket-accept: {accept}\r\n\r\n"
    )
}

type Fake = WebSocketStream<DuplexStream>;

/// A client whose rakitrad accepts the terminal and then does `after`.
fn accepting<F, Out>(after: F) -> (Client, JoinHandle<()>)
where
    F: FnOnce(Fake) -> Out + Send + 'static,
    Out: Future<Output = ()> + Send,
{
    let (near, mut far) = duplex(256 * 1024);
    let task = tokio::spawn(async move {
        let key = asked_key(&mut far).await;
        let answer = switching(&derive_accept_key(key.as_bytes()));
        far.write_all(answer.as_bytes()).await.unwrap();
        after(WebSocketStream::from_raw_socket(far, Role::Server, None).await).await;
    });
    (Client::over(near), task)
}

/// A client whose rakitrad answers the request for a terminal with `answer`.
fn answering(answer: String) -> (Client, JoinHandle<()>) {
    let (near, mut far) = duplex(64 * 1024);
    let task = tokio::spawn(async move {
        asked_key(&mut far).await;
        far.write_all(answer.as_bytes()).await.unwrap();
        // Stays until the client hangs up.
        let _ = far.read(&mut [0_u8; 1]).await;
    });
    (Client::over(near), task)
}

async fn open(client: &mut Client) -> Terminal {
    client.terminal("/v1/terminal").await.unwrap()
}

#[tokio::test]
async fn output_comes_through_and_typing_and_resizing_go_out() {
    let (mut client, task) = accepting(|mut server| async move {
        server.send(Message::Ping(vec![1].into())).await.unwrap();
        server
            .send(Message::Binary(b"$ ".to_vec().into()))
            .await
            .unwrap();
        let mut got = Vec::new();
        while got.len() < 2 {
            let message = server.next().await.unwrap().unwrap();
            if matches!(message, Message::Binary(_) | Message::Text(_)) {
                got.push(message);
            }
        }
        assert_eq!(got[0], Message::Binary(b"ls\n".to_vec().into()));
        assert_eq!(got[1], Message::Text(r#"{"rows":40,"cols":120}"#.into()));
        server
            .close(Some(CloseFrame {
                code: CloseCode::Normal,
                reason: "the shell ended".into(),
            }))
            .await
            .unwrap();
        // Waits for the client's answer to the close.
        while server.next().await.is_some() {}
    });
    let mut terminal = open(&mut client).await;

    let first = terminal.next().await.unwrap();
    terminal.type_bytes(b"ls\n".to_vec()).await.unwrap();
    terminal.resize(40, 120).await.unwrap();
    let last = terminal.next().await.unwrap();
    let after = terminal.next().await.unwrap();

    assert_eq!(first, TerminalEvent::Output(Bytes::from_static(b"$ ")));
    assert_eq!(last, TerminalEvent::Ended("the shell ended".to_owned()));
    assert_eq!(after, TerminalEvent::Ended(String::new()));
    task.await.unwrap();
}

#[tokio::test]
async fn a_close_without_a_reason_ends_the_terminal_and_typing_then_fails() {
    let (mut client, _task) = accepting(|mut server| async move {
        server.close(None).await.unwrap();
        while server.next().await.is_some() {}
    });
    let mut terminal = open(&mut client).await;

    let ended = terminal.next().await.unwrap();
    let _ = terminal.next().await;
    let typed = terminal.type_bytes(vec![b'x']).await;
    let resized = terminal.resize(1, 1).await;

    assert_eq!(ended, TerminalEvent::Ended(String::new()));
    assert!(matches!(typed, Err(Error::Terminal(_))), "{typed:?}");
    assert!(matches!(resized, Err(Error::Terminal(_))), "{resized:?}");
}

#[tokio::test]
async fn a_connection_cut_without_a_close_is_broken() {
    let (mut client, _task) = accepting(|server| async move {
        drop(server);
    });
    let mut terminal = open(&mut client).await;

    let next = terminal.next().await;

    assert!(matches!(next, Err(Error::Terminal(_))), "{next:?}");
}

#[tokio::test]
async fn a_message_above_the_largest_is_refused() {
    let (mut client, _task) = accepting(|mut server| async move {
        let _ = server
            .send(Message::Binary(vec![0; MAX_MESSAGE + 1].into()))
            .await;
        let _ = server.next().await;
    });
    let mut terminal = open(&mut client).await;

    let next = terminal.next().await;

    assert!(matches!(next, Err(Error::Terminal(_))), "{next:?}");
}

#[tokio::test]
async fn a_refusal_carries_the_status_and_the_reason() {
    let body = r#"{"code":"forbidden","message":"only the owner"}"#;
    let (mut client, _task) = answering(format!(
        "HTTP/1.1 403 Forbidden\r\ncontent-type: application/problem+json\r\n\
         content-length: {}\r\n\r\n{body}",
        body.len()
    ));

    let refused = client.terminal("/v1/terminal").await;

    assert!(
        matches!(refused, Err(Error::Api { status: 403, .. })),
        "{refused:?}"
    );
}

#[tokio::test]
async fn a_switch_that_does_not_accept_the_key_is_refused() {
    for answer in [
        switching("bm90IHRoZSBrZXk="),
        "HTTP/1.1 101 Switching Protocols\r\nconnection: upgrade\r\n\
         upgrade: websocket\r\n\r\n"
            .to_owned(),
    ] {
        let (mut client, _task) = answering(answer);

        let refused = client.terminal("/v1/terminal").await;

        assert!(matches!(refused, Err(Error::Terminal(_))), "{refused:?}");
    }
}

#[tokio::test]
async fn a_path_that_is_no_path_is_refused_before_anything_is_sent() {
    let (near, _far) = duplex(1024);
    let mut client = Client::over(near);

    let refused = client.terminal("not a path").await;

    assert!(matches!(refused, Err(Error::InvalidPath)), "{refused:?}");
}

#[tokio::test(start_paused = true)]
async fn a_rakitrad_that_never_answers_times_out() {
    let (near, _far) = duplex(1024);
    let mut client = Client::over(near);

    let refused = client.terminal("/v1/terminal").await;

    assert!(matches!(refused, Err(Error::Timeout)), "{refused:?}");
}
