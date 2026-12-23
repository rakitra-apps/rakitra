//! The universal provider: RFC 2136 dynamic updates signed with TSIG
//! (RFC 8945) against BIND, Knot, `PowerDNS` or any server that speaks them
//! (ADR 0042).

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use tokio::time::timeout;
use zeroize::Zeroizing;

use crate::tsig::{self, Algorithm};
use crate::wire::MESSAGE_MAX;
use crate::{
    BoxFuture, BuildError, DnsError, DnsProvider, RecordHandle, RecordName, Transport, TxtValue,
    ZoneName, b64,
};

/// How long one update waits for its answer.
const UPDATE_WAIT: Duration = Duration::from_secs(10);

/// The TTL of a challenge record, in seconds.
const TTL: u32 = 60;

/// TXT.
const TYPE_TXT: u16 = 16;

/// SOA, the type of the zone section of an update.
const TYPE_SOA: u16 = 6;

/// The update opcode, in the flags word.
const OPCODE_UPDATE: u16 = 5 << 11;

const CLASS_IN: u16 = 1;

/// The class that deletes one record (RFC 2136 section 2.5.4).
const CLASS_NONE: u16 = 254;

/// The shortest and longest secret, in bytes.
const SECRET_MIN: usize = 16;
const SECRET_MAX: usize = 128;

/// The most zones one server is set up for.
const ZONES_MAX: usize = 64;

/// What the `config` of an RFC 2136 provider holds.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    /// The server's address and port, such as `203.0.113.5:53`. The port
    /// is 53 when left out.
    server: String,
    /// The name of the TSIG key, as in the server's `key` statement.
    key_name: String,
    /// `hmac-sha256` (the default), `hmac-sha384` or `hmac-sha512`.
    #[serde(default)]
    algorithm: Option<String>,
    /// The zones the server accepts updates for.
    zones: Vec<String>,
}

/// A provider that updates a zone with RFC 2136.
pub struct Rfc2136 {
    server: SocketAddr,
    key_name: String,
    algorithm: Algorithm,
    secret: Zeroizing<Vec<u8>>,
    zones: Vec<ZoneName>,
    transport: Arc<dyn Transport>,
    clock: fn() -> u64,
}

impl std::fmt::Debug for Rfc2136 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Rfc2136")
            .field("server", &self.server)
            .field("key_name", &self.key_name)
            .finish_non_exhaustive()
    }
}

fn unix_seconds() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

impl Rfc2136 {
    /// The provider of a stored setup: `config` is a JSON object and
    /// `secret` the TSIG secret in base64.
    ///
    /// # Errors
    ///
    /// [`BuildError::Invalid`] for a config that does not parse, a key or
    /// zone name that is not a DNS name, an algorithm other than HMAC-SHA2,
    /// or a secret that is not base64 of 16 to 128 bytes.
    pub fn new(config: &str, secret: &str) -> Result<Self, BuildError> {
        Self::with(config, secret, Arc::new(crate::Network), unix_seconds)
    }

    /// [`Rfc2136::new`] with the transport and the clock chosen.
    ///
    /// # Errors
    ///
    /// As [`Rfc2136::new`].
    pub fn with(
        config: &str,
        secret: &str,
        transport: Arc<dyn Transport>,
        clock: fn() -> u64,
    ) -> Result<Self, BuildError> {
        let invalid = |what: &str| BuildError::Invalid(what.to_owned());
        let config: Config =
            serde_json::from_str(config).map_err(|_| invalid("the config is not valid"))?;
        let server = parse_server(&config.server).ok_or_else(|| invalid("the server address"))?;
        let key_name = RecordName::parse(config.key_name.trim_end_matches('.'))
            .map_err(|_| invalid("the key name"))?
            .as_str()
            .to_owned();
        let algorithm = match config.algorithm.as_deref() {
            None => Algorithm::Sha256,
            Some(text) => Algorithm::parse(text).ok_or_else(|| invalid("the algorithm"))?,
        };
        if config.zones.is_empty() || config.zones.len() > ZONES_MAX {
            return Err(invalid("the zones: 1 to 64 are needed"));
        }
        let zones = config
            .zones
            .iter()
            .map(|zone| ZoneName::parse(zone.trim_end_matches('.')))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| invalid("a zone name"))?;
        let secret = b64::decode(secret)
            .map(Zeroizing::new)
            .filter(|bytes| (SECRET_MIN..=SECRET_MAX).contains(&bytes.len()))
            .ok_or_else(|| invalid("the secret: base64 of 16 to 128 bytes"))?;
        Ok(Self {
            server,
            key_name,
            algorithm,
            secret,
            zones,
            transport,
            clock,
        })
    }

    /// Sends one update and reads the answer's outcome.
    async fn update(
        &self,
        zone: &ZoneName,
        name: &str,
        value: &str,
        add: bool,
    ) -> Result<(), DnsError> {
        let mut id = [0_u8; 2];
        getrandom::fill(&mut id).map_err(|_| DnsError::Unavailable)?;
        let id = u16::from_be_bytes(id);
        let message = encode_update(id, zone, name, value, add).ok_or(DnsError::Rejected)?;
        let now = (self.clock)();
        let (record, mac) = tsig::sign(&self.key_name, self.algorithm, &self.secret, &message, now)
            .ok_or(DnsError::Rejected)?;
        let mut wire = message;
        // ARCOUNT counts the TSIG record.
        if let Some(count) = wire.get_mut(10..12) {
            count.copy_from_slice(&1_u16.to_be_bytes());
        }
        wire.extend_from_slice(&record);
        // TCP: an update is not sent twice by a lost datagram.
        let answer = timeout(UPDATE_WAIT, self.transport.tcp(self.server, &wire))
            .await
            .map_err(|_| DnsError::Unavailable)?
            .map_err(|_| DnsError::Unavailable)?;
        if answer.len() > MESSAGE_MAX {
            return Err(DnsError::Unavailable);
        }
        self.outcome(&answer, id, &mac, now)
    }

    /// What the answer says, after it is shown to come from the server
    /// that holds the key.
    fn outcome(&self, answer: &[u8], id: u16, mac: &[u8], now: u64) -> Result<(), DnsError> {
        let header = answer.get(..12).ok_or(DnsError::Unavailable)?;
        let &[id0, id1, flags0, flags1, ..] = header else {
            return Err(DnsError::Unavailable);
        };
        let answered = u16::from_be_bytes([id0, id1]);
        let flags = u16::from_be_bytes([flags0, flags1]);
        if answered != id || flags & 0x8000 == 0 || (flags >> 11) & 0xF != 5 {
            return Err(DnsError::Unavailable);
        }
        match flags & 0xF {
            0 => {
                // Only a signed NOERROR is believed.
                if tsig::verify_answer(
                    answer,
                    &self.key_name,
                    self.algorithm,
                    &self.secret,
                    mac,
                    id,
                    now,
                ) {
                    Ok(())
                } else {
                    Err(DnsError::Auth)
                }
            }
            // SERVFAIL
            2 => Err(DnsError::Unavailable),
            // REFUSED, NOTAUTH
            5 | 9 => Err(DnsError::Auth),
            // NOTZONE
            10 => Err(DnsError::ZoneNotFound),
            _ => Err(DnsError::Rejected),
        }
    }
}

/// `203.0.113.5` or `203.0.113.5:5353` or `[2001:db8::1]:53`.
fn parse_server(text: &str) -> Option<SocketAddr> {
    text.parse::<SocketAddr>().ok().or_else(|| {
        text.parse::<std::net::IpAddr>()
            .ok()
            .map(|ip| SocketAddr::new(ip, 53))
    })
}

fn push_name(out: &mut Vec<u8>, name: &str) {
    tsig::name_wire(name, out);
}

/// An update that adds the TXT record `value` at `name`, or takes that
/// one value away. `None` for a value longer than one character-string.
fn encode_update(id: u16, zone: &ZoneName, name: &str, value: &str, add: bool) -> Option<Vec<u8>> {
    let text = value.as_bytes();
    let length = u8::try_from(text.len()).ok()?;
    let mut out = Vec::with_capacity(160);
    out.extend_from_slice(&id.to_be_bytes());
    out.extend_from_slice(&OPCODE_UPDATE.to_be_bytes());
    // One zone, no prerequisites, one update, no additional yet.
    for count in [1_u16, 0, 1, 0] {
        out.extend_from_slice(&count.to_be_bytes());
    }
    push_name(&mut out, zone.as_str());
    out.extend_from_slice(&TYPE_SOA.to_be_bytes());
    out.extend_from_slice(&CLASS_IN.to_be_bytes());
    push_name(&mut out, name);
    out.extend_from_slice(&TYPE_TXT.to_be_bytes());
    out.extend_from_slice(&(if add { CLASS_IN } else { CLASS_NONE }).to_be_bytes());
    out.extend_from_slice(&(if add { TTL } else { 0 }).to_be_bytes());
    out.extend_from_slice(&u16::from(length).checked_add(1)?.to_be_bytes());
    out.push(length);
    out.extend_from_slice(text);
    Some(out)
}

/// What a handle holds: the value, then the name it was added at.
fn handle(name: &RecordName, value: &TxtValue) -> Option<RecordHandle> {
    RecordHandle::new(&format!("{}@{}", value.as_str(), name.as_str())).ok()
}

fn split_handle(handle: &RecordHandle) -> Option<(&str, &str)> {
    handle.as_str().split_once('@')
}

impl DnsProvider for Rfc2136 {
    fn zones(&self) -> BoxFuture<'_, Result<Vec<ZoneName>, DnsError>> {
        Box::pin(async move { Ok(self.zones.clone()) })
    }

    fn present<'a>(
        &'a self,
        zone: &'a ZoneName,
        name: &'a RecordName,
        value: &'a TxtValue,
    ) -> BoxFuture<'a, Result<RecordHandle, DnsError>> {
        Box::pin(async move {
            if !self.zones.contains(zone) || !zone.contains(name) {
                return Err(DnsError::ZoneNotFound);
            }
            // The handle is all `cleanup` has to find the record again.
            let handle = handle(name, value).ok_or(DnsError::Rejected)?;
            self.update(zone, name.as_str(), value.as_str(), true)
                .await?;
            Ok(handle)
        })
    }

    fn cleanup<'a>(
        &'a self,
        zone: &'a ZoneName,
        handle: &'a RecordHandle,
    ) -> BoxFuture<'a, Result<(), DnsError>> {
        Box::pin(async move {
            let (value, name) = split_handle(handle).ok_or(DnsError::Rejected)?;
            let name = RecordName::parse(name).map_err(|_| DnsError::Rejected)?;
            if !self.zones.contains(zone) || !zone.contains(&name) {
                return Err(DnsError::ZoneNotFound);
            }
            self.update(zone, name.as_str(), value, false).await
        })
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
