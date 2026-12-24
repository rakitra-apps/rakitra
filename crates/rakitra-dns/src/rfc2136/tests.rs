use std::io;
use std::sync::Mutex;

use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;

use super::*;
use crate::tsig;

const NOW: u64 = 1_700_000_000;
/// 32 bytes of 0x01 in base64.
const SECRET: &str = "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE=";
const KEY: &[u8] = &[1; 32];

fn clock() -> u64 {
    NOW
}

fn config() -> String {
    r#"{"server":"203.0.113.5:5353","key_name":"Rakitra-Key.","zones":["example.com","example.org."]}"#
        .to_owned()
}

fn zone() -> ZoneName {
    ZoneName::parse("example.com").unwrap()
}

fn name() -> RecordName {
    RecordName::challenge("www.example.com").unwrap()
}

fn value() -> TxtValue {
    TxtValue::from_key_authorization("token.thumbprint")
}

type Responder = Box<dyn Fn(&[u8]) -> io::Result<Vec<u8>> + Send + Sync>;

/// A server that notes what it was sent and answers as told.
struct Server {
    seen: Mutex<Vec<Vec<u8>>>,
    respond: Responder,
}

impl Server {
    fn new(respond: impl Fn(&[u8]) -> io::Result<Vec<u8>> + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self {
            seen: Mutex::new(Vec::new()),
            respond: Box::new(respond),
        })
    }

    fn seen(&self) -> Vec<Vec<u8>> {
        self.seen.lock().unwrap().clone()
    }
}

impl Transport for Arc<Server> {
    fn udp<'a>(&'a self, _: SocketAddr, _: &'a [u8]) -> BoxFuture<'a, io::Result<Vec<u8>>> {
        Box::pin(async { Err(io::ErrorKind::Unsupported.into()) })
    }

    fn tcp<'a>(&'a self, _: SocketAddr, query: &'a [u8]) -> BoxFuture<'a, io::Result<Vec<u8>>> {
        self.seen.lock().unwrap().push(query.to_vec());
        let answer = (self.respond)(query);
        Box::pin(async move { answer })
    }
}

fn provider(server: &Arc<Server>) -> Rfc2136 {
    Rfc2136::with(&config(), SECRET, Arc::new(Arc::clone(server)), clock).unwrap()
}

fn hmac(parts: &[&[u8]]) -> Vec<u8> {
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(KEY).unwrap();
    for part in parts {
        mac.update(part);
    }
    mac.finalize().into_bytes().to_vec()
}

fn wire_name(text: &str) -> Vec<u8> {
    let mut out = Vec::new();
    for label in text.split('.') {
        out.push(u8::try_from(label.len()).unwrap());
        out.extend_from_slice(label.as_bytes());
    }
    out.push(0);
    out
}

/// The answer a server holding `key` gives to `request`: the zone section
/// echoed, `rcode`, and a TSIG built from the layout of RFC 8945 here, not
/// with the code under test.
fn answer(request: &[u8], rcode: u16, key: &[u8], time: u64) -> Vec<u8> {
    padded_answer(request, rcode, key, time, 0)
}

/// [`answer`] with a prerequisite record of `pad` data bytes before the TSIG.
fn padded_answer(request: &[u8], rcode: u16, key: &[u8], time: u64, pad: usize) -> Vec<u8> {
    let signed = tsig::split(request).expect("the request is signed");
    // The zone section is the first question of the request.
    let mut at = 12;
    while request[at] != 0 {
        at = at
            .saturating_add(usize::from(request[at]))
            .saturating_add(1);
    }
    at = at.saturating_add(1 + 4);
    let mut message = request[..2].to_vec();
    message.extend_from_slice(&(0x8000_u16 | (5 << 11) | rcode).to_be_bytes());
    let prerequisites = u16::from(pad > 0);
    message.extend_from_slice(&[0, 1]);
    message.extend_from_slice(&prerequisites.to_be_bytes());
    message.extend_from_slice(&[0, 0, 0, 0]);
    message.extend_from_slice(&request[12..at]);
    if pad > 0 {
        // A NULL record of class ANY at the root.
        message.extend_from_slice(&[0, 0, 10, 0, 255, 0, 0, 0, 0]);
        message.extend_from_slice(&u16::try_from(pad).unwrap().to_be_bytes());
        message.resize(message.len().saturating_add(pad), 0);
    }
    let mut variables = wire_name("rakitra-key");
    variables.extend_from_slice(&255_u16.to_be_bytes());
    variables.extend_from_slice(&0_u32.to_be_bytes());
    variables.extend_from_slice(&wire_name("hmac-sha256"));
    variables.extend_from_slice(&time.to_be_bytes()[2..]);
    variables.extend_from_slice(&300_u16.to_be_bytes());
    variables.extend_from_slice(&[0, 0, 0, 0]);
    let mac_len = u16::try_from(signed.mac.len()).unwrap().to_be_bytes();
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(key).unwrap();
    mac.update(&mac_len);
    mac.update(signed.mac);
    mac.update(&message);
    mac.update(&variables);
    let mac = mac.finalize().into_bytes().to_vec();
    let mut record = wire_name("rakitra-key");
    record.extend_from_slice(&250_u16.to_be_bytes());
    record.extend_from_slice(&255_u16.to_be_bytes());
    record.extend_from_slice(&0_u32.to_be_bytes());
    let mut rdata = wire_name("hmac-sha256");
    rdata.extend_from_slice(&time.to_be_bytes()[2..]);
    rdata.extend_from_slice(&300_u16.to_be_bytes());
    rdata.extend_from_slice(&u16::try_from(mac.len()).unwrap().to_be_bytes());
    rdata.extend_from_slice(&mac);
    rdata.extend_from_slice(&request[..2]);
    rdata.extend_from_slice(&[0, 0, 0, 0]);
    record.extend_from_slice(&u16::try_from(rdata.len()).unwrap().to_be_bytes());
    record.extend_from_slice(&rdata);
    message[10..12].copy_from_slice(&1_u16.to_be_bytes());
    message.extend_from_slice(&record);
    message
}

fn honest() -> Arc<Server> {
    Server::new(|request| Ok(answer(request, 0, KEY, NOW)))
}

fn failing(rcode: u16) -> Arc<Server> {
    Server::new(move |request| Ok(answer(request, rcode, KEY, NOW)))
}

#[tokio::test]
async fn present_sends_a_signed_update_that_adds_one_txt_record() {
    let server = honest();
    let provider = provider(&server);

    let handle = provider.present(&zone(), &name(), &value()).await.unwrap();

    let sent = server.seen();
    assert_eq!(sent.len(), 1);
    let message = &sent[0];
    // Opcode UPDATE, one zone, no prerequisites, one update, one TSIG.
    assert_eq!(&message[2..4], &[0x28, 0x00]);
    assert_eq!(&message[4..12], &[0, 1, 0, 0, 0, 1, 0, 1]);
    let mut expected = wire_name("example.com");
    expected.extend_from_slice(&[0, 6, 0, 1]);
    expected.extend_from_slice(&wire_name("_acme-challenge.www.example.com"));
    expected.extend_from_slice(&[0, 16, 0, 1, 0, 0, 0, 60]);
    let text = value().as_str().to_owned();
    expected.extend_from_slice(&u16::try_from(text.len() + 1).unwrap().to_be_bytes());
    expected.push(u8::try_from(text.len()).unwrap());
    expected.extend_from_slice(text.as_bytes());
    assert_eq!(&message[12..12 + expected.len()], &expected[..]);
    assert_eq!(handle.as_str(), format!("{text}@{}", name().as_str()));
}

#[tokio::test]
async fn the_tsig_mac_follows_rfc_8945() {
    let server = honest();
    let provider = provider(&server);
    provider.present(&zone(), &name(), &value()).await.unwrap();
    let message = server.seen().remove(0);

    let signed = tsig::split(&message).unwrap();
    assert_eq!(signed.key_name, "rakitra-key");
    assert_eq!(signed.algorithm, "hmac-sha256");
    assert_eq!(signed.time, NOW);
    assert_eq!(signed.fudge, 300);
    assert_eq!(signed.error, 0);
    // The MAC covers the message as it was before the TSIG was added.
    let mut variables = wire_name("rakitra-key");
    variables.extend_from_slice(&255_u16.to_be_bytes());
    variables.extend_from_slice(&0_u32.to_be_bytes());
    variables.extend_from_slice(&wire_name("hmac-sha256"));
    variables.extend_from_slice(&NOW.to_be_bytes()[2..]);
    variables.extend_from_slice(&300_u16.to_be_bytes());
    variables.extend_from_slice(&[0, 0, 0, 0]);
    let mut body = signed.body.clone();
    body[10..12].copy_from_slice(&0_u16.to_be_bytes());
    assert_eq!(signed.mac, hmac(&[&body, &variables]).as_slice());
}

#[tokio::test]
async fn cleanup_deletes_only_the_value_it_added() {
    let server = honest();
    let provider = provider(&server);
    let handle = provider.present(&zone(), &name(), &value()).await.unwrap();

    provider.cleanup(&zone(), &handle).await.unwrap();

    let sent = server.seen();
    let delete = &sent[1];
    let at = 12
        + wire_name("example.com").len()
        + 4
        + wire_name("_acme-challenge.www.example.com").len();
    // TXT, class NONE, TTL 0, then the same rdata.
    assert_eq!(&delete[at..at + 8], &[0, 16, 0, 254, 0, 0, 0, 0]);
    let text = value().as_str().as_bytes().to_vec();
    assert_eq!(&delete[at + 11..at + 11 + text.len()], &text[..]);
}

#[tokio::test]
async fn two_values_at_one_name_are_two_additions() {
    let server = honest();
    let provider = provider(&server);
    let other = TxtValue::from_key_authorization("token.other");

    provider.present(&zone(), &name(), &value()).await.unwrap();
    provider.present(&zone(), &name(), &other).await.unwrap();

    let sent = server.seen();
    assert_eq!(sent.len(), 2);
    for message in &sent {
        // No prerequisite section: nothing says the name is free or taken.
        assert_eq!(&message[6..8], &[0, 0]);
    }
}

#[tokio::test]
async fn a_zone_the_server_is_not_set_up_for_is_never_asked() {
    let server = honest();
    let provider = provider(&server);
    let other = ZoneName::parse("example.net").unwrap();
    let inside = RecordName::challenge("example.net").unwrap();

    let error = provider
        .present(&other, &inside, &value())
        .await
        .unwrap_err();

    assert_eq!(error, DnsError::ZoneNotFound);
    assert!(server.seen().is_empty(), "{:?}", server.seen());
}

#[tokio::test]
async fn a_name_outside_the_zone_is_never_asked() {
    let server = honest();
    let provider = provider(&server);
    let outside = RecordName::challenge("example.org").unwrap();

    let error = provider
        .present(&zone(), &outside, &value())
        .await
        .unwrap_err();

    assert_eq!(error, DnsError::ZoneNotFound);
    assert!(server.seen().is_empty(), "{:?}", server.seen());
}

#[tokio::test]
async fn the_zones_are_the_configured_ones() {
    let server = honest();

    let zones = provider(&server).zones().await.unwrap();

    let zones: Vec<_> = zones.iter().map(ZoneName::as_str).collect();
    assert_eq!(zones, ["example.com", "example.org"]);
}

#[tokio::test]
async fn an_unsigned_answer_is_not_believed() {
    let server = Server::new(|request| {
        // A NOERROR that any host on the path could forge.
        let mut forged = request[..12].to_vec();
        forged[2] = 0xA8;
        forged[3] = 0;
        forged[4..12].copy_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0]);
        Ok(forged)
    });

    let error = provider(&server)
        .present(&zone(), &name(), &value())
        .await
        .unwrap_err();

    assert_eq!(error, DnsError::Auth);
}

#[tokio::test]
async fn an_answer_signed_with_another_key_is_not_believed() {
    let server = Server::new(|request| Ok(answer(request, 0, &[2; 32], NOW)));

    let error = provider(&server)
        .present(&zone(), &name(), &value())
        .await
        .unwrap_err();

    assert_eq!(error, DnsError::Auth);
}

#[tokio::test]
async fn an_answer_signed_far_from_now_is_not_believed() {
    for time in [NOW - 301, NOW + 301] {
        let server = Server::new(move |request| Ok(answer(request, 0, KEY, time)));

        let error = provider(&server)
            .present(&zone(), &name(), &value())
            .await
            .unwrap_err();

        assert_eq!(error, DnsError::Auth, "{time}");
    }
    let server = Server::new(|request| Ok(answer(request, 0, KEY, NOW + 300)));
    assert!(
        provider(&server)
            .present(&zone(), &name(), &value())
            .await
            .is_ok(),
        "the edge of the fudge is inside"
    );
}

#[tokio::test]
async fn an_answer_to_another_request_is_not_believed() {
    let server = Server::new(|request| {
        let mut other = answer(request, 0, KEY, NOW);
        other[0] ^= 0xff;
        Ok(other)
    });

    let error = provider(&server)
        .present(&zone(), &name(), &value())
        .await
        .unwrap_err();

    assert_eq!(error, DnsError::Unavailable);
}

#[tokio::test]
async fn a_query_that_is_not_an_answer_is_not_believed() {
    let server = Server::new(|request| Ok(request.to_vec()));

    let error = provider(&server)
        .present(&zone(), &name(), &value())
        .await
        .unwrap_err();

    assert_eq!(error, DnsError::Unavailable);
}

#[tokio::test]
async fn response_codes_become_the_errors_of_the_provider() {
    for (rcode, expected) in [
        (2, DnsError::Unavailable),
        (5, DnsError::Auth),
        (9, DnsError::Auth),
        (10, DnsError::ZoneNotFound),
        (1, DnsError::Rejected),
        (4, DnsError::Rejected),
        (6, DnsError::Rejected),
    ] {
        let error = provider(&failing(rcode))
            .present(&zone(), &name(), &value())
            .await
            .unwrap_err();

        assert_eq!(error, expected, "rcode {rcode}");
    }
}

#[tokio::test]
async fn a_server_that_cannot_be_reached_is_unavailable() {
    let server = Server::new(|_| Err(io::ErrorKind::ConnectionRefused.into()));

    let error = provider(&server)
        .present(&zone(), &name(), &value())
        .await
        .unwrap_err();

    assert_eq!(error, DnsError::Unavailable);
}

#[tokio::test]
async fn a_message_that_is_too_short_is_unavailable() {
    for length in [0, 5, 11] {
        let server = Server::new(move |_| Ok(vec![0; length]));

        let error = provider(&server)
            .present(&zone(), &name(), &value())
            .await
            .unwrap_err();

        assert_eq!(error, DnsError::Unavailable, "{length}");
    }
}

/// A signed NOERROR answer of exactly `size` bytes.
fn answer_of_size(request: &[u8], size: usize) -> Vec<u8> {
    let base = padded_answer(request, 0, KEY, NOW, 1).len();
    // One data byte is already in `base`; the record's own header is fixed.
    let pad = size.saturating_sub(base).saturating_add(1);
    let wire = padded_answer(request, 0, KEY, NOW, pad);
    assert_eq!(wire.len(), size);
    wire
}

#[tokio::test]
async fn an_answer_of_exactly_the_most_bytes_is_believed_and_one_more_is_not() {
    let server = Server::new(|request| Ok(answer_of_size(request, MESSAGE_MAX)));
    provider(&server)
        .present(&zone(), &name(), &value())
        .await
        .unwrap();

    let server = Server::new(|request| Ok(answer_of_size(request, MESSAGE_MAX + 1)));
    let error = provider(&server)
        .present(&zone(), &name(), &value())
        .await
        .unwrap_err();
    assert_eq!(error, DnsError::Unavailable);
}

#[tokio::test]
async fn an_answer_that_is_too_large_is_unavailable() {
    let server = Server::new(|_| Ok(vec![0; MESSAGE_MAX + 1]));

    let error = provider(&server)
        .present(&zone(), &name(), &value())
        .await
        .unwrap_err();

    assert_eq!(error, DnsError::Unavailable);
}

/// A transport that never answers.
struct Silent;

impl Transport for Silent {
    fn udp<'a>(&'a self, _: SocketAddr, _: &'a [u8]) -> BoxFuture<'a, io::Result<Vec<u8>>> {
        Box::pin(std::future::pending())
    }

    fn tcp<'a>(&'a self, _: SocketAddr, _: &'a [u8]) -> BoxFuture<'a, io::Result<Vec<u8>>> {
        Box::pin(std::future::pending())
    }
}

#[tokio::test(start_paused = true)]
async fn a_silent_server_is_unavailable_after_ten_seconds() {
    let provider = Rfc2136::with(&config(), SECRET, Arc::new(Silent), clock).unwrap();

    let error = provider
        .present(&zone(), &name(), &value())
        .await
        .unwrap_err();

    assert_eq!(error, DnsError::Unavailable);
}

#[tokio::test]
async fn a_handle_that_does_not_hold_a_name_is_refused() {
    let server = honest();
    let provider = provider(&server);

    for text in ["no-separator", "value@", "value@not a name"] {
        let handle = RecordHandle::new(text).unwrap();
        let error = provider.cleanup(&zone(), &handle).await.unwrap_err();
        assert_eq!(error, DnsError::Rejected, "{text}");
    }
    assert!(server.seen().is_empty(), "{:?}", server.seen());
}

#[tokio::test]
async fn a_name_that_does_not_fit_a_handle_is_refused_before_anything_is_sent() {
    let server = honest();
    let provider = provider(&server);
    let long = format!(
        "{}.{}.{}.example.com",
        "a".repeat(63),
        "b".repeat(63),
        "c".repeat(63)
    );
    let name = RecordName::challenge(&long).unwrap();

    let error = provider
        .present(&zone(), &name, &value())
        .await
        .unwrap_err();

    assert_eq!(error, DnsError::Rejected);
    assert!(server.seen().is_empty(), "{:?}", server.seen());
}

#[tokio::test]
async fn cleanup_in_a_zone_not_configured_is_refused() {
    let server = honest();
    let provider = provider(&server);
    let handle = RecordHandle::new(&format!("v@{}", name().as_str())).unwrap();
    let other = ZoneName::parse("example.net").unwrap();

    let error = provider.cleanup(&other, &handle).await.unwrap_err();

    assert_eq!(error, DnsError::ZoneNotFound);
    assert!(server.seen().is_empty(), "{:?}", server.seen());
}

// --- The setup ---------------------------------------------------------------

fn build(config: &str, secret: &str) -> Result<Rfc2136, BuildError> {
    Rfc2136::with(config, secret, Arc::new(Silent), clock)
}

#[test]
fn a_good_setup_builds_with_defaults() {
    let provider = build(
        r#"{"server":"203.0.113.5","key_name":"k","zones":["example.com"]}"#,
        SECRET,
    )
    .unwrap();

    assert_eq!(provider.server, "203.0.113.5:53".parse().unwrap());
    assert_eq!(provider.algorithm, Algorithm::Sha256);
}

#[test]
fn an_address_of_the_second_family_and_the_other_algorithms_build() {
    for algorithm in ["hmac-sha256", "HMAC-SHA384.", "hmac-sha512"] {
        let text = format!(
            r#"{{"server":"[2001:db8::1]:853","key_name":"k.example.com","algorithm":"{algorithm}","zones":["example.com"]}}"#
        );
        assert!(build(&text, SECRET).is_ok(), "{algorithm}");
    }
}

#[test]
fn a_setup_that_is_wrong_is_refused_without_naming_the_secret() {
    let bad = [
        // Not JSON, not an object, unknown field, missing fields.
        "",
        "[]",
        r#"{"server":"203.0.113.5","key_name":"k","zones":["example.com"],"extra":1}"#,
        r#"{"key_name":"k","zones":["example.com"]}"#,
        r#"{"server":"203.0.113.5","zones":["example.com"]}"#,
        r#"{"server":"203.0.113.5","key_name":"k"}"#,
        // A hostname instead of an address, a port out of range.
        r#"{"server":"ns.example.com","key_name":"k","zones":["example.com"]}"#,
        r#"{"server":"203.0.113.5:70000","key_name":"k","zones":["example.com"]}"#,
        // Algorithms that are not offered.
        r#"{"server":"203.0.113.5","key_name":"k","algorithm":"hmac-md5","zones":["example.com"]}"#,
        r#"{"server":"203.0.113.5","key_name":"k","algorithm":"hmac-sha1","zones":["example.com"]}"#,
        // Names that are not names, no zone, a zone with one label.
        r#"{"server":"203.0.113.5","key_name":"a b","zones":["example.com"]}"#,
        r#"{"server":"203.0.113.5","key_name":"","zones":["example.com"]}"#,
        r#"{"server":"203.0.113.5","key_name":"k","zones":[]}"#,
        r#"{"server":"203.0.113.5","key_name":"k","zones":["com"]}"#,
    ];
    for text in bad {
        let error = build(text, "c2VjcmV0LXNlY3JldC1zZWNyZXQtc2VjcmV0").err();
        let error = error.unwrap_or_else(|| panic!("{text} was accepted"));
        assert!(matches!(error, BuildError::Invalid(_)), "{text}");
        assert!(!error.to_string().contains("c2VjcmV0"), "{text}");
    }
}

#[test]
fn more_than_64_zones_are_refused() {
    let zones: Vec<String> = (0..65).map(|n| format!("\"z{n}.example.com\"")).collect();
    let text = format!(
        r#"{{"server":"203.0.113.5","key_name":"k","zones":[{}]}}"#,
        zones.join(",")
    );

    assert!(build(&text, SECRET).is_err());
    let text = text.replace(",\"z64.example.com\"", "");
    assert!(build(&text, SECRET).is_ok(), "64 are the most");
}

#[test]
fn the_secret_is_base64_of_16_to_128_bytes() {
    let config = config();
    let ok = |bytes: usize| {
        let text = "A".repeat(bytes.div_ceil(3) * 4);
        let decoded = b64::decode(&text).unwrap().len();
        (decoded, build(&config, &text).is_ok())
    };

    assert_eq!(ok(15), (15, false));
    assert_eq!(ok(16), (18, true));
    assert_eq!(ok(126), (126, true));
    assert_eq!(ok(129), (129, false));
    assert!(build(&config, "").is_err());
    assert!(build(&config, "not base64!").is_err());
}

#[test]
fn debug_never_shows_the_secret() {
    let provider = build(&config(), SECRET).unwrap();

    let text = format!("{provider:?}");

    assert!(text.contains("rakitra-key"));
    assert!(!text.contains("AQEB"));
    assert!(!text.to_lowercase().contains("secret"));
}

#[test]
fn the_system_clock_is_after_2023() {
    assert!(unix_seconds() > 1_700_000_000);
}

#[tokio::test]
async fn cleanup_of_a_name_outside_the_zone_is_refused() {
    let server = honest();
    let provider = provider(&server);
    let handle = RecordHandle::new("v@_acme-challenge.example.org").unwrap();

    let error = provider.cleanup(&zone(), &handle).await.unwrap_err();

    assert_eq!(error, DnsError::ZoneNotFound);
    assert!(server.seen().is_empty(), "{:?}", server.seen());
}

#[tokio::test]
async fn an_answer_that_is_not_a_response_to_this_update_is_unavailable() {
    // Each tweak breaks one of: same id, response bit, update opcode.
    let tweaks: [fn(&mut Vec<u8>); 3] = [
        |m| m[0] ^= 0xFF,
        |m| m[2] &= 0x7F,
        |m| m[2] = (m[2] & 0x87) | (4 << 3),
    ];
    for tweak in tweaks {
        let server = Server::new(move |request| {
            let mut message = answer(request, 0, KEY, NOW);
            tweak(&mut message);
            Ok(message)
        });

        let error = provider(&server)
            .present(&zone(), &name(), &value())
            .await
            .unwrap_err();

        assert_eq!(error, DnsError::Unavailable);
    }
}
