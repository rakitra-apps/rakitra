//! An in-memory provider for tests.

use std::sync::{Arc, Mutex};

use crate::{
    BoxFuture, DnsError, DnsProvider, FakeDns, RecordHandle, RecordName, TxtValue, ZoneName,
};

#[derive(Default)]
struct State {
    next_id: u64,
    /// `(handle, zone, name, value)` of every live record.
    records: Vec<(RecordHandle, ZoneName, RecordName, TxtValue)>,
    zones_error: Option<DnsError>,
    present_error: Option<DnsError>,
    cleanup_error: Option<DnsError>,
    /// How many `cleanup` calls were made, failed or not.
    cleanups: usize,
}

/// A provider that keeps its records in memory and can be told to fail.
pub struct FakeProvider {
    zones: Vec<ZoneName>,
    dns: Option<Arc<FakeDns>>,
    delegated: bool,
    state: Mutex<State>,
}

impl FakeProvider {
    /// A provider that owns `zones`.
    #[must_use]
    pub fn new(zones: Vec<ZoneName>) -> Self {
        Self {
            zones,
            dns: None,
            delegated: false,
            state: Mutex::new(State::default()),
        }
    }

    /// A provider whose records also show in `dns`, as a real zone's would.
    #[must_use]
    pub fn with_dns(zones: Vec<ZoneName>, dns: Arc<FakeDns>) -> Self {
        Self {
            zones,
            dns: Some(dns),
            delegated: false,
            state: Mutex::new(State::default()),
        }
    }

    /// Makes it a provider that takes delegated challenges, as acme-dns
    /// does: it writes where it is told, whatever its zones are.
    #[must_use]
    pub fn delegating(mut self) -> Self {
        self.delegated = true;
        self
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The live records, as `(name, value)`.
    #[must_use]
    pub fn records(&self) -> Vec<(RecordName, TxtValue)> {
        self.lock()
            .records
            .iter()
            .map(|r| (r.2.clone(), r.3.clone()))
            .collect()
    }

    /// How many times `cleanup` was called.
    #[must_use]
    pub fn cleanups(&self) -> usize {
        self.lock().cleanups
    }

    /// Makes every `zones` call fail.
    pub fn fail_zones(&self, error: DnsError) {
        self.lock().zones_error = Some(error);
    }

    /// Makes every `present` call fail.
    pub fn fail_present(&self, error: DnsError) {
        self.lock().present_error = Some(error);
    }

    /// Makes every `cleanup` call fail.
    pub fn fail_cleanup(&self, error: DnsError) {
        self.lock().cleanup_error = Some(error);
    }
}

impl DnsProvider for FakeProvider {
    fn zones(&self) -> BoxFuture<'_, Result<Vec<ZoneName>, DnsError>> {
        let result = self
            .lock()
            .zones_error
            .map_or_else(|| Ok(self.zones.clone()), Err);
        Box::pin(async move { result })
    }

    fn delegated(&self) -> bool {
        self.delegated
    }

    fn present<'a>(
        &'a self,
        zone: &'a ZoneName,
        name: &'a RecordName,
        value: &'a TxtValue,
    ) -> BoxFuture<'a, Result<RecordHandle, DnsError>> {
        let result = (|| {
            let mut state = self.lock();
            if let Some(error) = state.present_error {
                return Err(error);
            }
            if !self.zones.contains(zone) || (!self.delegated && !zone.contains(name)) {
                return Err(DnsError::ZoneNotFound);
            }
            state.next_id = state.next_id.saturating_add(1);
            let handle = RecordHandle::new(&format!("fake-{}", state.next_id))
                .map_err(|_| DnsError::Rejected)?;
            state
                .records
                .push((handle.clone(), zone.clone(), name.clone(), value.clone()));
            if let Some(dns) = &self.dns {
                dns.publish(name, value);
            }
            Ok(handle)
        })();
        Box::pin(async move { result })
    }

    fn cleanup<'a>(
        &'a self,
        zone: &'a ZoneName,
        handle: &'a RecordHandle,
    ) -> BoxFuture<'a, Result<(), DnsError>> {
        let result = {
            let mut state = self.lock();
            state.cleanups = state.cleanups.saturating_add(1);
            if let Some(error) = state.cleanup_error {
                Err(error)
            } else {
                let (gone, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut state.records)
                    .into_iter()
                    .partition(|r| r.0 == *handle && r.1 == *zone);
                state.records = kept;
                if let Some(dns) = &self.dns {
                    for (_, _, name, value) in &gone {
                        dns.unpublish(name, value);
                    }
                }
                Ok(())
            }
        };
        Box::pin(async move { result })
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    fn zone() -> ZoneName {
        ZoneName::parse("example.com").unwrap()
    }

    fn name() -> RecordName {
        RecordName::challenge("example.com").unwrap()
    }

    #[tokio::test]
    async fn two_values_at_one_name_both_stay() {
        let fake = FakeProvider::new(vec![zone()]);
        let (a, b) = (
            TxtValue::from_key_authorization("a"),
            TxtValue::from_key_authorization("b"),
        );
        let first = fake.present(&zone(), &name(), &a).await.unwrap();
        let second = fake.present(&zone(), &name(), &b).await.unwrap();
        assert_ne!(first, second);
        assert_eq!(fake.records().len(), 2);
        fake.cleanup(&zone(), &first).await.unwrap();
        assert_eq!(fake.records(), vec![(name(), b)]);
    }

    #[tokio::test]
    async fn cleaning_up_twice_is_fine() {
        let fake = FakeProvider::new(vec![zone()]);
        let value = TxtValue::from_key_authorization("a");
        let handle = fake.present(&zone(), &name(), &value).await.unwrap();
        fake.cleanup(&zone(), &handle).await.unwrap();
        fake.cleanup(&zone(), &handle).await.unwrap();
        assert!(fake.records().is_empty(), "{:?}", fake.records());
        assert_eq!(fake.cleanups(), 2);
    }

    #[tokio::test]
    async fn a_record_outside_the_zone_is_refused() {
        let fake = FakeProvider::new(vec![zone()]);
        let value = TxtValue::from_key_authorization("a");
        let other = RecordName::challenge("example.org").unwrap();
        assert_eq!(
            fake.present(&zone(), &other, &value).await,
            Err(DnsError::ZoneNotFound)
        );
        let foreign = ZoneName::parse("example.org").unwrap();
        assert_eq!(
            fake.present(&foreign, &other, &value).await,
            Err(DnsError::ZoneNotFound)
        );
    }

    #[tokio::test]
    async fn failures_can_be_injected() {
        let fake = FakeProvider::new(vec![zone()]);
        let value = TxtValue::from_key_authorization("a");
        fake.fail_present(DnsError::RateLimited);
        assert_eq!(
            fake.present(&zone(), &name(), &value).await,
            Err(DnsError::RateLimited)
        );
        fake.fail_cleanup(DnsError::Unavailable);
        let handle = RecordHandle::new("x").unwrap();
        assert_eq!(
            fake.cleanup(&zone(), &handle).await,
            Err(DnsError::Unavailable)
        );
        fake.fail_zones(DnsError::Auth);
        assert_eq!(fake.zones().await, Err(DnsError::Auth));
    }
}
