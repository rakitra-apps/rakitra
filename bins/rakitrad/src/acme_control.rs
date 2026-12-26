//! Whether certificates are ordered, and from which CA. `rakitrad`'s flags
//! decide when `--acme-terms-agreed` is given; otherwise the agreement
//! stored by `PUT /v1/host/acme` does, and it takes effect without a
//! restart (ADR 0044).

use std::sync::Arc;

use rakitra_api::{AcmeCaName, AcmeStatus};
use rakitra_db::{AcmeCa, AcmeConsent};
use tokio::sync::watch;

use crate::{AcmeSettings, DEFAULT_ACME_DIRECTORY, STAGING_ACME_DIRECTORY};

/// What `consent` orders from.
fn settings_of(consent: &AcmeConsent) -> AcmeSettings {
    let directory = match consent.ca {
        AcmeCa::Production => DEFAULT_ACME_DIRECTORY,
        AcmeCa::Staging => STAGING_ACME_DIRECTORY,
    };
    AcmeSettings {
        directory: directory.to_owned(),
        email: consent.email.clone(),
        ca_file: None,
    }
}

/// The settings in force, shared by the API and the ordering task.
#[derive(Clone)]
pub(crate) struct AcmeControl {
    settings: Arc<watch::Sender<Option<AcmeSettings>>>,
    by_flag: bool,
    /// Whether there is a proxy to answer the CA.
    answerable: bool,
}

impl Default for AcmeControl {
    fn default() -> Self {
        Self::new(None, None, false)
    }
}

impl AcmeControl {
    /// The control for `flag`, the settings of the command line, and
    /// `stored`, the agreement in the database. `answerable` says whether
    /// there is a proxy to answer the CA.
    pub(crate) fn new(
        flag: Option<AcmeSettings>,
        stored: Option<&AcmeConsent>,
        answerable: bool,
    ) -> Self {
        let by_flag = flag.is_some();
        let settings = flag.or_else(|| stored.map(settings_of));
        Self {
            settings: Arc::new(watch::Sender::new(settings)),
            by_flag,
            answerable,
        }
    }

    /// Whether certificates are ordered.
    pub(crate) fn ordering(&self) -> bool {
        self.answerable && self.settings.borrow().is_some()
    }

    /// Whether the command line decides.
    pub(crate) const fn by_flag(&self) -> bool {
        self.by_flag
    }

    /// Orders what `consent` says from now on. Agreeing again to the same
    /// changes nothing, so a running order goes on.
    pub(crate) fn agree(&self, consent: &AcmeConsent) {
        let new = Some(settings_of(consent));
        self.settings.send_if_modified(|held| {
            let changed = *held != new;
            if changed {
                *held = new;
            }
            changed
        });
    }

    /// The settings in force and every change of them.
    pub(crate) fn subscribe(&self) -> watch::Receiver<Option<AcmeSettings>> {
        self.settings.subscribe()
    }

    /// What `GET /v1/host/acme` answers.
    pub(crate) fn status(&self) -> AcmeStatus {
        let ca =
            self.settings
                .borrow()
                .as_ref()
                .map(|settings| match settings.directory.as_str() {
                    DEFAULT_ACME_DIRECTORY => AcmeCaName::Production,
                    STAGING_ACME_DIRECTORY => AcmeCaName::Staging,
                    _ => AcmeCaName::Custom,
                });
        AcmeStatus {
            ca,
            set_by_flag: self.by_flag,
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    fn consent(ca: AcmeCa) -> AcmeConsent {
        AcmeConsent {
            ca,
            email: Some("ops@example.com".to_owned()),
        }
    }

    fn flag(directory: &str) -> AcmeSettings {
        AcmeSettings {
            directory: directory.to_owned(),
            email: None,
            ca_file: None,
        }
    }

    #[test]
    fn nothing_is_ordered_without_an_agreement() {
        let control = AcmeControl::new(None, None, true);

        assert!(!control.ordering());
        assert_eq!(control.status().ca, None);
        assert!(!control.by_flag());
    }

    #[test]
    fn a_stored_agreement_orders_from_its_ca() {
        for (ca, name) in [
            (AcmeCa::Production, AcmeCaName::Production),
            (AcmeCa::Staging, AcmeCaName::Staging),
        ] {
            let control = AcmeControl::new(None, Some(&consent(ca)), true);

            assert!(control.ordering());
            assert_eq!(control.status().ca, Some(name));
        }
    }

    #[test]
    fn the_flag_wins_over_the_stored_agreement() {
        let control = AcmeControl::new(
            Some(flag("https://ca.test/dir")),
            Some(&consent(AcmeCa::Production)),
            true,
        );

        assert_eq!(control.status().ca, Some(AcmeCaName::Custom));
        assert!(control.status().set_by_flag);
    }

    #[test]
    fn without_a_proxy_nothing_is_ordered() {
        let control = AcmeControl::new(None, Some(&consent(AcmeCa::Production)), false);

        assert!(!control.ordering());
    }

    #[test]
    fn only_a_different_agreement_is_told() {
        let control = AcmeControl::new(None, None, true);
        let mut wanted = control.subscribe();

        control.agree(&consent(AcmeCa::Staging));
        assert!(wanted.has_changed().unwrap());
        wanted.borrow_and_update();

        control.agree(&consent(AcmeCa::Staging));
        assert!(!wanted.has_changed().unwrap());

        control.agree(&consent(AcmeCa::Production));
        assert!(wanted.has_changed().unwrap());
    }
}
