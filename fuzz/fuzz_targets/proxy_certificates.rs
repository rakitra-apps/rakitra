//! Decodes arbitrary bytes as a request about certificates to
//! `rakitra-proxy`, with the proxy's own limits (ADR 0018). Every list that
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
    CertificateList, MAX_CERTIFICATES, MAX_CHAIN_PEM_LEN, MAX_KEY_PEM_LEN, PROXY_MAX_FRAME_LEN,
    ProxyRequest, PutCertificate, proxy_limits,
};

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
