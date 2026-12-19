//! Sends arbitrary bytes as one visitor's connection to `rakitra-proxy`,
//! served exactly as port 80 serves it, with an app behind it (ADR 0017).
//! A second parser, strict and not hyper's, reads what the app gets: every
//! byte must belong to a request the proxy wrote, with one framing, one
//! host and the proxy's own `X-Forwarded-*`. Otherwise one request could
//! hide in another (request smuggling).
//!
//! The first byte sets how much arrives at once: 0 for everything, or that
//! many bytes.

#![no_main]

use std::net::Ipv4Addr;
use std::sync::LazyLock;

use libfuzzer_sys::fuzz_target;
use rakitra_proxy::fuzzing::exchange;
use tokio::net::TcpListener;
use tokio::runtime::Runtime;

static RUNTIME: LazyLock<Runtime> = LazyLock::new(|| {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime")
});

/// A free port for apps (20000 to 29999), searched from one that differs
/// per process, as several targets may run at once.
async fn listen() -> TcpListener {
    let start = std::process::id() % 10_000;
    for step in 0..10_000 {
        let port = u16::try_from(20_000 + (start + step) % 10_000).expect("a port");
        if let Ok(listener) = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await {
            return listener;
        }
    }
    panic!("no free port for an app");
}

fuzz_target!(|data: &[u8]| {
    let Some((&window, input)) = data.split_first() else {
        return;
    };
    let window = if window == 0 {
        64 * 1024
    } else {
        usize::from(window)
    };
    let exchange = RUNTIME
        .block_on(async { exchange(listen().await, window, input).await })
        .expect("a listener on an app's port");
    for connection in &exchange.connections {
        if let Err(reason) = connection {
            panic!("the app got what the proxy may not send: {reason}");
        }
    }
    // The app answers every whole request at once. One it never saw the end
    // of has another end for the proxy than for the app.
    let answer = String::from_utf8_lossy(&exchange.answer);
    assert!(
        !answer.contains(" 504 Gateway Timeout\r\n"),
        "the app waits for the rest of a request: {answer}"
    );
});
