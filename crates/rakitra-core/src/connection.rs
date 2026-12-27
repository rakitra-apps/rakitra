//! A connection from one app to another, or to an address (ADR 0049).

use std::fmt;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::str::FromStr;

use crate::text::decimal;

/// The most connections one app may have.
pub const MAX_CONNECTIONS_PER_APP: usize = 16;

/// Ports an address may not name: those of app instances (20000 to 29999)
/// and of connections (30000 to 30999). Reaching another app goes through a
/// connection to that app, never around it.
const RAKITRA_PORTS: std::ops::RangeInclusive<u16> = 20_000..=30_999;

/// Why a value is not a connection port.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ParseConnectionPortError {
    /// A number outside 30000 to 30999.
    #[error("connection port must be between 30000 and 30999")]
    OutOfRange,
}

/// The fixed port of a connection, 30000 to 30999.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ConnectionPort(u16);

impl ConnectionPort {
    /// The lowest connection port.
    pub const MIN: Self = Self(30_000);
    /// The highest connection port.
    pub const MAX: Self = Self(30_999);

    /// The port number.
    #[must_use]
    pub const fn get(self) -> u16 {
        self.0
    }
}

impl TryFrom<u16> for ConnectionPort {
    type Error = ParseConnectionPortError;

    fn try_from(port: u16) -> Result<Self, Self::Error> {
        if (Self::MIN.0..=Self::MAX.0).contains(&port) {
            Ok(Self(port))
        } else {
            Err(ParseConnectionPortError::OutOfRange)
        }
    }
}

impl fmt::Display for ConnectionPort {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

impl serde::Serialize for ConnectionPort {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_u16(self.0)
    }
}

impl<'de> serde::Deserialize<'de> for ConnectionPort {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let port = u16::deserialize(deserializer)?;
        Self::try_from(port).map_err(serde::de::Error::custom)
    }
}

/// Why a string is not an address an app may connect to.
///
/// The messages never repeat the rejected input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ParseConnectionAddressError {
    /// Not an IPv4 address and a port, such as `127.0.0.1:5432`.
    #[error("address is not an IPv4 address and a port")]
    Malformed,
    /// Neither a loopback nor a private address.
    #[error("address must be loopback or private")]
    NotLocal,
    /// Port 0.
    #[error("port must not be 0")]
    PortZero,
    /// A port Rakitra gives to apps and connections.
    #[error("ports 20000 to 30999 belong to Rakitra")]
    RakitraPort,
}

/// An `ip:port` on loopback or on a private IPv4 network.
///
/// Link-local addresses, where cloud metadata services answer, and public
/// addresses are refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ConnectionAddress(SocketAddrV4);

impl ConnectionAddress {
    /// The address and port.
    #[must_use]
    pub const fn get(self) -> SocketAddrV4 {
        self.0
    }

    /// The IPv4 address.
    #[must_use]
    pub fn ip(self) -> Ipv4Addr {
        *self.0.ip()
    }

    /// The port.
    #[must_use]
    pub fn port(self) -> u16 {
        self.0.port()
    }
}

impl TryFrom<SocketAddrV4> for ConnectionAddress {
    type Error = ParseConnectionAddressError;

    fn try_from(address: SocketAddrV4) -> Result<Self, Self::Error> {
        let ip = address.ip();
        if !(ip.is_loopback() || ip.is_private()) {
            return Err(ParseConnectionAddressError::NotLocal);
        }
        match address.port() {
            0 => Err(ParseConnectionAddressError::PortZero),
            port if RAKITRA_PORTS.contains(&port) => Err(ParseConnectionAddressError::RakitraPort),
            _ => Ok(Self(address)),
        }
    }
}

impl FromStr for ConnectionAddress {
    type Err = ParseConnectionAddressError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let malformed = ParseConnectionAddressError::Malformed;
        let (ip, port) = text.rsplit_once(':').ok_or(malformed)?;
        let ip: Ipv4Addr = ip.parse().map_err(|_| malformed)?;
        let port = decimal(port).map_err(|_| malformed)?;
        let port = u16::try_from(port).map_err(|_| malformed)?;
        Self::try_from(SocketAddrV4::new(ip, port))
    }
}

impl serde::Serialize for ConnectionAddress {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> serde::Deserialize<'de> for ConnectionAddress {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

impl fmt::Display for ConnectionAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn a_connection_port_is_from_30000_to_30999() {
        for port in [30_000, 30_001, 30_999] {
            assert_eq!(
                ConnectionPort::try_from(port).map(ConnectionPort::get),
                Ok(port)
            );
        }
        for port in [0, 29_999, 31_000, 65_535] {
            assert_eq!(
                ConnectionPort::try_from(port),
                Err(ParseConnectionPortError::OutOfRange),
                "{port}"
            );
        }
        assert_eq!(ConnectionPort::MIN.to_string(), "30000");
        assert_eq!(ConnectionPort::MAX.get(), 30_999);
    }

    #[test]
    fn accepts_loopback_and_private_addresses() {
        let accepted = [
            "127.0.0.1:5432",
            "127.255.255.254:1",
            "10.0.0.1:80",
            "172.16.0.1:6379",
            "172.31.255.255:65535",
            "192.168.1.10:19999",
            "192.168.1.10:31000",
        ];
        for text in accepted {
            let address: ConnectionAddress = text.parse().unwrap();
            assert_eq!(address.to_string(), text);
            assert_eq!(format!("{}:{}", address.ip(), address.port()), text);
            assert_eq!(address.get().to_string(), text);
        }
    }

    #[test]
    fn refuses_other_addresses() {
        for text in [
            "0.0.0.0:80",
            "8.8.8.8:53",
            "169.254.169.254:80",
            "100.64.0.1:80",
            "172.32.0.1:80",
            "224.0.0.1:80",
            "255.255.255.255:80",
        ] {
            assert_eq!(
                text.parse::<ConnectionAddress>(),
                Err(ParseConnectionAddressError::NotLocal),
                "{text}"
            );
        }
        for port in [20_000, 25_000, 29_999, 30_000, 30_999] {
            assert_eq!(
                format!("127.0.0.1:{port}").parse::<ConnectionAddress>(),
                Err(ParseConnectionAddressError::RakitraPort),
                "{port}"
            );
        }
        assert_eq!(
            "127.0.0.1:0".parse::<ConnectionAddress>(),
            Err(ParseConnectionAddressError::PortZero)
        );
    }

    #[test]
    fn refuses_other_spellings() {
        for text in [
            "",
            "127.0.0.1",
            ":5432",
            "127.0.0.1:",
            "localhost:5432",
            "[::1]:5432",
            "::1:5432",
            "127.1:5432",
            "0127.0.0.1:5432",
            "127.0.0.1:05432",
            "127.0.0.1:+5432",
            "127.0.0.1:65536",
            " 127.0.0.1:5432",
            "127.0.0.1:5432 ",
            "127.0.0.1:5432\0",
        ] {
            assert_eq!(
                text.parse::<ConnectionAddress>(),
                Err(ParseConnectionAddressError::Malformed),
                "{text:?}"
            );
        }
    }

    proptest! {
        #[test]
        fn accepted_text_is_canonical(text in "[0-9.:]{0,22}|\\PC{0,22}") {
            if let Ok(address) = text.parse::<ConnectionAddress>() {
                prop_assert_eq!(address.to_string(), text);
            }
        }
    }
}
