//! The ACME client's state (migration 0016, ADR 0019): accounts sealed per
//! directory, the failures of orders, and the domains that need an order.

use rakitra_core::DomainId;
use rakitra_crypto::{CryptoError, Keyring, MAX_ACME_ACCOUNT_LEN};
use zeroize::Zeroizing;

use crate::certificates_tests::{certificate, events, fixture, owner, raw, ring, tamper};
use crate::{
    CertificateAttempt, Database, DbError, MAX_ACME_DIRECTORY_LEN, MAX_ATTEMPT_ERROR_LEN,
    MAX_ATTEMPT_FAILURES,
};

const DIRECTORY: &str = "https://acme.example/directory";

fn json(text: &str) -> Zeroizing<String> {
    Zeroizing::new(text.to_owned())
}

async fn set(db: &Database, keyring: &Keyring, directory: &str, text: &str) {
    db.set_acme_account(&owner(), keyring, directory, &json(text))
        .await
        .unwrap();
}

// --- Accounts ---------------------------------------------------------------

#[tokio::test]
async fn an_account_is_stored_sealed_and_opens_for_its_directory() {
    let f = fixture().await;
    let keyring = ring(&[1]);
    assert!(
        f.db.acme_account(&keyring, DIRECTORY)
            .await
            .unwrap()
            .is_none()
    );

    set(&f.db, &keyring, DIRECTORY, "secret account key").await;

    let opened = f.db.acme_account(&keyring, DIRECTORY).await.unwrap();
    assert_eq!(opened.unwrap().as_str(), "secret account key");
    let other =
        f.db.acme_account(&keyring, "https://other.example/dir")
            .await;
    assert!(other.unwrap().is_none());
    let sealed: Vec<u8> = f
        .db
        .read(|conn| Ok(conn.query_row("SELECT sealed FROM acme_accounts", [], |row| row.get(0))?))
        .await
        .unwrap();
    assert!(!sealed.windows(6).any(|part| part == b"secret"));
    let event = events(&f.db).await.pop().unwrap();
    assert_eq!(event.action, "acme.account.set");
    assert_eq!(event.target.as_deref(), Some(DIRECTORY));
}

#[tokio::test]
async fn a_new_account_takes_the_place_of_the_old_one() {
    let f = fixture().await;
    let keyring = ring(&[1]);
    set(&f.db, &keyring, DIRECTORY, "one").await;

    set(&f.db, &keyring, DIRECTORY, "two").await;

    let opened = f.db.acme_account(&keyring, DIRECTORY).await.unwrap();
    assert_eq!(opened.unwrap().as_str(), "two");
}

#[tokio::test]
async fn an_account_moved_to_another_directory_does_not_open() {
    let f = fixture().await;
    let keyring = ring(&[1]);
    set(&f.db, &keyring, DIRECTORY, "one").await;
    let moved = "https://moved.example/directory";
    raw(
        &f.db,
        format!("UPDATE acme_accounts SET directory = '{moved}'"),
    )
    .await
    .unwrap();

    let refused = f.db.acme_account(&keyring, moved).await;

    assert!(
        matches!(refused, Err(DbError::Crypto(CryptoError::Tampered))),
        "{refused:?}"
    );
}

#[tokio::test]
async fn an_account_of_a_missing_key_or_a_wrong_header_is_not_opened() {
    let f = fixture().await;
    set(&f.db, &ring(&[1]), DIRECTORY, "one").await;

    let missing = f.db.acme_account(&ring(&[2]), DIRECTORY).await;
    assert!(
        matches!(
            missing,
            Err(DbError::Crypto(CryptoError::UnknownKey { .. }))
        ),
        "{missing:?}"
    );
    tamper(&f.db, "UPDATE acme_accounts SET key_id = 2").await;
    let corrupt = f.db.acme_account(&ring(&[1, 2]), DIRECTORY).await;
    assert!(
        matches!(
            corrupt,
            Err(DbError::Corrupt {
                what: "ACME account"
            })
        ),
        "{corrupt:?}"
    );
    tamper(&f.db, "UPDATE acme_accounts SET key_id = 0").await;
    let zero = f.db.acme_account(&ring(&[1]), DIRECTORY).await;
    assert!(matches!(zero, Err(DbError::Corrupt { .. })), "{zero:?}");
}

#[tokio::test]
async fn a_directory_that_is_not_an_https_url_is_refused() {
    let f = fixture().await;
    let keyring = ring(&[1]);
    let long = format!("https://{}", "a".repeat(MAX_ACME_DIRECTORY_LEN));
    let longest = format!("https://{}", "a".repeat(MAX_ACME_DIRECTORY_LEN - 8));
    for bad in [
        "",
        "https://",
        "http://acme.example/dir",
        "ftp://acme.example/dir",
        "https://acme.example/\u{e9}",
        "https://acme.example/\ndir",
        long.as_str(),
    ] {
        let read = f.db.acme_account(&keyring, bad).await;
        assert!(matches!(read, Err(DbError::Invalid { .. })), "{bad:?}");
        let write =
            f.db.set_acme_account(&owner(), &keyring, bad, &json("x"))
                .await;
        assert!(matches!(write, Err(DbError::Invalid { .. })), "{bad:?}");
    }
    set(&f.db, &keyring, &longest, "fits").await;
    assert!(
        f.db.acme_account(&keyring, &longest)
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn empty_or_too_long_credentials_are_refused_and_change_nothing() {
    let f = fixture().await;
    let keyring = ring(&[1]);
    let before = events(&f.db).await.len();

    for text in [String::new(), "k".repeat(MAX_ACME_ACCOUNT_LEN + 1)] {
        let refused =
            f.db.set_acme_account(&owner(), &keyring, DIRECTORY, &json(&text))
                .await;
        assert!(matches!(refused, Err(DbError::Crypto(_))), "{refused:?}");
    }

    assert!(
        f.db.acme_account(&keyring, DIRECTORY)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(events(&f.db).await.len(), before);
    set(
        &f.db,
        &keyring,
        DIRECTORY,
        &"k".repeat(MAX_ACME_ACCOUNT_LEN),
    )
    .await;
}

// --- Failed orders ------------------------------------------------------------

#[tokio::test]
async fn failures_are_recorded_replaced_and_cleared() {
    let f = fixture().await;
    let id = f.domain.id;
    assert_eq!(f.db.certificate_attempt(id).await.unwrap(), None);

    f.db.record_certificate_failure(id, 1, 5_000, "the CA said no")
        .await
        .unwrap();
    f.db.record_certificate_failure(id, 2, 9_000, "again")
        .await
        .unwrap();

    let expected = CertificateAttempt {
        failures: 2,
        next_attempt_unix_ms: 9_000,
        last_error: "again".into(),
    };
    assert_eq!(f.db.certificate_attempt(id).await.unwrap(), Some(expected));
    f.db.clear_certificate_attempt(id).await.unwrap();
    assert_eq!(f.db.certificate_attempt(id).await.unwrap(), None);
    // Nothing to clear is not an error.
    f.db.clear_certificate_attempt(id).await.unwrap();
}

#[tokio::test]
async fn a_long_message_is_cut_on_a_character_boundary() {
    let f = fixture().await;
    let id = f.domain.id;
    let exact = "e".repeat(MAX_ATTEMPT_ERROR_LEN);
    // 511 ASCII bytes and a two-byte character that would end at 513.
    let split = format!("{}\u{e9}tail", "e".repeat(MAX_ATTEMPT_ERROR_LEN - 1));

    f.db.record_certificate_failure(id, 1, 1, &exact)
        .await
        .unwrap();
    let kept = f.db.certificate_attempt(id).await.unwrap().unwrap();
    assert_eq!(kept.last_error, exact);
    f.db.record_certificate_failure(id, 1, 1, &split)
        .await
        .unwrap();

    let kept = f.db.certificate_attempt(id).await.unwrap().unwrap();
    assert_eq!(kept.last_error, "e".repeat(MAX_ATTEMPT_ERROR_LEN - 1));
}

#[tokio::test]
async fn a_failure_needs_a_known_domain_and_at_least_one_failure() {
    let f = fixture().await;

    let unknown =
        f.db.record_certificate_failure(DomainId::generate(), 1, 1, "x")
            .await;
    let none =
        f.db.record_certificate_failure(f.domain.id, 0, 1, "x")
            .await;

    assert!(
        matches!(unknown, Err(DbError::NotFound { what: "domain" })),
        "{unknown:?}"
    );
    assert!(matches!(none, Err(DbError::Invalid { .. })), "{none:?}");
    assert_eq!(f.db.certificate_attempt(f.domain.id).await.unwrap(), None);
    f.db.record_certificate_failure(f.domain.id, MAX_ATTEMPT_FAILURES, 1, "x")
        .await
        .unwrap();
}

#[tokio::test]
async fn failures_go_with_their_domain() {
    let f = fixture().await;
    f.db.record_certificate_failure(f.domain.id, 1, 1, "x")
        .await
        .unwrap();

    f.db.remove_domain(&owner(), f.domain.id).await.unwrap();

    assert_eq!(f.db.certificate_attempt(f.domain.id).await.unwrap(), None);
}

#[tokio::test]
async fn a_damaged_failure_count_is_reported() {
    let f = fixture().await;
    f.db.record_certificate_failure(f.domain.id, 1, 1, "x")
        .await
        .unwrap();
    tamper(&f.db, "UPDATE certificate_attempts SET failures = -1").await;

    let read = f.db.certificate_attempt(f.domain.id).await;

    assert!(matches!(read, Err(DbError::Corrupt { .. })), "{read:?}");
}

// --- Which domains need an order --------------------------------------------

const DAY: i64 = 86_400_000;
const NOW: i64 = 100 * DAY;

async fn candidates(db: &Database) -> Vec<String> {
    db.acme_candidates(NOW, 30 * DAY, 50, false)
        .await
        .unwrap()
        .into_iter()
        .map(|candidate| candidate.host.to_string())
        .collect()
}

fn ending(at: i64) -> crate::NewCertificate {
    crate::NewCertificate {
        not_before_unix_ms: 1,
        not_after_unix_ms: at,
        ..certificate(1)
    }
}

#[tokio::test]
async fn domains_without_a_certificate_come_before_the_soonest_to_expire() {
    let f = fixture().await;
    let soon = f.domain("soon.example.com").await;
    let later = f.domain("later.example.com").await;
    let fresh = f.domain("fresh.example.com").await;
    f.domain("bare.example.com").await;
    f.set(&soon, &ending(NOW + DAY)).await;
    f.set(&later, &ending(NOW + 29 * DAY)).await;
    f.set(&fresh, &ending(NOW + 31 * DAY)).await;
    f.set(&f.domain, &ending(NOW - DAY)).await;

    let found =
        f.db.acme_candidates(NOW, 30 * DAY, 50, false)
            .await
            .unwrap();

    let hosts: Vec<_> = found.iter().map(|c| c.host.to_string()).collect();
    // The expired certificate is the soonest to expire; fresh stays out.
    assert_eq!(
        hosts,
        [
            "bare.example.com",
            "example.com",
            "soon.example.com",
            "later.example.com"
        ]
    );
    assert_eq!(found[0].not_after_unix_ms, None);
    assert_eq!(found[1].not_after_unix_ms, Some(NOW - DAY));
    assert_eq!(found[0].domain_id.to_string().len(), 36);
}

#[tokio::test]
async fn the_renewal_window_includes_its_edge_and_wildcards_never_come() {
    let f = fixture().await;
    let edge = f.domain("edge.example.com").await;
    let past = f.domain("past.example.com").await;
    f.domain("*.example.com").await;
    f.set(&edge, &ending(NOW + 30 * DAY)).await;
    f.set(&past, &ending(NOW + 30 * DAY + 1)).await;
    f.set(&f.domain, &ending(NOW + 40 * DAY)).await;

    assert_eq!(candidates(&f.db).await, ["edge.example.com"]);
}

#[tokio::test]
async fn wildcards_come_only_when_asked_for() {
    let f = fixture().await;
    f.domain("*.example.com").await;

    let with = f.db.acme_candidates(NOW, 30 * DAY, 50, true).await.unwrap();

    let hosts: Vec<_> = with.iter().map(|c| c.host.to_string()).collect();
    assert_eq!(hosts, ["example.com", "*.example.com"]);
    assert!(with[1].host.is_wildcard());
    assert!(!with[0].host.is_wildcard());
    assert_eq!(candidates(&f.db).await, ["example.com"]);
}

#[tokio::test]
async fn a_domain_waits_for_its_next_attempt() {
    let f = fixture().await;
    f.db.record_certificate_failure(f.domain.id, 1, NOW + 1, "x")
        .await
        .unwrap();
    assert_eq!(candidates(&f.db).await, Vec::<String>::new());

    f.db.record_certificate_failure(f.domain.id, 1, NOW, "x")
        .await
        .unwrap();

    assert_eq!(candidates(&f.db).await, ["example.com"]);
}

#[tokio::test]
async fn the_list_is_cut_to_the_limit_and_empty_for_a_limit_of_none() {
    let f = fixture().await;
    f.domain("a.example.com").await;
    f.domain("b.example.com").await;

    let found = f.db.acme_candidates(NOW, 30 * DAY, 2, false).await.unwrap();
    let none = f.db.acme_candidates(NOW, 30 * DAY, 0, false).await.unwrap();

    assert_eq!(found.len(), 2);
    assert_eq!(none.len(), 0);
}

#[tokio::test]
async fn a_damaged_domain_host_is_reported() {
    let f = fixture().await;
    tamper(&f.db, "UPDATE domains SET host = 'NOT A HOST'").await;

    let read = f.db.acme_candidates(NOW, 30 * DAY, 5, false).await;

    assert!(matches!(read, Err(DbError::Corrupt { .. })), "{read:?}");
}

// --- The order log ----------------------------------------------------------

#[tokio::test]
async fn orders_are_counted_from_a_moment_on() {
    let f = fixture().await;
    assert_eq!(f.db.acme_orders_since(0).await.unwrap(), 0);

    for at in [100, 200, 300] {
        f.db.record_acme_order(at, 1000).await.unwrap();
    }

    assert_eq!(f.db.acme_orders_since(0).await.unwrap(), 3);
    assert_eq!(f.db.acme_orders_since(200).await.unwrap(), 2);
    assert_eq!(f.db.acme_orders_since(201).await.unwrap(), 1);
    assert_eq!(f.db.acme_orders_since(301).await.unwrap(), 0);
}

#[tokio::test]
async fn recording_an_order_forgets_the_ones_older_than_the_window() {
    let f = fixture().await;
    f.db.record_acme_order(100, 1000).await.unwrap();
    f.db.record_acme_order(150, 1000).await.unwrap();

    // The window is 50 ms: only what is at 150 or later stays.
    f.db.record_acme_order(200, 50).await.unwrap();

    assert_eq!(f.db.acme_orders_since(0).await.unwrap(), 2);
    assert_eq!(f.db.acme_orders_since(150).await.unwrap(), 2);
}

#[tokio::test]
async fn an_order_log_that_cannot_fit_a_window_is_not_pruned_below_zero() {
    let f = fixture().await;
    f.db.record_acme_order(10, i64::MAX).await.unwrap();
    f.db.record_acme_order(20, i64::MAX).await.unwrap();
    assert_eq!(f.db.acme_orders_since(0).await.unwrap(), 2);
}

#[tokio::test]
async fn a_negative_start_counts_every_order() {
    let f = fixture().await;
    f.db.record_acme_order(5, 1000).await.unwrap();
    assert_eq!(f.db.acme_orders_since(i64::MIN).await.unwrap(), 1);
}

#[tokio::test]
async fn storing_a_certificate_ends_the_failed_orders_of_its_domain() {
    let f = fixture().await;
    let domain = f.domain("shop.test").await.id;
    let other = f.domain("other.test").await.id;
    for id in [domain, other] {
        f.db.record_certificate_failure(id, 3, 10, "no")
            .await
            .unwrap();
    }

    f.db.set_certificate(&owner(), &ring(&[1]), domain, &certificate(1))
        .await
        .unwrap();

    assert!(f.db.certificate_attempt(domain).await.unwrap().is_none());
    assert!(f.db.certificate_attempt(other).await.unwrap().is_some());
}

// --- What a domain shows of its certificate ----------------------------------

#[tokio::test]
async fn an_apps_domains_show_their_certificate_and_failed_orders() {
    let f = fixture().await;
    let served = f.domain("served.example.com").await;
    let failing = f.domain("failing.example.com").await;
    let bare = f.domain("bare.example.com").await;
    f.set(&served, &ending(NOW + 60 * DAY)).await;
    f.db.record_certificate_failure(failing.id, 3, NOW + DAY, "the CA said no")
        .await
        .unwrap();

    let shown = f.db.app_certificates(served.app_id.unwrap()).await.unwrap();

    let by = |domain: &crate::Domain| {
        shown
            .iter()
            .find(|shown| shown.domain_id == domain.id)
            .unwrap()
            .clone()
    };
    assert_eq!(shown.len(), 4); // the fixture's own domain too
    assert_eq!(by(&served).not_after_unix_ms, Some(NOW + 60 * DAY));
    assert_eq!(by(&served).attempt, None);
    assert_eq!(by(&failing).not_after_unix_ms, None);
    let attempt = by(&failing).attempt.unwrap();
    assert_eq!(attempt.failures, 3);
    assert_eq!(attempt.next_attempt_unix_ms, NOW + DAY);
    assert_eq!(attempt.last_error, "the CA said no");
    assert_eq!(by(&bare).not_after_unix_ms, None);
    assert_eq!(by(&bare).attempt, None);
}

#[tokio::test]
async fn a_domain_shows_its_own_certificate_and_none_for_an_unknown_one() {
    let f = fixture().await;
    f.set(&f.domain, &ending(NOW + 5 * DAY)).await;

    let shown = f.db.domain_certificate(f.domain.id).await.unwrap().unwrap();
    let unknown = f.db.domain_certificate(DomainId::generate()).await.unwrap();

    assert_eq!(shown.domain_id, f.domain.id);
    assert_eq!(shown.not_after_unix_ms, Some(NOW + 5 * DAY));
    assert!(unknown.is_none());
}

#[tokio::test]
async fn another_apps_domains_are_not_shown() {
    let f = fixture().await;
    f.set(&f.domain, &ending(NOW + 5 * DAY)).await;

    let shown =
        f.db.app_certificates(rakitra_core::AppId::generate())
            .await
            .unwrap();

    assert_eq!(shown, Vec::new());
}

#[tokio::test]
async fn a_damaged_failure_count_is_reported_when_shown() {
    let f = fixture().await;
    f.db.record_certificate_failure(f.domain.id, 1, NOW, "x")
        .await
        .unwrap();
    tamper(&f.db, "UPDATE certificate_attempts SET failures = -1").await;

    let shown = f.db.domain_certificate(f.domain.id).await;

    assert!(matches!(shown, Err(DbError::Corrupt { .. })));
}

// --- Ending the wait ----------------------------------------------------------

#[tokio::test]
async fn ending_the_wait_keeps_the_failures_and_audits_it() {
    let f = fixture().await;
    f.db.record_certificate_failure(f.domain.id, 3, NOW + 9_000, "rate limited")
        .await
        .unwrap();

    f.db.end_certificate_wait(&owner(), f.domain.id, NOW)
        .await
        .unwrap();

    let kept =
        f.db.certificate_attempt(f.domain.id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(
        (
            kept.failures,
            kept.next_attempt_unix_ms,
            kept.last_error.as_str()
        ),
        (3, NOW, "rate limited")
    );
    assert_eq!(candidates(&f.db).await, ["example.com"]);
    let event = events(&f.db).await.pop().unwrap();
    assert_eq!(event.action, "domain.renew");
    assert!(event.target.unwrap().contains("example.com"));
}

#[tokio::test]
async fn ending_the_wait_never_moves_a_try_later() {
    let f = fixture().await;
    f.db.record_certificate_failure(f.domain.id, 1, NOW - 5, "x")
        .await
        .unwrap();

    f.db.end_certificate_wait(&owner(), f.domain.id, NOW)
        .await
        .unwrap();

    let kept =
        f.db.certificate_attempt(f.domain.id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(kept.next_attempt_unix_ms, NOW - 5);
}

#[tokio::test]
async fn ending_the_wait_of_a_domain_without_failures_adds_none() {
    let f = fixture().await;

    f.db.end_certificate_wait(&owner(), f.domain.id, NOW)
        .await
        .unwrap();

    assert!(
        f.db.certificate_attempt(f.domain.id)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(events(&f.db).await.pop().unwrap().action, "domain.renew");
}

#[tokio::test]
async fn ending_the_wait_of_an_unknown_domain_is_not_found_and_not_audited() {
    let f = fixture().await;
    let before = events(&f.db).await.len();

    let missing =
        f.db.end_certificate_wait(&owner(), DomainId::generate(), NOW)
            .await;

    assert!(
        matches!(missing, Err(DbError::NotFound { .. })),
        "{missing:?}"
    );
    assert_eq!(events(&f.db).await.len(), before);
}
