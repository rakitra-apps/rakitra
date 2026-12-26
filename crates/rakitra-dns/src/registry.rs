//! Choosing the provider for a name.

use std::sync::Arc;

use crate::{DnsError, DnsProvider, RecordName, ZoneName};

/// The providers an operator has configured, in the order they were added.
#[derive(Default)]
pub struct Registry {
    providers: Vec<Arc<dyn DnsProvider>>,
}

impl Registry {
    /// A registry with no provider.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a provider. Of two providers with the same zone, the one added first wins.
    pub fn add(&mut self, provider: Arc<dyn DnsProvider>) {
        self.providers.push(provider);
    }

    /// Whether no provider is configured.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.providers.is_empty()
    }

    /// The deepest zone that contains `name` among the providers that take a
    /// delegated challenge (acme-dns), with its provider. A provider that
    /// fails to list its zones is skipped.
    pub async fn choose_delegated(
        &self,
        name: &RecordName,
    ) -> Option<(Arc<dyn DnsProvider>, ZoneName)> {
        let mut best: Option<(Arc<dyn DnsProvider>, ZoneName)> = None;
        for provider in self.providers.iter().filter(|p| p.delegated()) {
            let Ok(zones) = provider.zones().await else {
                continue;
            };
            for zone in zones.into_iter().filter(|zone| zone.contains(name)) {
                if best
                    .as_ref()
                    .is_none_or(|(_, held)| zone.depth() > held.depth())
                {
                    best = Some((Arc::clone(provider), zone));
                }
            }
        }
        best
    }

    /// The provider whose zone is the deepest one that contains `name`, and
    /// that zone. `Ok(None)` when no provider has a zone for the name.
    ///
    /// A provider that fails to list its zones is skipped, so one broken
    /// credential does not hide the others; if nothing matched and some
    /// provider failed, the first failure is returned, because the zone may
    /// well have been behind it.
    ///
    /// # Errors
    ///
    /// The first [`DnsError`] of a provider, when no provider matched.
    pub async fn choose(
        &self,
        name: &RecordName,
    ) -> Result<Option<(Arc<dyn DnsProvider>, ZoneName)>, DnsError> {
        let mut best: Option<(Arc<dyn DnsProvider>, ZoneName)> = None;
        let mut first_error = None;
        for provider in &self.providers {
            match provider.zones().await {
                Ok(zones) => {
                    for zone in zones.into_iter().filter(|zone| zone.contains(name)) {
                        if best
                            .as_ref()
                            .is_none_or(|(_, held)| zone.depth() > held.depth())
                        {
                            best = Some((Arc::clone(provider), zone));
                        }
                    }
                }
                Err(error) => {
                    first_error.get_or_insert(error);
                }
            }
        }
        match (best, first_error) {
            (Some(found), _) => Ok(Some(found)),
            (None, Some(error)) => Err(error),
            (None, None) => Ok(None),
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use crate::FakeProvider;

    fn name(text: &str) -> RecordName {
        RecordName::parse(text).unwrap()
    }

    fn provider(zones: &[&str]) -> Arc<FakeProvider> {
        Arc::new(FakeProvider::new(
            zones.iter().map(|z| ZoneName::parse(z).unwrap()).collect(),
        ))
    }

    fn delegating(zones: &[&str]) -> Arc<FakeProvider> {
        Arc::new(
            FakeProvider::new(zones.iter().map(|z| ZoneName::parse(z).unwrap()).collect())
                .delegating(),
        )
    }

    #[tokio::test]
    async fn only_a_provider_that_takes_delegations_is_chosen_for_one() {
        let mut registry = Registry::new();
        registry.add(provider(&["example.com"]));
        let target = name("_acme-challenge.example.com");
        assert!(registry.choose_delegated(&target).await.is_none());

        let failing = delegating(&["example.com"]);
        failing.fail_zones(DnsError::Unavailable);
        registry.add(failing);
        assert!(registry.choose_delegated(&target).await.is_none());

        registry.add(delegating(&["example.com", "sub.example.com"]));
        // A shallower zone found later does not replace a deeper one.
        registry.add(delegating(&["sub.example.com", "example.com"]));
        let (_, zone) = registry.choose_delegated(&target).await.unwrap();
        assert_eq!(zone.as_str(), "example.com");
        let (_, zone) = registry
            .choose_delegated(&name("_acme-challenge.x.sub.example.com"))
            .await
            .unwrap();
        assert_eq!(zone.as_str(), "sub.example.com");
        assert!(
            registry
                .choose_delegated(&name("_acme-challenge.example.org"))
                .await
                .is_none()
        );
    }

    #[tokio::test]
    async fn an_empty_registry_finds_nothing() {
        let registry = Registry::new();
        assert!(registry.is_empty());
        assert_eq!(
            registry
                .choose(&name("a.example.com"))
                .await
                .unwrap()
                .map(|c| c.1),
            None
        );
    }

    #[tokio::test]
    async fn the_deepest_zone_wins_inside_one_provider() {
        let mut registry = Registry::new();
        registry.add(provider(&["example.com", "sub.example.com"]));
        assert!(!registry.is_empty());
        let (_, zone) = registry
            .choose(&name("_acme-challenge.x.sub.example.com"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(zone.as_str(), "sub.example.com");
        let (_, zone) = registry
            .choose(&name("_acme-challenge.example.com"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(zone.as_str(), "example.com");
    }

    #[tokio::test]
    async fn the_deepest_zone_wins_across_providers() {
        let outer = provider(&["example.com"]);
        let inner = provider(&["sub.example.com"]);
        let mut registry = Registry::new();
        registry.add(outer);
        registry.add(inner.clone());
        let (chosen, zone) = registry
            .choose(&name("x.sub.example.com"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(zone.as_str(), "sub.example.com");
        // The chosen provider is the inner one: a record made through it shows there.
        let value = crate::TxtValue::from_key_authorization("k");
        chosen
            .present(&zone, &name("x.sub.example.com"), &value)
            .await
            .unwrap();
        assert_eq!(inner.records().len(), 1);
    }

    #[tokio::test]
    async fn the_first_provider_wins_a_tie() {
        let first = provider(&["example.com"]);
        let second = provider(&["example.com"]);
        let mut registry = Registry::new();
        registry.add(first.clone());
        registry.add(second.clone());
        let (chosen, zone) = registry
            .choose(&name("x.example.com"))
            .await
            .unwrap()
            .unwrap();
        let value = crate::TxtValue::from_key_authorization("k");
        chosen
            .present(&zone, &name("x.example.com"), &value)
            .await
            .unwrap();
        assert_eq!((first.records().len(), second.records().len()), (1, 0));
    }

    #[tokio::test]
    async fn a_zone_matches_whole_labels_only() {
        let mut registry = Registry::new();
        registry.add(provider(&["example.com"]));
        assert!(
            registry
                .choose(&name("badexample.com"))
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            registry
                .choose(&name("example.org"))
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn a_failing_provider_does_not_hide_the_others() {
        let broken = provider(&["example.com"]);
        broken.fail_zones(DnsError::Auth);
        let mut registry = Registry::new();
        registry.add(broken);
        registry.add(provider(&["example.com"]));
        assert!(
            registry
                .choose(&name("x.example.com"))
                .await
                .unwrap()
                .is_some()
        );
    }

    #[tokio::test]
    async fn with_no_match_the_first_failure_is_reported() {
        let broken = provider(&[]);
        broken.fail_zones(DnsError::Auth);
        let also_broken = provider(&[]);
        also_broken.fail_zones(DnsError::Unavailable);
        let mut registry = Registry::new();
        registry.add(broken);
        registry.add(also_broken);
        assert_eq!(
            registry.choose(&name("x.example.com")).await.err(),
            Some(DnsError::Auth)
        );
    }
}
