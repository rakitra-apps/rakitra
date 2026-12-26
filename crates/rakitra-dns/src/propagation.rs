//! Waiting until every authoritative name server shows the challenge (ADR 0042).
//!
//! A CA asks the zone's own name servers, without a cache, so this does the
//! same: it finds the zone and its name servers through a recursive
//! resolver, then asks each name server for the TXT record with recursion
//! off, and counts an answer only when the server says it is authoritative.

use std::collections::HashSet;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use tokio::task::JoinSet;
use tokio::time::{Instant, sleep, timeout};

use crate::wire::{Data, Rcode, Response};
use crate::{BoxFuture, Client, Kind, NameError, RecordName, Transport, TxtValue, ZoneName};

/// The most name servers asked for one zone.
const NAMESERVERS_MAX: usize = 16;

/// The most resolvers read from `resolv.conf`.
const RESOLVERS_MAX: usize = 3;

/// The longest chain of aliases followed.
const CNAME_HOPS: usize = 8;

/// How long turning a name server's name into addresses may take.
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(5);

/// Why the check could not finish.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PropagationError {
    /// No resolver is configured.
    #[error("no DNS resolver is configured")]
    NoResolver,
    /// No SOA record for the name or any parent of it.
    #[error("no zone holds the name")]
    ZoneNotFound,
    /// The zone has no name server with a usable address.
    #[error("the zone has no usable name server")]
    NoNameserver,
    /// The aliases loop or form a chain of more than 8.
    #[error("the aliases of the name loop or are too many")]
    CnameChain,
    /// The resolver did not answer, or answered with something unusable.
    #[error("the DNS resolver could not answer")]
    Unavailable,
    /// Some name server still did not show the record when time ran out.
    #[error("the name servers did not show the record in time")]
    Timeout,
}

/// Turns a name server's name into addresses, the way the system does.
pub trait Resolve: Send + Sync {
    /// The addresses of `host`.
    fn addresses<'a>(&'a self, host: &'a str) -> BoxFuture<'a, io::Result<Vec<IpAddr>>>;
}

/// The system resolver (`getaddrinfo`).
#[derive(Debug, Default, Clone, Copy)]
pub struct System;

impl Resolve for System {
    fn addresses<'a>(&'a self, host: &'a str) -> BoxFuture<'a, io::Result<Vec<IpAddr>>> {
        Box::pin(async move {
            let found = tokio::net::lookup_host((host, 0)).await?;
            Ok(found.map(|addr| addr.ip()).collect())
        })
    }
}

/// How often and how long the check polls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timing {
    /// The wait between two rounds.
    pub interval: Duration,
    /// The time after which the check gives up.
    pub deadline: Duration,
    /// The wait after every server agrees, before the CA is asked.
    pub settle: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            interval: Duration::from_secs(5),
            deadline: Duration::from_secs(120),
            settle: Duration::from_secs(2),
        }
    }
}

/// The check, with what it needs from the network.
pub struct Propagation {
    client: Client,
    resolve: Arc<dyn Resolve>,
    resolvers: Vec<SocketAddr>,
    port: u16,
    allow_private: bool,
    timing: Timing,
}

impl Propagation {
    /// A check that asks `resolvers` for zones, name servers and aliases,
    /// at most the first three.
    #[must_use]
    pub fn new(
        transport: Arc<dyn Transport>,
        resolve: Arc<dyn Resolve>,
        mut resolvers: Vec<SocketAddr>,
    ) -> Self {
        resolvers.truncate(RESOLVERS_MAX);
        Self {
            client: Client::new(transport),
            resolve,
            resolvers,
            port: 53,
            allow_private: false,
            timing: Timing::default(),
        }
    }

    /// Asks name servers on `port` instead of 53. For tests and the VM.
    #[must_use]
    pub fn with_port(mut self, port: u16) -> Self {
        self.port = port;
        self
    }

    /// Also asks name servers at private, loopback and link-local addresses.
    /// Off by default, so that DNS cannot point `rakitrad` at an internal
    /// network. For tests and the VM.
    #[must_use]
    pub fn allow_private(mut self) -> Self {
        self.allow_private = true;
        self
    }

    /// Sets the polling times.
    #[must_use]
    pub fn with_timing(mut self, timing: Timing) -> Self {
        self.timing = timing;
        self
    }

    /// Asks the resolvers in turn; the first usable answer wins.
    async fn recursive(&self, name: &RecordName, kind: Kind) -> Result<Response, PropagationError> {
        if self.resolvers.is_empty() {
            return Err(PropagationError::NoResolver);
        }
        for resolver in &self.resolvers {
            if let Ok(response) = self.client.ask(*resolver, name, kind, true).await
                && matches!(response.rcode, Rcode::NoError | Rcode::NxDomain)
            {
                return Ok(response);
            }
        }
        Err(PropagationError::Unavailable)
    }

    /// Where a CA looks for `name`'s challenge: the end of the chain of
    /// aliases of `name`, or `None` when `name` is not an alias. This is how
    /// a zone delegates its challenges (acme-dns, or a registrar without an API).
    ///
    /// # Errors
    ///
    /// [`PropagationError`] when the chain loops, is longer than 8, or the resolver fails.
    pub async fn cname_target(
        &self,
        name: &RecordName,
    ) -> Result<Option<RecordName>, PropagationError> {
        let mut seen = HashSet::from([name.clone()]);
        let mut current = name.clone();
        for _ in 0..CNAME_HOPS {
            let response = self.recursive(&current, Kind::Cname).await?;
            let target = response
                .answers
                .iter()
                .find_map(|record| match &record.data {
                    Data::Cname(target) if record.name == current.as_str() => Some(target.clone()),
                    _ => None,
                });
            let Some(target) = target else {
                return Ok((current != *name).then_some(current));
            };
            let next =
                RecordName::parse(&target).map_err(|_: NameError| PropagationError::Unavailable)?;
            if !seen.insert(next.clone()) {
                return Err(PropagationError::CnameChain);
            }
            current = next;
        }
        Err(PropagationError::CnameChain)
    }

    /// The zone that holds `name`: the owner of the nearest SOA at or above it.
    ///
    /// # Errors
    ///
    /// [`PropagationError::ZoneNotFound`] when no parent with two labels has one.
    pub async fn zone_of(&self, name: &RecordName) -> Result<ZoneName, PropagationError> {
        let mut current = name.as_str();
        loop {
            let asked = RecordName::parse(current).map_err(|_| PropagationError::ZoneNotFound)?;
            let response = self.recursive(&asked, Kind::Soa).await?;
            // The SOA is in the answer when the name is the apex, and in the
            // authority section when it is not (or does not exist).
            let owner = response
                .answers
                .iter()
                .chain(&response.authority)
                .find(|record| record.data == Data::Soa)
                .map(|record| record.name.as_str());
            if let Some(owner) = owner {
                return ZoneName::parse(owner).map_err(|_| PropagationError::ZoneNotFound);
            }
            match current.split_once('.') {
                Some((_, parent)) if parent.contains('.') => current = parent,
                _ => return Err(PropagationError::ZoneNotFound),
            }
        }
    }

    /// The addresses of the zone's name servers, up to 16, with private
    /// ones left out unless allowed.
    ///
    /// # Errors
    ///
    /// [`PropagationError::NoNameserver`] when none is left.
    pub async fn nameservers(&self, zone: &ZoneName) -> Result<Vec<SocketAddr>, PropagationError> {
        let apex = RecordName::parse(zone.as_str()).map_err(|_| PropagationError::ZoneNotFound)?;
        let response = self.recursive(&apex, Kind::Ns).await?;
        let mut found: Vec<SocketAddr> = Vec::new();
        for record in &response.answers {
            let Data::Ns(host) = &record.data else {
                continue;
            };
            if record.name != zone.as_str() {
                continue;
            }
            let Ok(Ok(ips)) = timeout(RESOLVE_TIMEOUT, self.resolve.addresses(host)).await else {
                continue;
            };
            for ip in ips {
                let addr = SocketAddr::new(ip, self.port);
                if (self.allow_private || !is_internal(ip))
                    && !found.contains(&addr)
                    && found.len() < NAMESERVERS_MAX
                {
                    found.push(addr);
                }
            }
        }
        if found.is_empty() {
            return Err(PropagationError::NoNameserver);
        }
        Ok(found)
    }

    /// Asks every server once. True when all of them are authoritative and show `value`.
    async fn round(&self, servers: &[SocketAddr], name: &RecordName, value: &TxtValue) -> bool {
        let mut asks = JoinSet::new();
        for &server in servers {
            let client = self.client.clone();
            let (name, value) = (name.clone(), value.clone());
            asks.spawn(async move {
                client
                    .ask(server, &name, Kind::Txt, false)
                    .await
                    .is_ok_and(|response| shows(&response, &name, &value))
            });
        }
        let mut all = true;
        while let Some(done) = asks.join_next().await {
            all &= done.unwrap_or(false);
        }
        all
    }

    /// Waits until every name server of the zone of `name` is authoritative
    /// and shows `value` there, then for the settle time.
    ///
    /// # Errors
    ///
    /// [`PropagationError`] when the zone or its servers cannot be found, or
    /// the deadline passes first.
    pub async fn wait(&self, name: &RecordName, value: &TxtValue) -> Result<(), PropagationError> {
        let zone = self.zone_of(name).await?;
        let servers = self.nameservers(&zone).await?;
        let deadline = Instant::now()
            .checked_add(self.timing.deadline)
            .ok_or(PropagationError::Timeout)?;
        loop {
            if self.round(&servers, name, value).await {
                sleep(self.timing.settle).await;
                return Ok(());
            }
            if Instant::now()
                .checked_add(self.timing.interval)
                .is_none_or(|next| next > deadline)
            {
                return Err(PropagationError::Timeout);
            }
            sleep(self.timing.interval).await;
        }
    }
}

/// Whether a server shows the value, as its own authority.
fn shows(response: &Response, name: &RecordName, value: &TxtValue) -> bool {
    response.authoritative
        && response.rcode == Rcode::NoError
        && response.answers.iter().any(|record| {
            record.name == name.as_str()
                && matches!(&record.data, Data::Txt(text) if text == value.as_str())
        })
}

/// Whether an address is on a network that is not the public internet.
fn is_internal(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => internal_v4(ip),
        IpAddr::V6(ip) => internal_v6(ip),
    }
}

fn internal_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_multicast()
        // 0.0.0.0/8, "this network".
        || a == 0
        // 100.64.0.0/10, carrier-grade NAT.
        || (a == 100 && (64..=127).contains(&b))
        // 192.0.0.0/24, protocol assignments.
        || (a == 192 && b == 0 && c == 0)
        // 198.18.0.0/15, benchmarking.
        || (a == 198 && (18..=19).contains(&b))
        // 240.0.0.0/4, reserved.
        || a >= 240
}

fn internal_v6(ip: Ipv6Addr) -> bool {
    if let Some(mapped) = ip.to_ipv4_mapped() {
        return internal_v4(mapped);
    }
    let [first, second, third, fourth, fifth, sixth, seventh, eighth] = ip.segments();
    let embedded = |high: u16, low: u16| {
        let [a, b] = high.to_be_bytes();
        let [c, d] = low.to_be_bytes();
        internal_v4(Ipv4Addr::new(a, b, c, d))
    };
    ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        // fc00::/7 unique local, fe80::/10 link local.
        || first & 0xfe00 == 0xfc00
        || first & 0xffc0 == 0xfe80
        // 64:ff9b::/96 NAT64: the low 32 bits are an IPv4 address.
        || (first == 0x64 && second == 0xff9b && third == 0 && fourth == 0 && fifth == 0 && sixth == 0
            && embedded(seventh, eighth))
        // 64:ff9b:1::/48, local-use NAT64.
        || (first == 0x64 && second == 0xff9b && third == 1)
        // 2002::/16 6to4: the next 32 bits are an IPv4 address.
        || (first == 0x2002 && embedded(second, third))
        // 2001::/32 Teredo (a client behind a NAT), 2001:db8::/32 documentation.
        || (first == 0x2001 && (second == 0 || second == 0x0db8))
        // 100::/64, discard only.
        || (first == 0x100 && second == 0 && third == 0 && fourth == 0)
        // ::/96, IPv4-compatible (deprecated).
        || (first == 0 && second == 0 && third == 0 && fourth == 0 && fifth == 0 && sixth == 0)
}

/// The resolvers of a `resolv.conf`: its first three `nameserver` lines,
/// on port 53. Lines that are not addresses are skipped.
#[must_use]
pub fn parse_resolv_conf(text: &str) -> Vec<SocketAddr> {
    text.lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            (words.next() == Some("nameserver")).then_some(())?;
            // An IPv6 address may carry a zone (fe80::1%eth0), which is not accepted here.
            let ip: IpAddr = words.next()?.parse().ok()?;
            Some(SocketAddr::new(ip, 53))
        })
        .take(RESOLVERS_MAX)
        .collect()
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use crate::{Behavior, FakeDns, RESOLVER};

    const NS1: IpAddr = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 1));
    const NS2: IpAddr = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 2));

    fn name(text: &str) -> RecordName {
        RecordName::parse(text).unwrap()
    }

    fn value(text: &str) -> TxtValue {
        TxtValue::from_key_authorization(text)
    }

    fn world() -> Arc<FakeDns> {
        let dns = Arc::new(FakeDns::new());
        dns.add_zone(
            &ZoneName::parse("example.com").unwrap(),
            &[("ns1.example.net", NS1), ("ns2.example.net", NS2)],
        );
        dns
    }

    fn check(dns: &Arc<FakeDns>) -> Propagation {
        Propagation::new(dns.clone(), dns.clone(), vec![RESOLVER]).with_timing(Timing {
            interval: Duration::from_secs(5),
            deadline: Duration::from_secs(120),
            settle: Duration::from_secs(2),
        })
    }

    #[tokio::test]
    async fn the_zone_is_found_from_the_apex_and_from_below() {
        let dns = world();
        let check = check(&dns);
        for text in [
            "example.com",
            "_acme-challenge.example.com",
            "_acme-challenge.www.example.com",
        ] {
            assert_eq!(
                check.zone_of(&name(text)).await.unwrap().as_str(),
                "example.com",
                "{text}"
            );
        }
    }

    #[tokio::test]
    async fn a_name_outside_every_zone_has_no_zone() {
        let dns = world();
        let check = check(&dns);
        assert_eq!(
            check.zone_of(&name("_acme-challenge.example.org")).await,
            Err(PropagationError::ZoneNotFound)
        );
        assert_eq!(
            check.zone_of(&name("localhost")).await,
            Err(PropagationError::ZoneNotFound)
        );
    }

    #[tokio::test]
    async fn without_a_resolver_nothing_can_be_asked() {
        let dns = world();
        let check = Propagation::new(dns.clone(), dns.clone(), Vec::new());
        assert_eq!(
            check.zone_of(&name("example.com")).await,
            Err(PropagationError::NoResolver)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_resolver_that_is_silent_is_unavailable() {
        let dns = world();
        let silent: SocketAddr = "203.0.113.99:53".parse().unwrap();
        let check = Propagation::new(dns.clone(), dns.clone(), vec![silent]);
        assert_eq!(
            check.zone_of(&name("example.com")).await,
            Err(PropagationError::Unavailable)
        );
    }

    #[tokio::test]
    async fn the_second_resolver_answers_when_the_first_cannot() {
        let dns = world();
        let dead: SocketAddr = "203.0.113.98:53".parse().unwrap();
        let check = Propagation::new(dns.clone(), dns.clone(), vec![dead, RESOLVER]);
        // The first has no behavior in the fake world, so it does not answer at all.
        dns.behave(
            dead.ip(),
            Behavior {
                garbage: true,
                ..Behavior::default()
            },
        );
        assert_eq!(
            check.zone_of(&name("example.com")).await.unwrap().as_str(),
            "example.com"
        );
    }

    #[tokio::test]
    async fn at_most_three_resolvers_are_kept() {
        let dns = world();
        let many: Vec<SocketAddr> = (1..=5)
            .map(|n| format!("203.0.113.{n}:53").parse().unwrap())
            .collect();
        let check = Propagation::new(dns.clone(), dns, many);
        assert_eq!(check.resolvers.len(), 3);
    }

    #[tokio::test]
    async fn the_name_servers_of_a_zone_are_found_once_each() {
        let dns = world();
        let zone = ZoneName::parse("example.com").unwrap();
        let found = check(&dns).nameservers(&zone).await.unwrap();
        assert_eq!(
            found,
            vec![SocketAddr::new(NS1, 53), SocketAddr::new(NS2, 53)]
        );
        // The port is the one asked for.
        let found = check(&dns)
            .with_port(5353)
            .nameservers(&zone)
            .await
            .unwrap();
        assert_eq!(found.first().map(SocketAddr::port), Some(5353));
    }

    #[tokio::test]
    async fn internal_addresses_are_not_asked_unless_allowed() {
        let dns = Arc::new(FakeDns::new());
        let private: IpAddr = "10.0.0.1".parse().unwrap();
        dns.add_zone(
            &ZoneName::parse("example.com").unwrap(),
            &[("ns1.example.net", private), ("ns2.example.net", NS2)],
        );
        let zone = ZoneName::parse("example.com").unwrap();
        let found = check(&dns).nameservers(&zone).await.unwrap();
        assert_eq!(found, vec![SocketAddr::new(NS2, 53)]);
        let found = check(&dns)
            .allow_private()
            .nameservers(&zone)
            .await
            .unwrap();
        assert_eq!(found.len(), 2);

        let only = Arc::new(FakeDns::new());
        only.add_zone(&zone, &[("ns1.example.net", "127.0.0.1".parse().unwrap())]);
        assert_eq!(
            check(&only).nameservers(&zone).await,
            Err(PropagationError::NoNameserver)
        );
    }

    #[tokio::test]
    async fn a_name_server_that_does_not_resolve_is_skipped() {
        let dns = world();
        // ns3 is listed by the zone but has no address.
        dns.add_zone(&ZoneName::parse("example.org").unwrap(), &[]);
        let zone = ZoneName::parse("example.org").unwrap();
        assert_eq!(
            check(&dns).nameservers(&zone).await,
            Err(PropagationError::NoNameserver)
        );
    }

    #[tokio::test]
    async fn a_name_that_is_in_no_zone_is_looked_up_on_each_parent_but_not_the_top_label() {
        let dns = world();
        let outside = name("x.example.org");
        assert_eq!(
            check(&dns).zone_of(&outside).await,
            Err(PropagationError::ZoneNotFound)
        );
        let asked: Vec<String> = dns
            .queries()
            .into_iter()
            .filter(|(_, _, kind, _)| *kind == 6)
            .map(|(_, asked, _, _)| asked)
            .collect();
        assert_eq!(asked, ["x.example.org", "example.org"]);
    }

    #[tokio::test]
    async fn at_most_sixteen_name_servers_are_kept() {
        let dns = Arc::new(FakeDns::new());
        let hosts: Vec<(String, IpAddr)> = (1..=17_u8)
            .map(|n| {
                (
                    format!("ns{n}.example.net"),
                    IpAddr::V4(Ipv4Addr::new(203, 0, 113, n)),
                )
            })
            .collect();
        let servers: Vec<(&str, IpAddr)> = hosts
            .iter()
            .map(|(host, ip)| (host.as_str(), *ip))
            .collect();
        let zone = ZoneName::parse("example.com").unwrap();
        dns.add_zone(&zone, &servers);

        let found = check(&dns).nameservers(&zone).await.unwrap();

        assert_eq!(found.len(), 16);
    }

    /// A transport that answers every query with a CNAME owned by another
    /// name than the one asked about.
    struct Stranger;

    impl Transport for Stranger {
        fn udp<'a>(
            &'a self,
            _server: SocketAddr,
            query: &'a [u8],
        ) -> crate::BoxFuture<'a, std::io::Result<Vec<u8>>> {
            Box::pin(async move {
                let (id, _, asked, kind) = crate::fake_dns::parse_query(query).unwrap();
                let mut rdata = Vec::new();
                crate::wire::build::name(&mut rdata, "evil.example.net");
                let answers = [("other.example.com".to_owned(), 5_u16, rdata)];
                Ok(crate::fake_dns::reply(
                    id,
                    0x8180,
                    &asked,
                    kind,
                    &answers,
                    &[],
                ))
            })
        }

        fn tcp<'a>(
            &'a self,
            server: SocketAddr,
            query: &'a [u8],
        ) -> crate::BoxFuture<'a, std::io::Result<Vec<u8>>> {
            self.udp(server, query)
        }
    }

    #[tokio::test]
    async fn an_alias_of_another_name_is_not_the_alias_asked_about() {
        let dns = world();
        let check = Propagation::new(Arc::new(Stranger), dns, vec![RESOLVER]);
        assert_eq!(check.cname_target(&name("a.example.com")).await, Ok(None));
    }

    #[tokio::test]
    async fn no_alias_means_no_target() {
        let dns = world();
        assert_eq!(
            check(&dns)
                .cname_target(&name("_acme-challenge.example.com"))
                .await,
            Ok(None)
        );
    }

    #[tokio::test]
    async fn an_alias_is_followed_to_its_end() {
        let dns = world();
        dns.add_cname(
            &name("_acme-challenge.example.com"),
            &name("a.auth.example.net"),
        );
        dns.add_cname(&name("a.auth.example.net"), &name("b.auth.example.net"));
        let target = check(&dns)
            .cname_target(&name("_acme-challenge.example.com"))
            .await
            .unwrap();
        assert_eq!(target, Some(name("b.auth.example.net")));
    }

    #[tokio::test]
    async fn a_loop_of_aliases_is_refused() {
        let dns = world();
        dns.add_cname(&name("a.example.com"), &name("b.example.com"));
        dns.add_cname(&name("b.example.com"), &name("a.example.com"));
        assert_eq!(
            check(&dns).cname_target(&name("a.example.com")).await,
            Err(PropagationError::CnameChain)
        );
        dns.add_cname(&name("c.example.com"), &name("c.example.com"));
        assert_eq!(
            check(&dns).cname_target(&name("c.example.com")).await,
            Err(PropagationError::CnameChain)
        );
    }

    #[tokio::test]
    async fn eight_aliases_pass_and_nine_do_not() {
        let dns = world();
        let hop = |n: usize| name(&format!("h{n}.example.com"));
        for n in 0..8 {
            dns.add_cname(&hop(n), &hop(n + 1));
        }
        assert_eq!(
            check(&dns).cname_target(&hop(1)).await.unwrap(),
            Some(hop(8))
        );
        assert_eq!(
            check(&dns).cname_target(&hop(0)).await,
            Err(PropagationError::CnameChain)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn every_server_showing_the_value_ends_the_wait() {
        let dns = world();
        let (n, v) = (name("_acme-challenge.example.com"), value("k"));
        dns.publish(&n, &v);
        check(&dns).wait(&n, &v).await.unwrap();
        // The servers were asked without recursion, and the resolver with it.
        let queries = dns.queries();
        assert!(
            queries
                .iter()
                .filter(|q| q.0.ip() == NS1 || q.0.ip() == NS2)
                .all(|q| !q.3)
        );
        assert!(queries.iter().filter(|q| q.0 == RESOLVER).all(|q| q.3));
        assert!(queries.iter().any(|q| q.0.ip() == NS1 && q.2 == 16));
        assert!(queries.iter().any(|q| q.0.ip() == NS2 && q.2 == 16));
    }

    #[tokio::test(start_paused = true)]
    async fn a_lagging_server_makes_the_wait_time_out() {
        let dns = world();
        let (n, v) = (name("_acme-challenge.example.com"), value("k"));
        dns.publish(&n, &v);
        dns.behave(
            NS2,
            Behavior {
                lagging: true,
                ..Behavior::default()
            },
        );
        assert_eq!(
            check(&dns).wait(&n, &v).await,
            Err(PropagationError::Timeout)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_server_that_catches_up_ends_the_wait() {
        let dns = world();
        let (n, v) = (name("_acme-challenge.example.com"), value("k"));
        dns.publish(&n, &v);
        dns.behave(
            NS2,
            Behavior {
                lagging: true,
                ..Behavior::default()
            },
        );
        let later = dns.clone();
        tokio::spawn(async move {
            sleep(Duration::from_secs(7)).await;
            later.behave(NS2, Behavior::default());
        });
        check(&dns).wait(&n, &v).await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_server_that_is_not_authoritative_does_not_count() {
        let dns = world();
        let (n, v) = (name("_acme-challenge.example.com"), value("k"));
        dns.publish(&n, &v);
        dns.behave(
            NS1,
            Behavior {
                not_authoritative: true,
                ..Behavior::default()
            },
        );
        assert_eq!(
            check(&dns).wait(&n, &v).await,
            Err(PropagationError::Timeout)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_bad_server_does_not_count() {
        for behavior in [
            Behavior {
                garbage: true,
                ..Behavior::default()
            },
            Behavior {
                silent: true,
                ..Behavior::default()
            },
            Behavior {
                wrong_id: true,
                ..Behavior::default()
            },
        ] {
            let dns = world();
            let (n, v) = (name("_acme-challenge.example.com"), value("k"));
            dns.publish(&n, &v);
            dns.behave(NS2, behavior);
            assert_eq!(
                check(&dns).wait(&n, &v).await,
                Err(PropagationError::Timeout),
                "{behavior:?}"
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_cut_udp_answer_is_asked_again_over_tcp() {
        let dns = world();
        let (n, v) = (name("_acme-challenge.example.com"), value("k"));
        dns.publish(&n, &v);
        dns.behave(
            NS1,
            Behavior {
                truncate_udp: true,
                ..Behavior::default()
            },
        );
        check(&dns).wait(&n, &v).await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn another_value_at_the_name_is_not_the_one_waited_for() {
        let dns = world();
        let n = name("_acme-challenge.example.com");
        dns.publish(&n, &value("other"));
        assert_eq!(
            check(&dns).wait(&n, &value("k")).await,
            Err(PropagationError::Timeout)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn two_values_at_one_name_both_count() {
        let dns = world();
        let n = name("_acme-challenge.example.com");
        dns.publish(&n, &value("apex"));
        dns.publish(&n, &value("wild"));
        check(&dns).wait(&n, &value("apex")).await.unwrap();
        check(&dns).wait(&n, &value("wild")).await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn the_wait_ends_at_the_deadline_not_after() {
        let dns = world();
        let n = name("_acme-challenge.example.com");
        let start = Instant::now();
        let _ = check(&dns).wait(&n, &value("k")).await;
        // The last round is the one that starts exactly at the deadline.
        assert_eq!(Instant::now() - start, Duration::from_secs(120));
    }

    #[tokio::test(start_paused = true)]
    async fn a_provider_record_shows_in_the_world_until_cleaned_up() {
        let dns = world();
        let zone = ZoneName::parse("example.com").unwrap();
        let provider = crate::FakeProvider::with_dns(vec![zone.clone()], dns.clone());
        let (n, v) = (name("_acme-challenge.example.com"), value("k"));
        let handle = crate::DnsProvider::present(&provider, &zone, &n, &v)
            .await
            .unwrap();
        check(&dns).wait(&n, &v).await.unwrap();
        crate::DnsProvider::cleanup(&provider, &zone, &handle)
            .await
            .unwrap();
        assert_eq!(
            check(&dns).wait(&n, &v).await,
            Err(PropagationError::Timeout)
        );
    }

    #[test]
    fn resolv_conf_gives_the_first_three_nameservers() {
        let text = "# c\nsearch lan\nnameserver 127.0.0.53\nnameserver ::1\nnameserver fe80::1%eth0\nnameserver 9.9.9.9\nnameserver 1.1.1.1\nnameserver 8.8.8.8\noptions edns0\nnameserverx 4.4.4.4\n";
        let found = parse_resolv_conf(text);
        let want: Vec<SocketAddr> = ["127.0.0.53:53", "[::1]:53", "9.9.9.9:53"]
            .iter()
            .map(|s| s.parse().unwrap())
            .collect();
        assert_eq!(found, want);
        assert!(
            parse_resolv_conf("").is_empty(),
            "{:?}",
            parse_resolv_conf("")
        );
        assert!(
            parse_resolv_conf("nameserver").is_empty(),
            "{:?}",
            parse_resolv_conf("nameserver")
        );
    }

    #[test]
    fn internal_addresses_are_recognised() {
        for text in [
            "10.1.2.3",
            "172.16.0.1",
            "192.168.1.1",
            "127.0.0.1",
            "169.254.1.1",
            "0.0.0.0",
            "255.255.255.255",
            "224.0.0.1",
            "100.64.0.1",
            "100.127.255.255",
            "::1",
            "::",
            "ff02::1",
            "fc00::1",
            "fd12::1",
            "fe80::1",
            "::ffff:10.0.0.1",
            "::ffff:127.0.0.1",
            "0.1.2.3",
            "192.0.0.8",
            "198.18.0.1",
            "198.19.255.255",
            "240.0.0.1",
            "64:ff9b::a00:1",
            "64:ff9b::7f00:1",
            "64:ff9b:1::1",
            "2002:a00:1::1",
            "2002:7f00:1::",
            "2001::1",
            "2001:db8::1",
            "100::1",
            "::10.0.0.1",
        ] {
            assert!(is_internal(text.parse().unwrap()), "{text}");
        }
        for text in [
            "8.8.8.8",
            "203.0.113.1",
            "100.63.255.255",
            "100.128.0.1",
            "2001:4860:4860::8888",
            "::ffff:8.8.8.8",
            "fec0::1",
            "198.17.255.255",
            "198.20.0.0",
            "192.0.1.1",
            "64:ff9b::808:808",
            "2002:808:808::1",
            "2001:1::1",
            "100:0:0:1::1",
            "192.1.0.1",
            // Each segment that must be zero, one at a time.
            "64:ff9b:0:1::808:808",
            "64:ff9b:0:0:1::808:808",
            "64:ff9b:0:0:0:1:808:808",
            "64:ff9c::a00:1",
            "64:ff9b:2::1",
            "101::1",
            "100:1::1",
            "100:0:1::1",
            "0:1::1",
            "0:0:1::1",
            "0:0:0:1::1",
            "0:0:0:0:1::1",
        ] {
            assert!(!is_internal(text.parse().unwrap()), "{text}");
        }
    }

    /// A resolver that answers every question with the same records.
    struct Crafted(Vec<(String, u16, Vec<u8>)>);

    impl Crafted {
        fn respond(&self, query: &[u8]) -> Vec<u8> {
            let (id, _, name, kind) = crate::fake_dns::parse_query(query).unwrap();
            crate::fake_dns::reply(id, 0x8180, &name, kind, &self.0, &[])
        }
    }

    impl Transport for Crafted {
        fn udp<'a>(&'a self, _: SocketAddr, query: &'a [u8]) -> BoxFuture<'a, io::Result<Vec<u8>>> {
            let answer = self.respond(query);
            Box::pin(async move { Ok(answer) })
        }

        fn tcp<'a>(
            &'a self,
            server: SocketAddr,
            query: &'a [u8],
        ) -> BoxFuture<'a, io::Result<Vec<u8>>> {
            self.udp(server, query)
        }
    }

    fn ns(owner: &str, host: &str) -> (String, u16, Vec<u8>) {
        let mut rdata = Vec::new();
        crate::wire::build::name(&mut rdata, host);
        (owner.to_owned(), 2, rdata)
    }

    #[tokio::test]
    async fn only_resolvable_name_servers_of_the_zone_itself_count() {
        let dns = world();
        let answers = vec![
            (
                "example.com".to_owned(),
                16,
                crate::wire::build::txt(&["not a name server"]),
            ),
            ns("other.com", "ns1.example.net"),
            ns("example.com", "gone.example.net"),
            ns("example.com", "ns1.example.net"),
        ];
        let check = Propagation::new(Arc::new(Crafted(answers)), dns.clone(), vec![RESOLVER]);

        let found = check
            .nameservers(&ZoneName::parse("example.com").unwrap())
            .await;

        assert_eq!(found, Ok(vec![SocketAddr::new(NS1, 53)]));
    }

    #[tokio::test]
    async fn a_name_below_a_zone_has_no_name_servers_of_its_own() {
        let dns = world();

        let found = check(&dns)
            .nameservers(&ZoneName::parse("www.example.com").unwrap())
            .await;

        assert_eq!(found, Err(PropagationError::NoNameserver));
    }

    #[tokio::test]
    async fn the_system_resolver_reads_a_literal_address() {
        let found = System.addresses("127.0.0.1").await.unwrap();
        assert_eq!(found, vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]);
    }

    #[test]
    fn a_value_is_shown_only_by_an_authoritative_noerror_answer_for_the_name() {
        let name = RecordName::parse("_acme-challenge.example.com").unwrap();
        let value = TxtValue::from_key_authorization("token.thumbprint");
        let response = |authoritative: bool, rcode: Rcode, owner: &str, text: &str| Response {
            id: 1,
            authoritative,
            truncated: false,
            rcode,
            question: name.as_str().to_owned(),
            question_type: 16,
            answers: vec![crate::wire::Record {
                name: owner.to_owned(),
                data: Data::Txt(text.to_owned()),
            }],
            authority: Vec::new(),
        };
        let right = value.as_str();
        assert!(shows(
            &response(true, Rcode::NoError, name.as_str(), right),
            &name,
            &value
        ));
        assert!(!shows(
            &response(false, Rcode::NoError, name.as_str(), right),
            &name,
            &value
        ));
        assert!(!shows(
            &response(true, Rcode::NxDomain, name.as_str(), right),
            &name,
            &value
        ));
        assert!(!shows(
            &response(true, Rcode::NoError, "other.example.com", right),
            &name,
            &value
        ));
        assert!(!shows(
            &response(true, Rcode::NoError, name.as_str(), "wrong"),
            &name,
            &value
        ));
    }

    async fn ask(dns: &FakeDns, ip: IpAddr, text: &str, kind: Kind) -> Response {
        let query = crate::wire::encode_query(7, &name(text), kind, false);
        let raw = dns.tcp(SocketAddr::new(ip, 53), &query).await.unwrap();
        crate::wire::decode_response(&raw).unwrap()
    }

    #[tokio::test]
    async fn a_server_answers_only_for_what_it_holds() {
        let dns = world();
        let challenge = name("_acme-challenge.example.com");
        dns.unpublish(&challenge, &value("never published"));
        dns.publish(&challenge, &value("one"));
        dns.publish(&name("_acme-challenge.other.example.com"), &value("two"));

        let txt = ask(&dns, NS1, "_acme-challenge.example.com", Kind::Txt).await;
        assert_eq!(txt.answers.len(), 1);
        let none = ask(&dns, NS1, "_acme-challenge.www.example.com", Kind::Txt).await;
        assert_eq!(none.answers, []);
        let a = ask(&dns, NS1, "_acme-challenge.example.com", Kind::A).await;
        assert_eq!(a.answers, []);
        let below = ask(&dns, NS1, "www.example.com", Kind::Ns).await;
        assert_eq!(below.answers, []);
        dns.unpublish(&challenge, &value("one"));
        let gone = ask(&dns, NS1, "_acme-challenge.example.com", Kind::Txt).await;
        assert_eq!(gone.answers, []);
    }

    #[tokio::test(start_paused = true)]
    async fn a_resolver_that_is_silent_stops_every_question() {
        let dns = world();
        let silent: SocketAddr = "203.0.113.99:53".parse().unwrap();
        let check = Propagation::new(dns.clone(), dns.clone(), vec![silent]);
        let zone = ZoneName::parse("example.com").unwrap();
        let target = name("_acme-challenge.example.com");

        assert_eq!(
            check.cname_target(&target).await,
            Err(PropagationError::Unavailable)
        );
        assert_eq!(
            check.nameservers(&zone).await,
            Err(PropagationError::Unavailable)
        );
        assert_eq!(
            check.wait(&target, &value("v")).await,
            Err(PropagationError::Unavailable)
        );
    }
}
