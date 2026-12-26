//! Decodes arbitrary bytes as a request to `rakitra-proxy` with the proxy's
//! own limits, and as the route table the proxy keeps on disk (ADR 0017).
//! Every table that decodes keeps its rules: at most `MAX_ROUTES` routes,
//! no two with the same host and path prefix, at most `MAX_UPSTREAMS`
//! upstreams each, and path prefixes that read back as themselves and match
//! themselves. Anything that decodes encodes and decodes back to itself.

#![no_main]

use std::collections::HashSet;

use libfuzzer_sys::fuzz_target;
use rakitra_ipc::Envelope;
use rakitra_ipc::proxy::{
    MAX_PATH_PREFIX_LEN, MAX_ROUTES, MAX_UPSTREAMS, PROXY_MAX_FRAME_LEN, PathPrefix,
    ProxyRequest, RouteTable, proxy_limits,
};

fn check(table: &RouteTable) {
    assert!(table.routes().len() <= MAX_ROUTES);
    let mut seen = HashSet::new();
    for route in table.routes() {
        assert!(seen.insert((route.host.clone(), route.path_prefix.clone())));
        let upstreams = route.upstreams.as_slice();
        assert!(upstreams.len() <= MAX_UPSTREAMS);
        assert_eq!(upstreams.iter().collect::<HashSet<_>>().len(), upstreams.len());

        let prefix = &route.path_prefix;
        let text = prefix.as_str();
        assert!(text.len() <= MAX_PATH_PREFIX_LEN);
        assert_eq!(text.parse::<PathPrefix>().as_ref(), Ok(prefix));
        assert!(!text.contains(['%', '?', '#']));
        // A prefix matches itself and, stripped, leaves the root path.
        assert_eq!(prefix.strip(text).as_deref(), Some("/"));
        assert_eq!(prefix.strip(&format!("{text}?q")).as_deref(), Some("/?q"));
        if !prefix.is_root() {
            assert_eq!(prefix.rest_of(&format!("{text}x")), None);
        }
    }
    let encoded = serde_json::to_vec(table).expect("a table encodes");
    let again: RouteTable = serde_json::from_slice(&encoded).expect("an encoded table decodes");
    assert_eq!(&again, table);
    assert!(again.same_routes(table));
}

fuzz_target!(|data: &[u8]| {
    if data.len() > PROXY_MAX_FRAME_LEN {
        return;
    }
    // The file the proxy keeps holds the table alone.
    if let Ok(table) = serde_json::from_slice::<RouteTable>(data) {
        check(&table);
    }
    let Ok(request) = Envelope::<ProxyRequest>::from_payload(data) else {
        return;
    };
    // Every variant is named, so a new request fails to build here until
    // this target is looked at again.
    match request.body() {
        ProxyRequest::ApplyRoutes(table) => check(table),
        // Certificates and challenges have a target of their own,
        // proxy_certificates.
        ProxyRequest::Status
        | ProxyRequest::Certificates(_)
        | ProxyRequest::PutCertificate(_)
        | ProxyRequest::Challenges(_) => {}
    }
    let payload = request
        .to_payload(proxy_limits())
        .expect("a decoded request encodes again");
    let again = Envelope::<ProxyRequest>::from_payload(&payload)
        .expect("an encoded request decodes again");
    assert_eq!(again, request);
});
