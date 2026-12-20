//! Decodes arbitrary bytes as a request about certificates or ACME
//! challenges to `rakitra-proxy`, with the proxy's own limits (ADR 0018,
//! ADR 0019). Every challenge list has at most `MAX_CHALLENGES` entries, one
//! of each kind for a name, and tokens that fit a URL path. Every list that
//! decodes has at most `MAX_CERTIFICATES` entries and names a domain once;
//! every certificate keeps to its lengths and never prints its key. No
//! domain's text, which is a file name in the proxy, can leave a directory.
//! Anything that decodes encodes and decodes back to itself.

#![no_main]

use std::collections::HashSet;

use libfuzzer_sys::fuzz_target;
use rakitra_core::DomainHost;
use rakitra_ipc::Envelope;
use rakitra_ipc::proxy::{
    CertificateList, Challenge, ChallengeList, MAX_CERTIFICATES, MAX_CHAIN_PEM_LEN, MAX_CHALLENGES,
    MAX_KEY_AUTHORIZATION_LEN, MAX_KEY_PEM_LEN, MAX_TOKEN_LEN, PROXY_MAX_FRAME_LEN, ProxyRequest,
    PutCertificate, proxy_limits,
};

fn check_challenges(list: &ChallengeList) {
    let entries = list.as_slice();
    assert!(entries.len() <= MAX_CHALLENGES);
    let mut seen = HashSet::new();
    for entry in entries {
        let kind = matches!(entry, Challenge::Http01 { .. });
        assert!(seen.insert((kind, entry.host())));
        match entry {
            Challenge::Http01 {
                token,
                key_authorization,
                ..
            } => {
                let (token, page) = (token.as_str(), key_authorization.as_str());
                assert!((1..=MAX_TOKEN_LEN).contains(&token.len()));
                assert!((1..=MAX_KEY_AUTHORIZATION_LEN).contains(&page.len()));
                // The token ends up in a URL path.
                assert!(token.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'));
                assert!(page.starts_with(&format!("{token}.")));
            }
            Challenge::TlsAlpn01 { chain, key, .. } => {
                assert!(chain.as_str().len() <= MAX_CHAIN_PEM_LEN);
                assert!(key.expose().len() <= MAX_KEY_PEM_LEN);
                assert_eq!(format!("{key:?}"), "KeyPem(redacted)");
            }
        }
    }
}

fn check_host(host: &DomainHost) {
    let name = host.to_string();
    assert!(!name.is_empty() && name.len() <= 255);
    assert!(!name.starts_with('.') && !name.contains(['/', '\\', '\0']));
    assert_eq!(name.parse::<DomainHost>().as_ref(), Ok(host));
}

fn check_list(list: &CertificateList) {
    let entries = list.as_slice();
    assert!(entries.len() <= MAX_CERTIFICATES);
    let hosts: HashSet<_> = entries.iter().map(|entry| &entry.host).collect();
    assert_eq!(hosts.len(), entries.len());
    hosts.into_iter().for_each(check_host);
}

fn check_put(put: &PutCertificate) {
    check_host(&put.host);
    assert!(put.chain.as_str().len() <= MAX_CHAIN_PEM_LEN);
    assert!(put.key.expose().len() <= MAX_KEY_PEM_LEN);
    let printed = format!("{:?}", put.key);
    assert_eq!(printed, "KeyPem(redacted)");
}

fuzz_target!(|data: &[u8]| {
    if data.len() > PROXY_MAX_FRAME_LEN {
        return;
    }
    let Ok(request) = Envelope::<ProxyRequest>::from_payload(data) else {
        return;
    };
    match request.body() {
        ProxyRequest::Certificates(list) => check_list(list),
        ProxyRequest::PutCertificate(put) => check_put(put),
        ProxyRequest::Challenges(list) => check_challenges(list),
        // The route tables have a target of their own, proxy_routes.
        ProxyRequest::ApplyRoutes(_) | ProxyRequest::Status => return,
    }
    let payload = request
        .to_payload(proxy_limits())
        .expect("a decoded request encodes again");
    let again = Envelope::<ProxyRequest>::from_payload(&payload)
        .expect("an encoded request decodes again");
    assert_eq!(again, request);
});
