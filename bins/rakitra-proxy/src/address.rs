//! How many connections one address may have open (ADR 0017, "Amandemen
//! 5.2b"), so one visitor cannot take every place.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv6Addr};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// The bits of an IPv6 address that its owner picks freely: providers hand
/// out a /64 or more.
const HOST_BITS: u32 = 64;

/// The open connections of each address.
#[derive(Debug)]
pub(crate) struct Addresses {
    max: usize,
    /// Only addresses with an open connection, so no more than there are
    /// connections.
    open: Mutex<HashMap<IpAddr, usize>>,
}

impl Addresses {
    pub(crate) fn new(max: usize) -> Self {
        Self {
            max,
            open: Mutex::default(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<IpAddr, usize>> {
        // A panic aborts the release build, so the lock is never poisoned
        // there; in tests the map inside is still whole.
        self.open.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A place for one more connection from `peer`, held until dropped;
    /// `None` when its address has them all.
    pub(crate) fn enter(self: &Arc<Self>, peer: IpAddr) -> Option<Place> {
        let address = owner(peer);
        let mut open = self.lock();
        let count = open.get(&address).copied().unwrap_or(0);
        if count >= self.max {
            return None;
        }
        open.insert(address, count.saturating_add(1));
        Some(Place {
            address,
            addresses: Arc::clone(self),
        })
    }
}

/// The address `peer` is counted as: itself, or its /64 for IPv6.
fn owner(peer: IpAddr) -> IpAddr {
    match peer {
        IpAddr::V4(_) => peer,
        IpAddr::V6(address) => {
            let network = address.to_bits() & (u128::MAX << HOST_BITS);
            IpAddr::V6(Ipv6Addr::from_bits(network))
        }
    }
}

/// One open connection of an address.
#[derive(Debug)]
pub(crate) struct Place {
    address: IpAddr,
    addresses: Arc<Addresses>,
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut open = self.addresses.lock();
        match open.get_mut(&self.address) {
            Some(count) if *count > 1 => *count = count.saturating_sub(1),
            _ => {
                open.remove(&self.address);
            }
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    fn ip(text: &str) -> IpAddr {
        text.parse().unwrap()
    }

    #[test]
    fn an_address_gets_its_places_and_no_more_until_one_is_left() {
        let addresses = Arc::new(Addresses::new(2));
        let first = addresses.enter(ip("192.0.2.1")).unwrap();
        let second = addresses.enter(ip("192.0.2.1")).unwrap();
        assert!(addresses.enter(ip("192.0.2.1")).is_none());
        // Its neighbour is someone else.
        let other = addresses.enter(ip("192.0.2.2")).unwrap();

        drop(first);
        let third = addresses.enter(ip("192.0.2.1")).unwrap();
        assert!(addresses.enter(ip("192.0.2.1")).is_none());

        drop((second, third, other));
        assert!(addresses.lock().is_empty());
    }

    #[test]
    fn an_ipv6_network_of_64_bits_counts_as_one_address() {
        let addresses = Arc::new(Addresses::new(1));
        let _place = addresses.enter(ip("2001:db8:0:1::1")).unwrap();

        assert!(
            addresses
                .enter(ip("2001:db8:0:1:ffff:ffff:ffff:ffff"))
                .is_none()
        );
        assert!(addresses.enter(ip("2001:db8:0:2::1")).is_some());
        assert!(addresses.enter(ip("2001:db8::1")).is_some());
    }

    #[test]
    fn without_places_nobody_enters() {
        let addresses = Arc::new(Addresses::new(0));

        assert!(addresses.enter(ip("192.0.2.1")).is_none());
        assert!(addresses.lock().is_empty());
    }
}
