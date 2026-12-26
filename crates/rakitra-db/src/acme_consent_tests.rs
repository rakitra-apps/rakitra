//! The agreement to a CA's terms.

use crate::certificates_tests::{fixture, owner};
use crate::{AcmeCa, AcmeConsent};

fn consent(ca: AcmeCa, email: Option<&str>) -> AcmeConsent {
    AcmeConsent {
        ca,
        email: email.map(str::to_owned),
    }
}

#[tokio::test]
async fn nothing_is_agreed_to_at_first() {
    let f = fixture().await;

    assert_eq!(f.db.acme_consent().await.unwrap(), None);
}

#[tokio::test]
async fn the_last_agreement_is_the_one_that_counts() {
    let f = fixture().await;

    for agreed in [
        consent(AcmeCa::Staging, Some("ops@example.com")),
        consent(AcmeCa::Production, None),
    ] {
        f.db.set_acme_consent(&owner(), &agreed).await.unwrap();

        assert_eq!(f.db.acme_consent().await.unwrap(), Some(agreed));
    }
}

#[tokio::test]
async fn an_agreement_is_audited_with_the_ca_and_without_the_address() {
    let f = fixture().await;

    f.db.set_acme_consent(&owner(), &consent(AcmeCa::Staging, Some("ops@example.com")))
        .await
        .unwrap();

    let events = f.db.audit_events(0, 1000).await.unwrap();
    let last = events.last().unwrap();
    assert_eq!(last.action, "acme.agree");
    assert_eq!(last.target.as_deref(), Some("staging"));
}

#[tokio::test]
async fn a_stored_value_of_an_unknown_ca_is_no_agreement() {
    let f = fixture().await;

    for stored in ["", "Production", "other ops@example.com", " production"] {
        f.db.set_setting(&"acme.consent".parse().unwrap(), stored)
            .await
            .unwrap();

        assert_eq!(f.db.acme_consent().await.unwrap(), None, "{stored:?}");
    }
}

#[tokio::test]
async fn an_agreement_that_cannot_be_audited_is_not_kept() {
    let f = fixture().await;
    f.db.write(|conn| Ok(conn.execute_batch("DROP TABLE audit_log")?))
        .await
        .unwrap();

    assert!(
        f.db.set_acme_consent(&owner(), &consent(AcmeCa::Production, None))
            .await
            .is_err()
    );
    assert_eq!(f.db.acme_consent().await.unwrap(), None);
}
