//! How many of the places for reading a body one client may hold.
//!
//! Webhooks and joins come from anyone, and each has only a few places, so
//! one client that sends its bodies slowly must not take all of them. A
//! client is an IPv4 address or an IPv6 /64.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv6Addr};
use std::sync::{Arc, Mutex, PoisonError};

/// Places one client may hold at once.
pub(super) const PER_CLIENT: usize = 2;

/// The places each client holds now. An entry goes with its last place, so
/// the table is no larger than the places that exist.
#[derive(Debug, Default, Clone)]
pub(super) struct Places(Arc<Mutex<HashMap<IpAddr, usize>>>);

/// One place held by a client, free again when dropped.
#[derive(Debug)]
pub(super) struct Held {
    places: Places,
    client: IpAddr,
}

impl Places {
    /// A place for `client`, or `None` when it holds [`PER_CLIENT`].
    pub(super) fn take(&self, client: IpAddr) -> Option<Held> {
        let client = network(client);
        let mut table = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let held = table.entry(client).or_insert(0);
        if *held >= PER_CLIENT {
            return None;
        }
        *held = held.saturating_add(1);
        drop(table);
        Some(Held {
            places: self.clone(),
            client,
        })
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        let mut table = self.places.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(held) = table.get_mut(&self.client) {
            *held = held.saturating_sub(1);
            if *held == 0 {
                table.remove(&self.client);
            }
        }
    }
}

fn network(client: IpAddr) -> IpAddr {
    match client.to_canonical() {
        IpAddr::V6(v6) => IpAddr::V6(Ipv6Addr::from_bits(v6.to_bits() & !u128::from(u64::MAX))),
        v4 @ IpAddr::V4(_) => v4,
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::net::IpAddr;

    use super::Places;

    fn ip(text: &str) -> IpAddr {
        text.parse().unwrap()
    }

    #[test]
    fn a_client_holds_two_places_and_gets_one_back_when_it_lets_go() {
        let places = Places::default();

        let first = places.take(ip("192.0.2.1"));
        let second = places.take(ip("192.0.2.1"));

        assert!(first.is_some() && second.is_some());
        assert!(places.take(ip("192.0.2.1")).is_none());
        assert!(places.take(ip("192.0.2.2")).is_some(), "another client");
        drop(first);
        assert!(places.take(ip("192.0.2.1")).is_some());
        drop(second);
        assert!(places.0.lock().unwrap().is_empty(), "nothing is kept");
    }

    #[test]
    fn the_addresses_of_one_ipv6_network_share_their_places() {
        let places = Places::default();

        let _first = places.take(ip("2001:db8::1"));
        let _second = places.take(ip("2001:db8::2"));

        assert!(places.take(ip("2001:db8::ffff:1")).is_none());
        assert!(places.take(ip("2001:db8:0:1::1")).is_some());
    }

    #[test]
    fn a_mapped_ipv4_address_is_its_ipv4_one() {
        let places = Places::default();

        let _first = places.take(ip("::ffff:192.0.2.1"));
        let _second = places.take(ip("192.0.2.1"));

        assert!(places.take(ip("192.0.2.1")).is_none());
    }
}
