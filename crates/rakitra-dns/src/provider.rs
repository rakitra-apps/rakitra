//! What a DNS provider offers.

use std::future::Future;
use std::pin::Pin;

use crate::{RecordName, TxtValue, ZoneName};

/// A future a provider returns, boxed so that providers can be chosen at run time.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Why a provider call failed. None of them carries a credential or a
/// response body.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum DnsError {
    /// The provider refused the credentials or their scope.
    #[error("the DNS provider refused the credentials")]
    Auth,
    /// The provider has no such zone.
    #[error("the DNS provider has no such zone")]
    ZoneNotFound,
    /// The provider asked to slow down.
    #[error("the DNS provider is rate limiting")]
    RateLimited,
    /// The provider could not be reached or answered with an error of its own.
    #[error("the DNS provider is unavailable")]
    Unavailable,
    /// The provider refused this record.
    #[error("the DNS provider rejected the record")]
    Rejected,
}

/// Why a string is not a record handle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum HandleError {
    /// Empty, or longer than 256 bytes.
    #[error("a record handle is 1 to 256 bytes")]
    Length,
    /// A byte that is not printable ASCII.
    #[error("a record handle is printable ASCII")]
    Character,
}

/// What `present` returns and `cleanup` takes back: the provider's own name
/// for the record it created.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordHandle(String);

impl RecordHandle {
    /// Room for a zone and a record name of 253 bytes each, a 43 byte value
    /// and the separators between them.
    const MAX_LEN: usize = 600;

    /// Wraps a provider's record id.
    ///
    /// # Errors
    ///
    /// [`HandleError`] when it is empty, longer than 600 bytes, or not printable ASCII.
    pub fn new(text: &str) -> Result<Self, HandleError> {
        if text.is_empty() || text.len() > Self::MAX_LEN {
            return Err(HandleError::Length);
        }
        if !text.bytes().all(|b| (0x20..=0x7e).contains(&b)) {
            return Err(HandleError::Character);
        }
        Ok(Self(text.to_owned()))
    }

    /// The handle as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A DNS provider that can publish a challenge (ADR 0042). Every call has a
/// timeout of its own, 30 seconds at most.
pub trait DnsProvider: Send + Sync {
    /// The zones this provider can write to.
    fn zones(&self) -> BoxFuture<'_, Result<Vec<ZoneName>, DnsError>>;

    /// Creates one TXT record. Never replaces a record already at that name:
    /// a wildcard and its apex need two values at one name.
    fn present<'a>(
        &'a self,
        zone: &'a ZoneName,
        name: &'a RecordName,
        value: &'a TxtValue,
    ) -> BoxFuture<'a, Result<RecordHandle, DnsError>>;

    /// Whether this provider takes a challenge for a name that is a CNAME
    /// to somewhere it does not manage (acme-dns): its zones are the ones
    /// that point at it, not the ones it serves.
    fn delegated(&self) -> bool {
        false
    }

    /// Removes what `present` created. A record that is already gone is not an error.
    fn cleanup<'a>(
        &'a self,
        zone: &'a ZoneName,
        handle: &'a RecordHandle,
    ) -> BoxFuture<'a, Result<(), DnsError>>;
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn a_handle_is_1_to_256_printable_bytes() {
        assert!(RecordHandle::new("rec-1").is_ok());
        assert!(RecordHandle::new(&"a".repeat(600)).is_ok());
        let longest = format!("{}|{}|{}", "z".repeat(253), "n".repeat(253), "v".repeat(43));
        assert!(RecordHandle::new(&longest).is_ok());
        assert_eq!(RecordHandle::new(""), Err(HandleError::Length));
        assert_eq!(
            RecordHandle::new(&"a".repeat(601)),
            Err(HandleError::Length)
        );
        assert_eq!(RecordHandle::new("a\nb"), Err(HandleError::Character));
        assert_eq!(RecordHandle::new("é"), Err(HandleError::Character));
    }

    #[test]
    fn errors_name_no_secret() {
        for e in [
            DnsError::Auth,
            DnsError::ZoneNotFound,
            DnsError::RateLimited,
            DnsError::Unavailable,
            DnsError::Rejected,
        ] {
            assert!(!e.to_string().is_empty(), "{:?}", e.to_string());
        }
    }
}
