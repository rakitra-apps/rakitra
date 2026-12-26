//! The credentials of DNS providers (migration 0023, ADR 0042): sealed per
//! provider, listed without their secret, rotated with the other secrets.

use rakitra_core::DnsProviderId;
use rakitra_crypto::{CryptoError, KeyId, Keyring, MAX_DNS_PROVIDER_LEN};
use zeroize::Zeroizing;

use crate::certificates_tests::{events, fixture, owner, raw, ring, tamper};
use crate::{Database, DbError, MAX_DNS_PROVIDER_CONFIG_LEN, MAX_DNS_PROVIDERS, NewDnsProvider};

fn id(n: u32) -> KeyId {
    KeyId::new(n).unwrap()
}

fn provider(name: &str, secret: &str) -> NewDnsProvider {
    NewDnsProvider {
        id: DnsProviderId::generate(),
        name: name.to_owned(),
        kind: "cloudflare".to_owned(),
        config: r#"{"zone":"example.com"}"#.to_owned(),
        credentials: Zeroizing::new(secret.to_owned()),
    }
}

async fn add(db: &Database, keyring: &Keyring, name: &str, secret: &str) {
    db.add_dns_provider(&owner(), keyring, provider(name, secret))
        .await
        .unwrap();
}

// --- Storing and reading ------------------------------------------------------

#[tokio::test]
async fn a_provider_is_stored_sealed_listed_without_its_secret_and_opens() {
    let f = fixture().await;
    let keyring = ring(&[1]);

    add(&f.db, &keyring, "main-dns", "super secret token").await;

    let listed = f.db.dns_providers().await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].name, "main-dns");
    assert_eq!(listed[0].kind, "cloudflare");
    assert_eq!(listed[0].config, r#"{"zone":"example.com"}"#);
    assert!(!format!("{listed:?}").contains("secret"));
    let opened = f.db.open_dns_providers(&keyring).await.unwrap();
    assert_eq!(
        opened[0].credentials.as_ref().unwrap().as_str(),
        "super secret token"
    );
    assert!(!format!("{opened:?}").contains("secret"));
    let sealed: Vec<u8> = f
        .db
        .read(|conn| Ok(conn.query_row("SELECT sealed FROM dns_providers", [], |row| row.get(0))?))
        .await
        .unwrap();
    assert!(!sealed.windows(6).any(|part| part == b"secret"));
    let event = events(&f.db).await.pop().unwrap();
    assert_eq!(event.action, "dns_provider.add");
    assert_eq!(event.target.as_deref(), Some("main-dns"));
}

#[tokio::test]
async fn providers_are_listed_by_name() {
    let f = fixture().await;
    let keyring = ring(&[1]);
    for name in ["zeta", "alpha", "mid"] {
        add(&f.db, &keyring, name, "t").await;
    }

    let names: Vec<_> =
        f.db.dns_providers()
            .await
            .unwrap()
            .into_iter()
            .map(|record| record.name)
            .collect();

    assert_eq!(names, ["alpha", "mid", "zeta"]);
}

#[tokio::test]
async fn a_name_is_taken_once() {
    let f = fixture().await;
    let keyring = ring(&[1]);
    add(&f.db, &keyring, "one", "t").await;

    let again =
        f.db.add_dns_provider(&owner(), &keyring, provider("one", "u"))
            .await;

    assert!(matches!(again, Err(DbError::Duplicate { .. })), "{again:?}");
}

#[tokio::test]
async fn names_kinds_configs_and_secrets_that_break_a_rule_are_refused() {
    let f = fixture().await;
    let keyring = ring(&[1]);
    let long_name = "a".repeat(64);
    let long_config = format!(r#"{{"k":"{}"}}"#, "v".repeat(MAX_DNS_PROVIDER_CONFIG_LEN));
    for name in ["", "-a", "a-", "A", "a b", "a_b", long_name.as_str(), "é"] {
        let refused =
            f.db.add_dns_provider(&owner(), &keyring, provider(name, "t"))
                .await;
        assert!(matches!(refused, Err(DbError::Invalid { .. })), "{name:?}");
    }
    for kind in ["", "Cloud", "a b", &"k".repeat(33)] {
        let mut new = provider("ok", "t");
        new.kind = kind.to_owned();
        let refused = f.db.add_dns_provider(&owner(), &keyring, new).await;
        assert!(matches!(refused, Err(DbError::Invalid { .. })), "{kind:?}");
    }
    for config in ["", "[]", "text", "{open", "closed}", long_config.as_str()] {
        let mut new = provider("ok", "t");
        new.config = config.to_owned();
        let refused = f.db.add_dns_provider(&owner(), &keyring, new).await;
        assert!(
            matches!(refused, Err(DbError::Invalid { .. })),
            "{config:?}"
        );
    }
    for secret in [String::new(), "s".repeat(MAX_DNS_PROVIDER_LEN + 1)] {
        let refused =
            f.db.add_dns_provider(&owner(), &keyring, provider("ok", &secret))
                .await;
        assert!(matches!(
            refused,
            Err(DbError::Crypto(CryptoError::InvalidDnsProvider))
        ));
    }
    assert!(
        f.db.dns_providers().await.unwrap().is_empty(),
        "{:?}",
        f.db.dns_providers().await.unwrap()
    );
}

#[tokio::test]
async fn a_config_of_exactly_the_most_bytes_is_kept() {
    let f = fixture().await;
    let fill = MAX_DNS_PROVIDER_CONFIG_LEN - r#"{"k":""}"#.len();
    let mut new = provider("ok", "t");
    new.config = format!(r#"{{"k":"{}"}}"#, "v".repeat(fill));
    assert_eq!(new.config.len(), MAX_DNS_PROVIDER_CONFIG_LEN);

    f.db.add_dns_provider(&owner(), &ring(&[1]), new)
        .await
        .unwrap();

    assert_eq!(f.db.dns_providers().await.unwrap().len(), 1);
}

#[tokio::test]
async fn a_provider_that_opens_is_debugged_without_its_secret() {
    let f = fixture().await;
    let keyring = ring(&[1]);
    add(&f.db, &keyring, "main-dns", "super secret token").await;

    let opened = f.db.open_dns_providers(&keyring).await.unwrap();

    let text = format!("{opened:?}");
    assert!(text.contains("OpenedDnsProvider"), "{text}");
    assert!(text.contains("opens: true"), "{text}");
    assert!(!text.contains("super secret"), "{text}");
}

#[tokio::test]
async fn a_config_that_is_not_json_is_refused_by_the_table() {
    let f = fixture().await;
    let mut new = provider("ok", "t");
    new.config = "{not json}".to_owned();

    let refused = f.db.add_dns_provider(&owner(), &ring(&[1]), new).await;

    assert!(refused.is_err());
    assert!(
        f.db.dns_providers().await.unwrap().is_empty(),
        "{:?}",
        f.db.dns_providers().await.unwrap()
    );
}

#[tokio::test]
async fn the_most_providers_are_kept() {
    let f = fixture().await;
    let keyring = ring(&[1]);
    for n in 0..MAX_DNS_PROVIDERS {
        add(&f.db, &keyring, &format!("p{n}"), "t").await;
    }

    let full =
        f.db.add_dns_provider(&owner(), &keyring, provider("one-more", "t"))
            .await;

    assert!(
        matches!(
            full,
            Err(DbError::Full {
                max: MAX_DNS_PROVIDERS,
                ..
            })
        ),
        "{full:?}"
    );
}

#[tokio::test]
async fn removing_a_provider_deletes_it_and_is_audited() {
    let f = fixture().await;
    let keyring = ring(&[1]);
    add(&f.db, &keyring, "gone", "t").await;
    add(&f.db, &keyring, "kept", "t").await;

    f.db.remove_dns_provider(&owner(), "gone").await.unwrap();

    let names: Vec<_> =
        f.db.dns_providers()
            .await
            .unwrap()
            .into_iter()
            .map(|record| record.name)
            .collect();
    assert_eq!(names, ["kept"]);
    let event = events(&f.db).await.pop().unwrap();
    assert_eq!(event.action, "dns_provider.remove");
    assert_eq!(event.target.as_deref(), Some("gone"));
    let missing = f.db.remove_dns_provider(&owner(), "gone").await;
    assert!(
        matches!(missing, Err(DbError::NotFound { .. })),
        "{missing:?}"
    );
}

// --- Credentials that do not open ---------------------------------------------

#[tokio::test]
async fn one_secret_that_does_not_open_does_not_hide_the_others() {
    let f = fixture().await;
    add(&f.db, &ring(&[2]), "newer", "t").await;
    add(&f.db, &ring(&[1]), "older", "t").await;

    let opened = f.db.open_dns_providers(&ring(&[1])).await.unwrap();

    let by_open: Vec<_> = opened.iter().map(|p| p.credentials.is_ok()).collect();
    assert_eq!(by_open, [false, true], "the key of `newer` is not held");
}

#[tokio::test]
async fn a_row_whose_key_id_disagrees_with_its_header_is_corrupt() {
    let f = fixture().await;
    let keyring = ring(&[1, 2]);
    // Sealed under key 1; the row is then made to say key 2.
    add(&f.db, &ring(&[1]), "p", "t").await;
    tamper(&f.db, "UPDATE dns_providers SET key_id = 2").await;

    let opened = f.db.open_dns_providers(&keyring).await;

    assert!(matches!(opened, Err(DbError::Corrupt { .. })), "{opened:?}");
}

#[tokio::test]
async fn the_table_refuses_a_name_in_capitals_and_a_sealed_value_of_the_wrong_size() {
    let f = fixture().await;
    let insert = |name: &str, sealed: &str, key: u32| {
        format!(
            "INSERT INTO dns_providers (id, name, kind, config, sealed, key_id, created_at) \
             VALUES ('0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e01', '{name}', 'k', '{{}}', {sealed}, {key}, 1)"
        )
    };
    let good = format!("x'01{:08X}{}'", 1, "00".repeat(41));

    assert!(raw(&f.db, insert("Caps", &good, 1)).await.is_err());
    assert!(raw(&f.db, insert("ok", "x'0100'", 1)).await.is_err());
    assert!(
        raw(&f.db, insert("ok", &good, 2)).await.is_err(),
        "header and key_id differ"
    );
    assert!(raw(&f.db, insert("ok", &good, 1)).await.is_ok());
}

// --- Rotation -----------------------------------------------------------------

#[tokio::test]
async fn rotation_reseals_every_provider_and_audits_the_batch() {
    let f = fixture().await;
    for n in 0..MAX_DNS_PROVIDERS {
        add(&f.db, &ring(&[1]), &format!("p{n}"), &format!("secret {n}")).await;
    }
    assert_eq!(f.db.dns_provider_key_counts().await.unwrap(), [(id(1), 32)]);
    let before = events(&f.db).await.len();
    let both = ring(&[1, 2]);

    let rekeyed = f.db.rekey_dns_providers(&both).await.unwrap();
    let again = f.db.rekey_dns_providers(&both).await.unwrap();

    assert_eq!(
        (rekeyed.resealed, rekeyed.unopened, rekeyed.complete),
        (32, 0, true)
    );
    assert_eq!(
        (again.resealed, again.unopened, again.complete),
        (0, 0, true)
    );
    assert_eq!(f.db.dns_provider_key_counts().await.unwrap(), [(id(2), 32)]);
    let opened = f.db.open_dns_providers(&ring(&[2])).await.unwrap();
    assert!(opened.iter().all(|p| p.credentials.is_ok()));
    let told: Vec<_> = events(&f.db)
        .await
        .split_off(before)
        .into_iter()
        .map(|event| (event.action, event.target.unwrap_or_default()))
        .collect();
    assert_eq!(
        told,
        [(
            "dns_provider.rekey".to_owned(),
            "32 DNS provider credentials to key 2".to_owned()
        ),]
    );
}

#[tokio::test]
async fn a_key_that_opens_none_of_its_providers_is_found() {
    let f = fixture().await;
    add(&f.db, &ring(&[1]), "p", "t").await;

    let failing = f.db.dns_provider_keys_that_fail(&ring(&[2])).await.unwrap();
    let fine = f.db.dns_provider_keys_that_fail(&ring(&[1])).await.unwrap();

    assert_eq!(failing, [id(1)]);
    assert_eq!(fine, []);
}
