//! Finding the route for a request (ADR 0017, "Pencocokan route").
//!
//! A table is indexed once, when it is put in use: routes by exact host and
//! by the base under a wildcard, each host's routes longest prefix first.
//! A request then costs one or two map lookups and a walk over that host's
//! prefixes.

use std::cmp::Reverse;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use rakitra_core::{DomainHost, Hostname};
use rakitra_ipc::proxy::{Route, RouteTable, Upstream};

/// One route in a host's list, with its round-robin position.
#[derive(Debug)]
struct Entry {
    /// Where the route sits in the table.
    at: usize,
    /// The length of the route's prefix, to sort by.
    prefix_len: usize,
    /// How many requests the route has had, for round robin.
    turns: AtomicUsize,
}

/// A table and its index. Map keys come from requests, so the maps keep
/// the standard `SipHash` hasher, which a client cannot flood.
#[derive(Debug)]
pub(crate) struct Router {
    table: Arc<RouteTable>,
    exact: HashMap<Box<str>, Vec<Entry>>,
    wildcard: HashMap<Box<str>, Vec<Entry>>,
}

/// The route a request goes to, the host its visitors are sent to instead,
/// and the upstream picked for it: none when the app has no live instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Found<'a> {
    pub(crate) route: &'a Route,
    pub(crate) redirect_to: Option<&'a Hostname>,
    pub(crate) upstream: Option<Upstream>,
}

impl Router {
    /// Indexes `table`.
    pub(crate) fn new(table: Arc<RouteTable>) -> Self {
        let mut exact: HashMap<Box<str>, Vec<Entry>> = HashMap::new();
        let mut wildcard: HashMap<Box<str>, Vec<Entry>> = HashMap::new();
        for (at, route) in table.routes().iter().enumerate() {
            let map = match route.host {
                DomainHost::Exact(_) => &mut exact,
                DomainHost::Wildcard(_) => &mut wildcard,
            };
            map.entry(route.host.hostname().as_str().into())
                .or_default()
                .push(Entry {
                    at,
                    prefix_len: route.path_prefix.as_str().len(),
                    turns: AtomicUsize::new(0),
                });
        }
        // Prefixes of one host are unique, and two of the same length never
        // both match one path, so longest first makes the first match the
        // longest whatever order the table had.
        for entries in exact.values_mut().chain(wildcard.values_mut()) {
            entries.sort_by_key(|entry| Reverse(entry.prefix_len));
        }
        Self {
            table,
            exact,
            wildcard,
        }
    }

    /// The table this router was built from.
    pub(crate) const fn table(&self) -> &Arc<RouteTable> {
        &self.table
    }

    /// The route for `host` and `path` (the request target as sent, query
    /// included), or `None` when there is none.
    ///
    /// An exact host wins over a wildcard: once the host has routes of its
    /// own, a wildcard over it is not looked at, even when none of the
    /// host's prefixes matches.
    pub(crate) fn find(&self, host: &Hostname, path: &str) -> Option<Found<'_>> {
        let host = host.as_str();
        let entries = self.exact.get(host).or_else(|| {
            let (_, base) = host.split_once('.')?;
            self.wildcard.get(base)
        })?;
        let routes = self.table.routes();
        let (route, entry) = entries
            .iter()
            .filter_map(|entry| routes.get(entry.at).map(|route| (route, entry)))
            .find(|(route, _)| route.path_prefix.rest_of(path).is_some())?;
        let upstreams = route.upstreams.as_slice();
        // No upstreams: no remainder, so none is picked.
        let upstream = entry
            .turns
            .fetch_add(1, Ordering::Relaxed)
            .checked_rem(upstreams.len())
            .and_then(|turn| upstreams.get(turn))
            .copied();
        Some(Found {
            route,
            redirect_to: self.table.redirect_target(route),
            upstream,
        })
    }
}

/// The hostname in a `Host` header: the port and a trailing dot dropped,
/// lowercased. `None` when what is left is not a hostname, an IP address
/// included: such a host has no route.
pub(crate) fn request_host(raw: &str) -> Option<Hostname> {
    let name = match raw.rsplit_once(':') {
        Some((name, port)) if port.bytes().all(|byte| byte.is_ascii_digit()) => name,
        Some(_) => return None,
        None => raw,
    };
    name.parse().ok()
}

/// The port in a `Host` header, if it names one that can exist.
pub(crate) fn request_port(raw: &str) -> Option<u16> {
    raw.rsplit_once(':')?.1.parse().ok()
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
pub(crate) mod tests {
    use proptest::prelude::*;

    use super::*;

    /// A route: host, prefix, whether the prefix is stripped, upstream ports.
    pub(crate) type Spec<'a> = (&'a str, &'a str, bool, &'a [u16]);

    /// A table of `specs`, at revision 1, all of one app, where the routes
    /// at the first places redirect to those at the second.
    pub(crate) fn redirecting(specs: &[Spec<'_>], redirects: &[(usize, u16)]) -> RouteTable {
        let mut table = serde_json::to_value(table_of(specs)).unwrap();
        let routes = table["routes"].as_array_mut().unwrap();
        for route in &mut *routes {
            route["app_id"] = "01890a5d-ac96-774b-bcce-b302099a0000".into();
        }
        for (from, to) in redirects {
            routes[*from]["redirect_to"] = (*to).into();
        }
        serde_json::from_str(&table.to_string()).unwrap()
    }

    /// A table of `specs`, at revision 1.
    pub(crate) fn table_of(specs: &[Spec<'_>]) -> RouteTable {
        let routes: Vec<String> = specs
            .iter()
            .enumerate()
            .map(|(at, (host, prefix, strip, ports))| {
                let upstreams: Vec<String> = ports
                    .iter()
                    .map(|port| format!(r#"{{"loopback":{port}}}"#))
                    .collect();
                format!(
                    r#"{{"app_id":"01890a5d-ac96-774b-bcce-b302099a{at:04x}","host":"{host}","path_prefix":"{prefix}","strip_prefix":{strip},"upstreams":[{}]}}"#,
                    upstreams.join(",")
                )
            })
            .collect();
        serde_json::from_str(&format!(
            r#"{{"revision":1,"routes":[{}]}}"#,
            routes.join(",")
        ))
        .unwrap()
    }

    fn router(specs: &[Spec<'_>]) -> Router {
        Router::new(Arc::new(table_of(specs)))
    }

    /// The host and prefix of the route found, as written in the table.
    fn found(router: &Router, host: &str, path: &str) -> Option<(String, String)> {
        let host = request_host(host)?;
        router.find(&host, path).map(|found| {
            (
                found.route.host.to_string(),
                found.route.path_prefix.to_string(),
            )
        })
    }

    fn pair(host: &str, prefix: &str) -> (String, String) {
        (host.to_owned(), prefix.to_owned())
    }

    fn port(found: Option<Found<'_>>) -> Option<u16> {
        match found?.upstream? {
            Upstream::Loopback(port) => Some(port.get()),
            Upstream::Site(_) | Upstream::Panel => None,
        }
    }

    fn host(text: &str) -> Hostname {
        text.parse().unwrap()
    }

    #[test]
    fn an_exact_host_finds_its_route() {
        let router = router(&[("example.com", "/", false, &[20000])]);
        assert_eq!(
            found(&router, "example.com", "/"),
            Some(pair("example.com", "/"))
        );
        assert_eq!(found(&router, "other.example", "/"), None);
    }

    #[test]
    fn a_redirecting_route_is_found_with_the_host_it_redirects_to() {
        let router = Router::new(Arc::new(redirecting(
            &[
                ("www.example.com", "/", false, &[20000]),
                ("example.com", "/", false, &[20000]),
            ],
            &[(0, 1)],
        )));
        let to = |from: &str| router.find(&host(from), "/").unwrap().redirect_to.cloned();

        assert_eq!(to("www.example.com"), Some(host("example.com")));
        assert_eq!(to("example.com"), None);
    }

    #[test]
    fn the_port_a_trailing_dot_and_capitals_do_not_matter() {
        let router = router(&[("example.com", "/", false, &[20000])]);
        for raw in [
            "example.com:80",
            "example.com:8080",
            "example.com.",
            "example.com.:443",
            "EXAMPLE.Com",
            "example.com:",
        ] {
            assert_eq!(
                found(&router, raw, "/"),
                Some(pair("example.com", "/")),
                "{raw}"
            );
        }
    }

    #[test]
    fn a_host_that_is_no_hostname_has_no_route() {
        for raw in [
            "",
            ":80",
            "127.0.0.1",
            "127.0.0.1:80",
            "[::1]",
            "[::1]:80",
            "::1",
            "localhost",
            "example.com:http",
            "example.com:80:80",
            "exa mple.com",
            "*.example.com",
            "bücher.example",
        ] {
            assert_eq!(request_host(raw), None, "{raw}");
        }
    }

    #[test]
    fn a_wildcard_covers_exactly_one_more_label() {
        let router = router(&[("*.example.com", "/", false, &[20000])]);
        assert_eq!(
            found(&router, "a.example.com", "/"),
            Some(pair("*.example.com", "/"))
        );
        assert_eq!(found(&router, "example.com", "/"), None);
        assert_eq!(found(&router, "a.b.example.com", "/"), None);
        assert_eq!(found(&router, "aexample.com", "/"), None);
    }

    #[test]
    fn an_exact_host_wins_over_a_wildcard_whatever_the_order() {
        for specs in [
            [
                ("*.example.com", "/", false, &[20000][..]),
                ("a.example.com", "/", false, &[20001][..]),
            ],
            [
                ("a.example.com", "/", false, &[20001][..]),
                ("*.example.com", "/", false, &[20000][..]),
            ],
        ] {
            let router = router(&specs);
            assert_eq!(
                found(&router, "a.example.com", "/"),
                Some(pair("a.example.com", "/"))
            );
            assert_eq!(
                found(&router, "b.example.com", "/"),
                Some(pair("*.example.com", "/"))
            );
        }
    }

    #[test]
    fn an_exact_host_without_a_matching_prefix_does_not_fall_back_to_a_wildcard() {
        let router = router(&[
            ("*.example.com", "/", false, &[20000]),
            ("a.example.com", "/api", false, &[20001]),
        ]);
        assert_eq!(found(&router, "a.example.com", "/web"), None);
        assert_eq!(
            found(&router, "a.example.com", "/api/x"),
            Some(pair("a.example.com", "/api"))
        );
    }

    #[test]
    fn the_longest_prefix_at_a_segment_boundary_wins() {
        let router = router(&[
            ("example.com", "/", false, &[20000]),
            ("example.com", "/api", false, &[20001]),
            ("example.com", "/api/v1", false, &[20002]),
        ]);
        let cases = [
            ("/", "/"),
            ("/api", "/api"),
            ("/api/", "/api"),
            ("/api?x=1", "/api"),
            ("/api/v1", "/api/v1"),
            ("/api/v1/users", "/api/v1"),
            ("/api/v10", "/api"),
            ("/apix", "/"),
            ("/web", "/"),
        ];
        for (path, prefix) in cases {
            assert_eq!(
                found(&router, "example.com", path),
                Some(pair("example.com", prefix)),
                "{path}"
            );
        }
    }

    #[test]
    fn an_encoded_path_does_not_match_the_plain_prefix() {
        let router = router(&[
            ("example.com", "/", false, &[20000]),
            ("example.com", "/api", false, &[20001]),
        ]);
        assert_eq!(
            found(&router, "example.com", "/%61pi"),
            Some(pair("example.com", "/"))
        );
        assert_eq!(
            found(&router, "example.com", "/API"),
            Some(pair("example.com", "/"))
        );
    }

    #[test]
    fn a_target_that_is_no_path_has_no_route() {
        let router = router(&[("example.com", "/", false, &[20000])]);
        assert_eq!(found(&router, "example.com", "*"), None);
        assert_eq!(found(&router, "example.com", ""), None);
    }

    #[test]
    fn a_route_without_upstreams_is_found_without_one() {
        let router = router(&[("example.com", "/", false, &[])]);
        let found = router.find(&host("example.com"), "/").unwrap();
        assert_eq!(found.upstream, None);
    }

    #[test]
    fn upstreams_take_turns_per_route() {
        let router = router(&[
            ("example.com", "/", false, &[20000, 20001, 20002]),
            ("example.com", "/api", false, &[21000, 21001]),
        ]);
        let host = host("example.com");
        let ports: Vec<_> = (0..7).map(|_| port(router.find(&host, "/"))).collect();
        assert_eq!(
            ports,
            [20000, 20001, 20002, 20000, 20001, 20002, 20000].map(Some)
        );
        // The other route kept its own count.
        let ports: Vec<_> = (0..3).map(|_| port(router.find(&host, "/api"))).collect();
        assert_eq!(ports, [21000, 21001, 21000].map(Some));
    }

    #[test]
    fn a_router_keeps_its_table() {
        let router = router(&[("example.com", "/", false, &[20000])]);
        assert_eq!(router.table().revision(), 1);
        assert_eq!(router.table().routes().len(), 1);
    }

    #[test]
    fn an_empty_table_has_no_routes() {
        let router = router(&[]);
        assert_eq!(found(&router, "example.com", "/"), None);
    }

    const HOSTS: [&str; 5] = [
        "example.com",
        "*.example.com",
        "a.example.com",
        "b.a.example.com",
        "*.a.example.com",
    ];
    const PREFIXES: [&str; 5] = ["/", "/api", "/api/v1", "/apix", "/b"];
    const PATHS: [&str; 7] = ["/", "/api", "/api/v1/x", "/apix", "/b?c", "/bc", "/api/v10"];
    const ASKED: [&str; 5] = [
        "example.com",
        "a.example.com",
        "b.a.example.com",
        "c.example.com",
        "c.a.example.com",
    ];

    /// Every host and prefix pair the property test picks from.
    fn every_spec() -> Vec<Spec<'static>> {
        HOSTS
            .iter()
            .flat_map(|host| {
                PREFIXES
                    .iter()
                    .map(move |prefix| (*host, *prefix, false, &[20000][..]))
            })
            .collect()
    }

    proptest! {
        #[test]
        fn the_route_found_does_not_depend_on_the_order_of_the_table(
            (chosen, shuffled) in proptest::sample::subsequence(every_spec(), 0..=every_spec().len())
                .prop_flat_map(|chosen| (Just(chosen.clone()), Just(chosen).prop_shuffle()))
        ) {
            let first = router(&chosen);
            let second = router(&shuffled);
            for asked in ASKED {
                for path in PATHS {
                    prop_assert_eq!(found(&first, asked, path), found(&second, asked, path));
                }
            }
        }
    }

    #[test]
    fn the_port_of_a_host_header_is_read_only_if_it_can_exist() {
        for (raw, port) in [
            ("example.com:8080", Some(8080)),
            ("example.com:65535", Some(65535)),
            ("example.com", None),
            ("example.com:", None),
            ("example.com:65536", None),
            ("example.com:80x", None),
        ] {
            assert_eq!(request_port(raw), port, "{raw}");
        }
    }
}
