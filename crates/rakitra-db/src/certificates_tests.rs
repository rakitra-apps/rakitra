//! The certificate of each domain (migration 0014, ADR 0018): set sealed,
//! replaced, listed, loaded by its id, gone with its domain, rotated, and
//! held to the schema's rules.

use rakitra_core::{AppId, CertificateId, DomainId};
use rakitra_crypto::{CryptoError, KeyId, Keyring, MAX_CERTIFICATE_KEY_LEN, MasterKey};
use zeroize::Zeroizing;

use crate::{
    Actor, AuditEvent, Database, DbError, Domain, MAX_CERTIFICATE_CHAIN_LEN, NewApp,
    NewCertificate, ServerRole, StoredCertificate,
};

pub(crate) struct Fixture {
    _parent: tempfile::TempDir,
    pub(crate) db: Database,
    pub(crate) app: AppId,
    pub(crate) domain: Domain,
}

pub(crate) fn owner() -> Actor {
    Actor::new("owner", "socket").unwrap()
}

/// The certificate whose chain and private key name `n`.
pub(crate) fn certificate(n: u8) -> NewCertificate {
    NewCertificate {
        id: CertificateId::generate(),
        chain: format!("chain {n}"),
        key: Zeroizing::new(format!("private key {n}")),
        not_before_unix_ms: 1_000,
        not_after_unix_ms: 2_000,
    }
}

fn key(n: u8) -> MasterKey {
    MasterKey::from_bytes(KeyId::new(u32::from(n)).unwrap(), &[n; 32]).unwrap()
}

pub(crate) fn ring(ids: &[u8]) -> Keyring {
    Keyring::new(ids.iter().copied().map(key)).unwrap()
}

fn id(n: u32) -> KeyId {
    KeyId::new(n).unwrap()
}

/// An app `web` with the domain `example.com`, which has no certificate.
pub(crate) async fn fixture() -> Fixture {
    let parent = tempfile::tempdir().unwrap();
    let db = Database::open(&parent.path().join("data")).unwrap();
    let actor = owner();
    let server = db
        .add_server(&actor, &"main".parse().unwrap(), ServerRole::Main)
        .await
        .unwrap();
    let project = db
        .create_project(&actor, &"shop".parse().unwrap())
        .await
        .unwrap();
    let environment = db
        .create_environment(&actor, project.id, &"production".parse().unwrap())
        .await
        .unwrap();
    let new = NewApp {
        environment_id: environment.id,
        server_id: server.id,
        name: "web".parse().unwrap(),
        memory: None,
        cpu: None,
        runtime: rakitra_core::AppRuntime::Native,
    };
    let app = db.create_app(&actor, &new).await.unwrap().id;
    let domain = db
        .add_domain(&actor, app, &"example.com".parse().unwrap())
        .await
        .unwrap();
    Fixture {
        _parent: parent,
        db,
        app,
        domain,
    }
}

impl Fixture {
    pub(crate) async fn domain(&self, host: &str) -> Domain {
        self.db
            .add_domain(&owner(), self.app, &host.parse().unwrap())
            .await
            .unwrap()
    }

    /// Stores `new` for `domain`, sealed with key 1.
    pub(crate) async fn set(&self, domain: &Domain, new: &NewCertificate) {
        self.db
            .set_certificate(&owner(), &ring(&[1]), domain.id, new)
            .await
            .unwrap();
    }
}

/// The fixture with a certificate for its domain, sealed with key 1.
async fn certified() -> (Fixture, StoredCertificate) {
    let f = fixture().await;
    let new = certificate(7);
    f.set(&f.domain, &new).await;
    let stored = stored(&f.domain, &new);
    (f, stored)
}

pub(crate) fn stored(domain: &Domain, new: &NewCertificate) -> StoredCertificate {
    StoredCertificate {
        host: domain.host.clone(),
        id: new.id,
    }
}

pub(crate) async fn events(db: &Database) -> Vec<AuditEvent> {
    db.audit_events(0, 1000).await.unwrap()
}

/// Runs `sql` on the writer as it is, constraints on.
pub(crate) async fn raw(db: &Database, sql: String) -> Result<(), DbError> {
    db.write(move |conn| {
        conn.execute_batch(&sql)?;
        Ok(())
    })
    .await
}

/// Runs `sql` with the CHECKs and foreign keys off, as a row changed
/// outside Rakitra would be.
pub(crate) async fn tamper(db: &Database, sql: &str) {
    raw(
        db,
        format!(
            "PRAGMA foreign_keys = OFF; PRAGMA ignore_check_constraints = ON; {sql}; \
             PRAGMA ignore_check_constraints = OFF; PRAGMA foreign_keys = ON;"
        ),
    )
    .await
    .unwrap();
}

// --- Set, list, load, remove ------------------------------------------------

#[tokio::test]
async fn a_private_key_is_stored_sealed_and_opens_for_its_domain() {
    let f = fixture().await;
    assert_eq!(f.db.certificates().await.unwrap(), []);
    let new = certificate(7);

    f.set(&f.domain, &new).await;

    let certificate = stored(&f.domain, &new);
    assert_eq!(
        f.db.certificates().await.unwrap(),
        std::slice::from_ref(&certificate)
    );
    let opened =
        f.db.certificate_key(&ring(&[1]), &certificate)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(opened.chain, "chain 7");
    assert_eq!(*opened.key, "private key 7");
    let (sealed, before, after): (Vec<u8>, i64, i64) =
        f.db.read(|conn| {
            Ok(conn.query_row(
                "SELECT sealed, not_before, not_after FROM certificates",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?)
        })
        .await
        .unwrap();
    assert!(!sealed.windows(7).any(|part| part == b"private"));
    assert_eq!((before, after), (1_000, 2_000));
    let event = events(&f.db).await.pop().unwrap();
    assert_eq!(event.action, "certificate.set");
    assert_eq!(event.target.as_deref(), Some("example.com (web)"));
    assert_eq!(
        (event.actor, event.source),
        ("owner".into(), "socket".into())
    );
}

#[tokio::test]
async fn a_new_certificate_takes_the_place_of_the_old_one() {
    let (f, old) = certified().await;
    let new = certificate(8);

    f.set(&f.domain, &new).await;

    let current = stored(&f.domain, &new);
    assert_eq!(
        f.db.certificates().await.unwrap(),
        std::slice::from_ref(&current)
    );
    let keyring = ring(&[1]);
    let opened = f.db.certificate_key(&keyring, &current).await.unwrap();
    assert_eq!(*opened.unwrap().key, "private key 8");
    assert!(
        f.db.certificate_key(&keyring, &old)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn certificates_are_listed_by_host_with_wildcards_last_and_expired_ones_too() {
    let f = fixture().await;
    let wildcard = f.domain("*.example.com").await;
    let first = f.domain("a.example.com").await;
    f.domain("bare.example.com").await;
    let (one, two, three) = (certificate(1), certificate(2), certificate(3));
    f.set(&wildcard, &one).await;
    f.set(&f.domain, &two).await;
    f.set(&first, &three).await;

    let listed = f.db.certificates().await.unwrap();

    assert_eq!(
        listed,
        [
            stored(&first, &three),
            stored(&f.domain, &two),
            stored(&wildcard, &one),
        ]
    );
    // The same name with and without the wildcard are two certificates.
    let opened = f.db.certificate_key(&ring(&[1]), &listed[2]).await.unwrap();
    assert_eq!(*opened.unwrap().key, "private key 1");
    let mixed = StoredCertificate {
        host: wildcard.host,
        id: two.id,
    };
    let opened = f.db.certificate_key(&ring(&[1]), &mixed).await.unwrap();
    assert!(opened.is_none());
}

#[tokio::test]
async fn a_certificate_goes_with_its_domain() {
    let (f, certificate) = certified().await;

    f.db.remove_domain(&owner(), f.domain.id).await.unwrap();

    assert_eq!(f.db.certificates().await.unwrap(), []);
    let opened = f.db.certificate_key(&ring(&[1]), &certificate).await;
    assert!(opened.unwrap().is_none());
    assert_eq!(f.db.certificate_key_counts().await.unwrap(), []);
}

#[tokio::test]
async fn an_invalid_certificate_is_refused_and_changes_nothing() {
    let (f, current) = certified().await;
    let before = events(&f.db).await.len();
    let chain = |length: usize| NewCertificate {
        chain: "c".repeat(length),
        ..certificate(1)
    };
    let validity = |before, after| NewCertificate {
        not_before_unix_ms: before,
        not_after_unix_ms: after,
        ..certificate(1)
    };
    for (new, named) in [
        (chain(0), "certificate chain"),
        (chain(MAX_CERTIFICATE_CHAIN_LEN + 1), "certificate chain"),
        (validity(5, 5), "certificate validity"),
        (validity(6, 5), "certificate validity"),
    ] {
        let refused =
            f.db.set_certificate(&owner(), &ring(&[1]), f.domain.id, &new)
                .await;
        assert!(
            matches!(&refused, Err(DbError::Invalid { what, .. }) if *what == named),
            "{refused:?}"
        );
    }
    for length in [0, MAX_CERTIFICATE_KEY_LEN + 1] {
        let new = NewCertificate {
            key: Zeroizing::new("k".repeat(length)),
            ..certificate(1)
        };
        let refused =
            f.db.set_certificate(&owner(), &ring(&[1]), f.domain.id, &new)
                .await;
        assert!(matches!(refused, Err(DbError::Crypto(_))), "{refused:?}");
    }
    assert_eq!(f.db.certificates().await.unwrap(), [current]);
    assert_eq!(events(&f.db).await.len(), before);
}

#[tokio::test]
async fn the_longest_chain_and_private_key_are_stored() {
    let f = fixture().await;
    let new = NewCertificate {
        chain: "c".repeat(MAX_CERTIFICATE_CHAIN_LEN),
        key: Zeroizing::new("k".repeat(MAX_CERTIFICATE_KEY_LEN)),
        not_before_unix_ms: 4,
        not_after_unix_ms: 5,
        ..certificate(1)
    };

    f.set(&f.domain, &new).await;

    let opened =
        f.db.certificate_key(&ring(&[1]), &stored(&f.domain, &new))
            .await
            .unwrap()
            .unwrap();
    assert_eq!((&opened.chain, &opened.key), (&new.chain, &new.key));
}

#[tokio::test]
async fn a_certificate_needs_a_known_domain() {
    let f = fixture().await;
    let before = events(&f.db).await.len();

    let refused =
        f.db.set_certificate(&owner(), &ring(&[1]), DomainId::generate(), &certificate(1))
            .await;

    assert!(
        matches!(refused, Err(DbError::NotFound { what: "domain" })),
        "{refused:?}"
    );
    assert_eq!(events(&f.db).await.len(), before);
}

#[tokio::test]
async fn a_private_key_opens_only_with_its_key_and_in_its_row() {
    let (f, certificate) = certified().await;
    let wrong = MasterKey::from_bytes(id(1), &[9; 32]).unwrap();
    for keyring in [ring(&[2]), Keyring::new([wrong]).unwrap()] {
        let read = f.db.certificate_key(&keyring, &certificate).await;
        assert!(matches!(read, Err(DbError::Crypto(_))), "{read:?}");
    }

    let other = f.domain("other.example").await;
    let moved = format!("UPDATE certificates SET domain_id = '{}'", other.id);
    raw(&f.db, moved).await.unwrap();
    let moved = StoredCertificate {
        host: other.host,
        id: certificate.id,
    };
    let read = f.db.certificate_key(&ring(&[1]), &moved).await;
    assert!(
        matches!(read, Err(DbError::Crypto(CryptoError::Tampered))),
        "{read:?}"
    );
}

#[tokio::test]
async fn debug_output_names_no_chain_and_no_private_key() {
    let (f, stored) = certified().await;
    let new = certificate(7);
    let opened = f.db.certificate_key(&ring(&[1]), &stored).await.unwrap();

    let text = format!("{new:?} {:?}", opened.unwrap());

    assert!(text.contains(&new.id.to_string()), "{text}");
    assert!(text.contains("StoredCertificateKey"), "{text}");
    for secret in ["private key", "chain 7"] {
        assert!(!text.contains(secret), "{text}");
    }
}

// --- Schema -----------------------------------------------------------------

#[tokio::test]
async fn the_schema_keeps_what_a_certificate_row_can_hold() {
    let f = fixture().await;
    let insert = |domain: &str, id: &str, chain: &str, sealed: &str, key: i64, after: i64| {
        format!(
            "INSERT INTO certificates VALUES \
             ('{domain}', '{id}', {chain}, {sealed}, {key}, 1, {after}, 1)"
        )
    };
    // A header for key 1 (0x01, then 00000001), then `n` more bytes.
    let sealed = |n: usize| format!("x'0100000001{}'", "ab".repeat(n));
    let domain = f.domain.id.to_string();
    let good = CertificateId::generate().to_string();
    let upper = good.to_uppercase();
    let (chain, body) = ("'c'", sealed(41));
    let long = format!("'{}'", "c".repeat(MAX_CERTIFICATE_CHAIN_LEN + 1));
    let unknown = DomainId::generate().to_string();
    let refused = [
        insert(&unknown, &good, chain, &body, 1, 2),
        insert(&domain, "x", chain, &body, 1, 2),
        insert(&domain, &upper, chain, &body, 1, 2),
        insert(&domain, &good, "''", &body, 1, 2),
        insert(&domain, &good, &long, &body, 1, 2),
        insert(&domain, &good, chain, &sealed(40), 1, 2),
        insert(&domain, &good, chain, &sealed(16_425), 1, 2),
        insert(&domain, &good, chain, "'text'", 1, 2),
        insert(
            &domain,
            &good,
            chain,
            &body.replacen("x'01", "x'02", 1),
            1,
            2,
        ),
        insert(&domain, &good, chain, &body, 2, 2),
        insert(&domain, &good, chain, &body, 0, 2),
        insert(&domain, &good, chain, &body, 4_294_967_296, 2),
        insert(&domain, &good, chain, &body, 1, 1),
    ];
    for statement in refused {
        let shown: String = statement.chars().take(200).collect();
        assert!(raw(&f.db, statement).await.is_err(), "{shown}");
    }
    raw(&f.db, insert(&domain, &good, chain, &sealed(16_424), 1, 2))
        .await
        .unwrap();
    // One certificate belongs to one domain.
    let other = f.domain("other.example").await.id.to_string();
    let twice = raw(&f.db, insert(&other, &good, chain, &body, 1, 2)).await;
    assert!(twice.is_err());
    // A domain does not go without its certificate.
    let dropped = raw(&f.db, "DELETE FROM domains".to_owned()).await;
    assert!(dropped.is_err());
}

#[tokio::test]
async fn a_row_changed_outside_rakitra_is_reported_corrupt() {
    let corrupt = |error: &DbError, named: &str| {
        assert!(
            matches!(error, DbError::Corrupt { what } if *what == named),
            "{named}: {error:?}"
        );
    };
    for (sql, what) in [
        ("UPDATE certificates SET key_id = 2", "certificate key"),
        ("UPDATE certificates SET sealed = x'01'", "certificate key"),
        ("UPDATE certificates SET key_id = 0", "certificate key id"),
        (
            "UPDATE domains SET id = 'x'; UPDATE certificates SET domain_id = 'x'",
            "domain id",
        ),
    ] {
        let (f, certificate) = certified().await;
        tamper(&f.db, sql).await;
        let read = f.db.certificate_key(&ring(&[1, 2]), &certificate).await;
        corrupt(&read.unwrap_err(), what);
    }

    let (f, _) = certified().await;
    tamper(&f.db, "UPDATE certificates SET certificate_id = 'x'").await;
    corrupt(&f.db.certificates().await.unwrap_err(), "certificate id");

    tamper(&f.db, "UPDATE certificates SET key_id = -1").await;
    let counted = f.db.certificate_key_counts().await;
    corrupt(&counted.unwrap_err(), "certificate key id");
    let sampled = f.db.certificate_keys_that_fail(&ring(&[1])).await;
    corrupt(&sampled.unwrap_err(), "certificate key id");
}

// --- Rotation ---------------------------------------------------------------

#[tokio::test]
async fn rotation_reseals_private_keys_in_audited_batches() {
    let f = fixture().await;
    let mut certificates = Vec::new();
    // One more than a batch holds.
    for n in 0..101_u8 {
        let domain = f.domain(&format!("a{n}.example")).await;
        let new = certificate(n);
        f.set(&domain, &new).await;
        certificates.push(stored(&domain, &new));
    }
    let before = events(&f.db).await.len();
    let both = ring(&[1, 2]);

    let rekeyed = f.db.rekey_certificates(&both).await.unwrap();
    let again = f.db.rekey_certificates(&both).await.unwrap();

    assert_eq!(
        (rekeyed.resealed, rekeyed.unopened, rekeyed.complete),
        (101, 0, true)
    );
    assert_eq!(
        (again.resealed, again.unopened, again.complete),
        (0, 0, true)
    );
    assert_eq!(f.db.certificate_key_counts().await.unwrap(), [(id(2), 101)]);
    for (n, certificate) in certificates.iter().enumerate() {
        let opened = f.db.certificate_key(&ring(&[2]), certificate).await;
        assert_eq!(*opened.unwrap().unwrap().key, format!("private key {n}"));
    }
    let rekeys = events(&f.db).await.split_off(before);
    let told: Vec<_> = rekeys
        .iter()
        .map(|event| {
            (
                event.action.as_str(),
                event.actor.as_str(),
                event.source.as_str(),
                event.target.as_deref().unwrap_or_default(),
            )
        })
        .collect();
    let told_as = |target| ("certificate.rekey", "rakitrad", "rotation", target);
    assert_eq!(
        told,
        [
            told_as("100 certificate keys to key 2"),
            told_as("1 certificate keys to key 2"),
        ]
    );
}

#[tokio::test]
async fn rotation_passes_a_private_key_it_cannot_open_and_the_wrong_key_is_found() {
    let (f, _) = certified().await;
    let other = f.domain("other.example").await;
    f.db.set_certificate(&owner(), &ring(&[3]), other.id, &certificate(8))
        .await
        .unwrap();
    // Key 3 under its id but with other bytes.
    let wrong = MasterKey::from_bytes(id(3), &[9; 32]).unwrap();
    let ring_wrong = Keyring::new([key(1), wrong, key(4)]).unwrap();

    let failing = f.db.certificate_keys_that_fail(&ring_wrong).await.unwrap();
    let rekeyed = f.db.rekey_certificates(&ring_wrong).await.unwrap();

    assert_eq!(failing, [id(3)]);
    assert_eq!(
        (rekeyed.resealed, rekeyed.unopened, rekeyed.complete),
        (1, 1, true)
    );
    assert_eq!(
        f.db.certificate_key_counts().await.unwrap(),
        [(id(3), 1), (id(4), 1)]
    );
    let good = ring(&[1, 3, 4]);
    assert_eq!(f.db.certificate_keys_that_fail(&good).await.unwrap(), []);
}

#[tokio::test]
async fn the_panel_domain_has_a_certificate_like_any_other_and_loses_it_with_the_domain() {
    let f = fixture().await;
    let panel =
        f.db.set_panel_domain(&owner(), &"panel.example.com".parse().unwrap())
            .await
            .unwrap();

    f.set(&panel, &certificate(1)).await;

    let hosts: Vec<_> =
        f.db.certificates()
            .await
            .unwrap()
            .into_iter()
            .map(|stored| stored.host.to_string())
            .collect();
    assert_eq!(hosts, ["panel.example.com"]);
    let events = f.db.audit_events(0, 1000).await.unwrap();
    let last = events.last().unwrap();
    assert_eq!(last.action, "certificate.set");
    assert_eq!(last.target.as_deref(), Some("panel.example.com (panel)"));

    f.db.set_panel_domain(&owner(), &"other.example.com".parse().unwrap())
        .await
        .unwrap();
    assert_eq!(f.db.certificates().await.unwrap(), []);
}
