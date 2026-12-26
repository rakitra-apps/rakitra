//! A small DNS world for tests: a recursive resolver and authoritative
//! name servers, in memory, that can lag, lie, cut answers, or stay silent.

use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::Mutex;

use crate::wire::build;
use crate::{BoxFuture, RecordName, Resolve, Transport, TxtValue, ZoneName};

/// The address of the fake recursive resolver.
pub const RESOLVER: SocketAddr =
    SocketAddr::new(IpAddr::V4(std::net::Ipv4Addr::new(203, 0, 113, 53)), 53);

/// How one authoritative server misbehaves.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each flag is one independent way a fake server misbehaves; tests combine them freely"
)]
pub struct Behavior {
    /// Does not show the published records yet.
    pub lagging: bool,
    /// Answers without the AA flag, like a cache.
    pub not_authoritative: bool,
    /// Cuts UDP answers (TC set, no records); TCP is complete.
    pub truncate_udp: bool,
    /// Answers with bytes that are not DNS.
    pub garbage: bool,
    /// Never answers.
    pub silent: bool,
    /// Answers with another id than the query's.
    pub wrong_id: bool,
}

#[derive(Default)]
struct State {
    zones: Vec<(ZoneName, Vec<String>)>,
    hosts: HashMap<String, Vec<IpAddr>>,
    cnames: HashMap<String, String>,
    txt: Vec<(String, String)>,
    servers: HashMap<IpAddr, Behavior>,
    queries: Vec<(SocketAddr, String, u16, bool)>,
}

/// The fake world; it is both the [`Transport`] and the [`Resolve`] of a check.
#[derive(Default)]
pub struct FakeDns {
    state: Mutex<State>,
}

impl FakeDns {
    /// An empty world.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// A zone served by the given `(name server host, address)` pairs.
    pub fn add_zone(&self, zone: &ZoneName, servers: &[(&str, IpAddr)]) {
        let mut state = self.lock();
        let hosts = servers.iter().map(|(host, _)| (*host).to_owned()).collect();
        state.zones.push((zone.clone(), hosts));
        for (host, ip) in servers {
            state.hosts.entry((*host).to_owned()).or_default().push(*ip);
            state.servers.entry(*ip).or_default();
        }
    }

    /// Makes `name` an alias of `target`.
    pub fn add_cname(&self, name: &RecordName, target: &RecordName) {
        self.lock()
            .cnames
            .insert(name.as_str().to_owned(), target.as_str().to_owned());
    }

    /// Publishes a TXT record on every server that is not lagging.
    pub fn publish(&self, name: &RecordName, value: &TxtValue) {
        self.lock()
            .txt
            .push((name.as_str().to_owned(), value.as_str().to_owned()));
    }

    /// Removes one published TXT record.
    pub fn unpublish(&self, name: &RecordName, value: &TxtValue) {
        let key = (name.as_str().to_owned(), value.as_str().to_owned());
        let mut state = self.lock();
        if let Some(at) = state.txt.iter().position(|row| *row == key) {
            state.txt.remove(at);
        }
    }

    /// Sets how the server at `ip` behaves.
    pub fn behave(&self, ip: IpAddr, behavior: Behavior) {
        self.lock().servers.insert(ip, behavior);
    }

    /// Every query received, as `(server, name, type code, recursion desired)`.
    #[must_use]
    pub fn queries(&self) -> Vec<(SocketAddr, String, u16, bool)> {
        self.lock().queries.clone()
    }

    fn answer(&self, server: SocketAddr, query: &[u8], tcp: bool) -> Option<Vec<u8>> {
        let (id, rd, name, kind) = parse_query(query)?;
        let mut state = self.lock();
        state.queries.push((server, name.clone(), kind, rd));
        if server == RESOLVER {
            return Some(Self::recursive(&state, id, &name, kind));
        }
        let behavior = *state.servers.get(&server.ip())?;
        if behavior.silent {
            return None;
        }
        if behavior.garbage {
            return Some(vec![0xDE, 0xAD]);
        }
        let id = if behavior.wrong_id { id ^ 0xFFFF } else { id };
        // QR, plus AA unless the server answers like a cache; and the same
        // with TC, for an answer that was cut.
        let (flags, cut) = if behavior.not_authoritative {
            (0x8000_u16, 0x8200_u16)
        } else {
            (0x8400, 0x8600)
        };
        if behavior.truncate_udp && !tcp {
            return Some(reply(id, cut, &name, kind, &[], &[]));
        }
        let mut answers = Vec::new();
        if kind == 16 && !behavior.lagging {
            for (owner, value) in &state.txt {
                if *owner == name {
                    answers.push((owner.clone(), 16, build::txt(&[value])));
                }
            }
        }
        Some(reply(id, flags, &name, kind, &answers, &[]))
    }

    fn recursive(state: &State, id: u16, name: &str, kind: u16) -> Vec<u8> {
        let flags = 0x8180_u16;
        let zone = state
            .zones
            .iter()
            .filter(|(zone, _)| name == zone.as_str() || name.ends_with(&format!(".{zone}")))
            .max_by_key(|(zone, _)| zone.depth());
        let mut answers = Vec::new();
        let mut authority = Vec::new();
        match kind {
            5 => {
                if let Some(target) = state.cnames.get(name) {
                    let mut rdata = Vec::new();
                    build::name(&mut rdata, target);
                    answers.push((name.to_owned(), 5, rdata));
                }
            }
            6 => {
                if let Some((zone, hosts)) = zone {
                    let mut rdata = Vec::new();
                    build::name(
                        &mut rdata,
                        hosts.first().map_or("ns.invalid", String::as_str),
                    );
                    build::name(&mut rdata, "hostmaster.invalid");
                    rdata.extend_from_slice(&[0; 20]);
                    if name == zone.as_str() {
                        answers.push((zone.to_string(), 6, rdata));
                    } else {
                        authority.push((zone.to_string(), 6, rdata));
                    }
                }
            }
            2 => {
                if let Some((zone, hosts)) = zone.filter(|(zone, _)| name == zone.as_str()) {
                    for host in hosts {
                        let mut rdata = Vec::new();
                        build::name(&mut rdata, host);
                        answers.push((zone.to_string(), 2, rdata));
                    }
                }
            }
            _ => {}
        }
        let mut message = reply(id, flags, name, kind, &answers, &authority);
        if zone.is_none() && answers.is_empty() {
            // The name is outside every zone: NXDOMAIN, without a SOA.
            for low in message.iter_mut().skip(3).take(1) {
                *low |= 3;
            }
        }
        message
    }
}

pub(crate) fn parse_query(query: &[u8]) -> Option<(u16, bool, String, u16)> {
    let id = u16::from_be_bytes([*query.first()?, *query.get(1)?]);
    let rd = query.get(2)? & 1 != 0;
    let mut at = 12_usize;
    let mut name = String::new();
    loop {
        let len = usize::from(*query.get(at)?);
        at = at.checked_add(1)?;
        if len == 0 {
            break;
        }
        if !name.is_empty() {
            name.push('.');
        }
        let end = at.checked_add(len)?;
        name.push_str(std::str::from_utf8(query.get(at..end)?).ok()?);
        at = end;
    }
    let kind = u16::from_be_bytes([*query.get(at)?, *query.get(at.checked_add(1)?)?]);
    Some((id, rd, name, kind))
}

pub(crate) fn reply(
    id: u16,
    flags: u16,
    name: &str,
    kind: u16,
    answers: &[(String, u16, Vec<u8>)],
    authority: &[(String, u16, Vec<u8>)],
) -> Vec<u8> {
    let count = |rows: &[(String, u16, Vec<u8>)]| u16::try_from(rows.len()).unwrap_or(0);
    let mut out = build::header(id, flags, [1, count(answers), count(authority), 0]);
    build::question(&mut out, name, kind);
    for (owner, kind, rdata) in answers.iter().chain(authority) {
        build::record_at(&mut out, owner, *kind, rdata);
    }
    out
}

impl Transport for FakeDns {
    fn udp<'a>(
        &'a self,
        server: SocketAddr,
        query: &'a [u8],
    ) -> BoxFuture<'a, io::Result<Vec<u8>>> {
        let answer = self.answer(server, query, false);
        Box::pin(async move {
            match answer {
                Some(bytes) => Ok(bytes),
                None => std::future::pending().await,
            }
        })
    }

    fn tcp<'a>(
        &'a self,
        server: SocketAddr,
        query: &'a [u8],
    ) -> BoxFuture<'a, io::Result<Vec<u8>>> {
        let answer = self.answer(server, query, true);
        Box::pin(async move {
            match answer {
                Some(bytes) => Ok(bytes),
                None => std::future::pending().await,
            }
        })
    }
}

impl Resolve for FakeDns {
    fn addresses<'a>(&'a self, host: &'a str) -> BoxFuture<'a, io::Result<Vec<IpAddr>>> {
        let found = self.lock().hosts.get(host).cloned();
        Box::pin(async move { found.ok_or_else(|| io::ErrorKind::NotFound.into()) })
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use crate::Kind;
    use crate::wire::{Rcode, decode_response, encode_query};

    const NS: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(203, 0, 113, 1));

    fn world() -> FakeDns {
        let dns = FakeDns::new();
        dns.add_zone(
            &ZoneName::parse("example.com").unwrap(),
            &[("ns1.example.net", NS)],
        );
        dns
    }

    fn ask(dns: &FakeDns, server: SocketAddr, name: &str, kind: Kind) -> Vec<u8> {
        let query = encode_query(0x1234, &RecordName::parse(name).unwrap(), kind, false);
        dns.answer(server, &query, false).unwrap()
    }

    fn at(ip: IpAddr) -> SocketAddr {
        SocketAddr::new(ip, 53)
    }

    #[test]
    fn a_server_answers_with_the_query_id_and_the_authority_flag() {
        let dns = world();
        let wire = ask(&dns, at(NS), "example.com", Kind::Txt);
        assert_eq!(&wire[..2], &0x1234_u16.to_be_bytes());
        assert!(decode_response(&wire).unwrap().authoritative);
    }

    #[test]
    fn a_wrong_id_is_the_query_id_flipped() {
        let dns = world();
        dns.behave(
            NS,
            Behavior {
                wrong_id: true,
                ..Behavior::default()
            },
        );
        let wire = ask(&dns, at(NS), "example.com", Kind::Txt);
        assert_eq!(&wire[..2], &(!0x1234_u16).to_be_bytes());
    }

    #[test]
    fn a_cut_answer_has_the_tc_flag_on_udp_only_and_keeps_its_records() {
        let dns = world();
        let name = RecordName::parse("_acme-challenge.example.com").unwrap();
        dns.publish(
            &name,
            &TxtValue::parse("LPsIwTo7o8BoG0-vjCyGQGBWSVIPxI-i_X336eUOQZo").unwrap(),
        );
        dns.behave(
            NS,
            Behavior {
                truncate_udp: true,
                ..Behavior::default()
            },
        );
        let query = encode_query(1, &name, Kind::Txt, false);
        let udp = decode_response(&dns.answer(at(NS), &query, false).unwrap()).unwrap();
        assert!(udp.truncated && udp.authoritative && udp.answers.is_empty());
        let tcp = decode_response(&dns.answer(at(NS), &query, true).unwrap()).unwrap();
        assert!(!tcp.truncated);
        assert_eq!(tcp.answers.len(), 1);
        dns.behave(
            NS,
            Behavior {
                truncate_udp: true,
                not_authoritative: true,
                ..Behavior::default()
            },
        );
        let cache = decode_response(&dns.answer(at(NS), &query, false).unwrap()).unwrap();
        assert!(cache.truncated && !cache.authoritative);
    }

    #[test]
    fn a_cache_answers_without_the_authority_flag() {
        let dns = world();
        dns.behave(
            NS,
            Behavior {
                not_authoritative: true,
                ..Behavior::default()
            },
        );
        let wire = ask(&dns, at(NS), "example.com", Kind::Txt);
        assert!(!decode_response(&wire).unwrap().authoritative);
    }

    #[test]
    fn the_resolver_puts_the_soa_in_the_answer_at_the_apex_and_in_authority_below() {
        let dns = world();
        let apex = decode_response(&ask(&dns, RESOLVER, "example.com", Kind::Soa)).unwrap();
        assert_eq!(apex.answers.len(), 1);
        let below = decode_response(&ask(&dns, RESOLVER, "a.example.com", Kind::Soa)).unwrap();
        assert!(below.answers.is_empty(), "{:?}", below.answers);
        assert_eq!(below.authority.len(), 1);
    }

    #[test]
    fn a_name_in_a_zone_is_no_error_and_a_name_in_none_is_nxdomain() {
        let dns = world();
        let inside = decode_response(&ask(&dns, RESOLVER, "a.example.com", Kind::Txt)).unwrap();
        assert_eq!(inside.rcode, Rcode::NoError);
        let outside = decode_response(&ask(&dns, RESOLVER, "a.example.org", Kind::Txt)).unwrap();
        assert_eq!(outside.rcode, Rcode::NxDomain);
        // An alias outside every zone is an answer, not a missing name.
        dns.add_cname(
            &RecordName::parse("w.example.org").unwrap(),
            &RecordName::parse("t.example.com").unwrap(),
        );
        let alias = decode_response(&ask(&dns, RESOLVER, "w.example.org", Kind::Cname)).unwrap();
        assert_eq!(alias.rcode, Rcode::NoError);
    }
}
