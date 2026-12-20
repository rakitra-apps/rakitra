//! The client against the fake CA: orders that pass, that are rejected, that
//! are rate limited, and a CA that is down; the answers it publishes; and
//! the account it keeps.

use std::time::Duration;

use instant_acme::Account;
use rakitra_core::Hostname;
use rakitra_crypto::{KeyId, Keyring, MasterKey};
use rakitra_db::{Actor, Database};
use rakitra_ipc::proxy::ChallengeList;
use tokio::sync::watch;

use super::fake::{DIRECTORY, FakeCa, Mode};
use super::{Failure, Timing, alpn_certificate, issue, open_account, validity_ms};

/// 2026-12-01 and 2027-03-01, which is what the fake's certificate says.
const FROM_MS: i64 = 1_796_083_200_000;
const UNTIL_MS: i64 = 1_803_859_200_000;

const FAST: Timing = Timing {
    poll_start: Duration::from_millis(1),
    wait: Duration::from_secs(5),
};

fn host() -> Hostname {
    "example.com".parse().unwrap()
}

fn certificate_for(name: &str) -> String {
    let mut params = rcgen::CertificateParams::new(vec![name.to_owned()]).unwrap();
    params.not_before = rcgen::date_time_ymd(2026, 12, 1);
    params.not_after = rcgen::date_time_ymd(2027, 3, 1);
    let key = rcgen::KeyPair::generate().unwrap();
    params.self_signed(&key).unwrap().pem()
}

struct Setup {
    ca: FakeCa,
    account: Account,
    published: watch::Sender<ChallengeList>,
    watching: watch::Receiver<ChallengeList>,
}

async fn setup(mode: Mode) -> Setup {
    let (published, watching) = watch::channel(ChallengeList::default());
    let ca = FakeCa::new(mode, watching.clone(), certificate_for("example.com"));
    let account = new_account(&ca).await;
    Setup {
        ca,
        account,
        published,
        watching,
    }
}

async fn new_account(ca: &FakeCa) -> Account {
    let (account, _) = Account::builder_with_http(Box::new(ca.clone()))
        .create(
            &instant_acme::NewAccount {
                contact: &[],
                terms_of_service_agreed: true,
                only_return_existing: false,
            },
            DIRECTORY.to_owned(),
            None,
        )
        .await
        .unwrap();
    account
}

async fn run(s: &Setup) -> Result<super::Issued, super::IssueError> {
    issue(&s.account, &host(), &s.published, FAST).await
}

// --- Orders -------------------------------------------------------------------

#[tokio::test]
async fn http_01_is_tried_first_and_a_certificate_comes_back() {
    let s = setup(Mode::default()).await;

    let issued = run(&s).await.unwrap();

    assert_eq!(
        s.ca.validations(),
        vec![("http-01".to_owned(), true)],
        "one validation, of the first kind"
    );
    assert_eq!(s.ca.orders(), 1);
    assert_eq!(s.ca.finalized(), 1);
    assert!(issued.chain.contains("BEGIN CERTIFICATE"));
    assert!(issued.key.contains("PRIVATE KEY"));
    assert_eq!(issued.not_before_unix_ms, FROM_MS);
    assert_eq!(issued.not_after_unix_ms, UNTIL_MS);
}

#[tokio::test]
async fn the_answer_is_published_before_the_ca_looks_and_gone_afterwards() {
    // The fake passes a validation only when the client had published what a
    // CA looks for, so a pass shows the order of events.
    let s = setup(Mode::default()).await;

    run(&s).await.unwrap();

    assert_eq!(s.ca.validations(), vec![("http-01".to_owned(), true)]);
    assert!(
        s.watching.borrow().as_slice().is_empty(),
        "the list is cleared"
    );
}

#[tokio::test]
async fn a_rejected_http_01_is_followed_by_tls_alpn_01_in_a_new_order() {
    let s = setup(Mode {
        rejects: vec!["http-01"],
        ..Mode::default()
    })
    .await;

    let issued = run(&s).await.unwrap();

    assert_eq!(
        s.ca.validations(),
        vec![
            ("http-01".to_owned(), false),
            ("tls-alpn-01".to_owned(), true)
        ]
    );
    assert_eq!(s.ca.orders(), 2, "an order that failed is not reused");
    assert_eq!(issued.not_after_unix_ms, UNTIL_MS);
}

#[tokio::test]
async fn a_ca_without_http_01_goes_straight_to_tls_alpn_01() {
    let s = setup(Mode {
        no_http: true,
        ..Mode::default()
    })
    .await;

    run(&s).await.unwrap();

    assert_eq!(s.ca.validations(), vec![("tls-alpn-01".to_owned(), true)]);
    assert_eq!(s.ca.orders(), 2, "the first order had nothing to answer");
}

#[tokio::test]
async fn two_rejections_are_two_failures_and_the_wait_ends_there() {
    let s = setup(Mode {
        rejects: vec!["http-01", "tls-alpn-01"],
        ..Mode::default()
    })
    .await;

    let error = run(&s).await.err().unwrap();

    assert_eq!(error.failure, Failure::Rejected);
    assert_eq!(error.weight, 2);
    assert_eq!(s.ca.validations().len(), 2, "never a third validation");
    assert_eq!(s.ca.finalized(), 0);
    assert_eq!(s.watching.borrow().as_slice().len(), 0);
}

#[tokio::test]
async fn a_rate_limit_stops_at_once_and_is_one_failure() {
    let s = setup(Mode {
        order_problem: Some((429, "urn:ietf:params:acme:error:rateLimited")),
        ..Mode::default()
    })
    .await;

    let error = run(&s).await.err().unwrap();

    assert_eq!(error.failure, Failure::RateLimited);
    assert_eq!(error.weight, 1);
    assert!(error.detail.contains("too many"));
    assert!(
        s.ca.log()
            .iter()
            .filter(|l| *l == "POST /order/new")
            .count()
            == 1,
        "no second try after a rate limit"
    );
}

#[tokio::test]
async fn another_refusal_of_an_order_counts_as_rejected_and_tries_the_next_kind() {
    let s = setup(Mode {
        order_problem: Some((403, "urn:ietf:params:acme:error:rejectedIdentifier")),
        ..Mode::default()
    })
    .await;

    let error = run(&s).await.err().unwrap();

    assert_eq!(error.failure, Failure::Rejected);
    assert_eq!(error.weight, 2);
    assert_eq!(
        s.ca.log()
            .iter()
            .filter(|l| *l == "POST /order/new")
            .count(),
        2
    );
}

#[tokio::test]
async fn a_ca_that_goes_down_is_unreachable_and_not_asked_again() {
    let s = setup(Mode::default()).await;
    let before = s.ca.log().len();
    s.ca.set_down();

    let error = run(&s).await.err().unwrap();

    assert_eq!(error.failure, Failure::Unreachable);
    assert_eq!(error.weight, 1);
    assert_eq!(s.ca.orders(), 0);
    assert_eq!(s.ca.log().len(), before + 1, "one request, no second kind");
}

#[tokio::test]
async fn a_validation_that_takes_too_long_is_rejected() {
    let s = setup(Mode {
        never_validates: true,
        ..Mode::default()
    })
    .await;
    let timing = Timing {
        poll_start: Duration::from_millis(1),
        wait: Duration::from_millis(30),
    };

    let error = issue(&s.account, &host(), &s.published, timing)
        .await
        .err()
        .unwrap();

    assert_eq!(error.failure, Failure::Rejected);
    assert_eq!(error.weight, 2);
    assert_eq!(s.ca.finalized(), 0);
}

#[tokio::test]
async fn a_long_answer_from_the_ca_is_cut_to_512_bytes_at_a_character() {
    let long = "é".repeat(400);
    let error = super::fail(Failure::Rejected, &long);

    assert_eq!(error.detail.len(), 512);
    assert!(error.detail.chars().all(|c| c == 'é'));
    assert_eq!(super::fail(Failure::Rejected, "short").detail, "short");
}

// --- Answers ------------------------------------------------------------------

#[test]
fn the_alpn_certificate_is_for_the_name_and_carries_the_digest_in_a_critical_extension() {
    let digest = [7_u8; 32];
    let (chain, key) = alpn_certificate(&host(), &digest).unwrap();
    assert!(key.contains("PRIVATE KEY"));

    let der = {
        use rustls::pki_types::{CertificateDer, pem::PemObject};
        CertificateDer::from_pem_slice(chain.as_bytes()).unwrap()
    };
    let bytes = der.as_ref();
    // id-pe-acmeIdentifier 1.3.6.1.5.5.7.1.31, then BOOLEAN TRUE (critical),
    // then OCTET STRING { OCTET STRING { digest } }.
    let mut expected = vec![0x06, 0x08, 0x2B, 0x06, 0x01, 0x05, 0x05, 0x07, 0x01, 0x1F];
    expected.extend_from_slice(&[0x01, 0x01, 0xFF, 0x04, 0x22, 0x04, 0x20]);
    expected.extend_from_slice(&digest);
    assert!(
        bytes.windows(expected.len()).any(|w| w == expected),
        "the extension is critical and holds the digest"
    );
    assert!(
        bytes
            .windows(b"example.com".len())
            .any(|w| w == b"example.com"),
        "the name is in the certificate"
    );
}

// --- Certificates -------------------------------------------------------------

#[test]
fn the_validity_of_a_chain_is_read_from_its_first_certificate() {
    let chain = format!(
        "{}{}",
        certificate_for("a.example"),
        certificate_for("b.example")
    );

    assert_eq!(validity_ms(&chain), Some((FROM_MS, UNTIL_MS)));
}

#[test]
fn a_chain_that_is_not_a_certificate_has_no_validity() {
    assert_eq!(validity_ms(""), None);
    assert_eq!(validity_ms("not pem"), None);
    assert_eq!(
        validity_ms("-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n"),
        None
    );
}

// --- The account --------------------------------------------------------------

fn ring(n: u8) -> Keyring {
    let id = KeyId::new(u32::from(n)).unwrap();
    Keyring::new([MasterKey::from_bytes(id, &[n; 32]).unwrap()]).unwrap()
}

fn owner() -> Actor {
    Actor::new("owner", "socket").unwrap()
}

fn database() -> (tempfile::TempDir, Database) {
    let dir = tempfile::tempdir().unwrap();
    let database = Database::open(&dir.path().join("data")).unwrap();
    (dir, database)
}

fn builder(ca: &FakeCa) -> impl Fn() -> Result<instant_acme::AccountBuilder, instant_acme::Error> {
    let ca = ca.clone();
    move || Ok(Account::builder_with_http(Box::new(ca.clone())))
}

fn fresh_ca() -> FakeCa {
    let (_, watching) = watch::channel(ChallengeList::default());
    FakeCa::new(Mode::default(), watching, certificate_for("example.com"))
}

#[tokio::test]
async fn a_new_account_is_registered_with_the_contact_and_stored() {
    let (_dir, database) = database();
    let ca = fresh_ca();

    open_account(
        &database,
        &ring(1),
        &owner(),
        DIRECTORY,
        Some("ops@example.com"),
        builder(&ca),
    )
    .await
    .unwrap();

    assert_eq!(ca.accounts(), 1);
    assert!(
        database
            .acme_account(&ring(1), DIRECTORY)
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn a_stored_account_is_opened_again_and_not_registered_twice() {
    let (_dir, database) = database();
    let ca = fresh_ca();
    let (keyring, actor) = (ring(1), owner());
    let open = || open_account(&database, &keyring, &actor, DIRECTORY, None, builder(&ca));

    open().await.unwrap();
    open().await.unwrap();

    assert_eq!(ca.accounts(), 1);
}

#[tokio::test]
async fn an_account_whose_key_is_gone_is_replaced_by_a_new_one() {
    let (_dir, database) = database();
    let ca = fresh_ca();
    open_account(&database, &ring(1), &owner(), DIRECTORY, None, builder(&ca))
        .await
        .unwrap();

    // Key 2 only: what key 1 sealed does not open.
    open_account(&database, &ring(2), &owner(), DIRECTORY, None, builder(&ca))
        .await
        .unwrap();

    assert_eq!(ca.accounts(), 2);
    assert!(
        database
            .acme_account(&ring(2), DIRECTORY)
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn a_ca_that_is_down_makes_no_account() {
    let (_dir, database) = database();
    let ca = fresh_ca();
    ca.set_down();

    let error = open_account(&database, &ring(1), &owner(), DIRECTORY, None, builder(&ca))
        .await
        .err()
        .unwrap();

    assert!(format!("{error:#}").contains("registering the ACME account"));
    assert!(
        database
            .acme_account(&ring(1), DIRECTORY)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn a_ca_that_is_down_does_not_replace_a_stored_account() {
    let (_dir, database) = database();
    let ca = fresh_ca();
    open_account(&database, &ring(1), &owner(), DIRECTORY, None, builder(&ca))
        .await
        .unwrap();
    ca.set_down();

    let error = open_account(&database, &ring(1), &owner(), DIRECTORY, None, builder(&ca))
        .await
        .err()
        .unwrap();

    assert!(format!("{error:#}").contains("opening the ACME account"));
    assert_eq!(ca.accounts(), 1);
}

#[tokio::test]
async fn a_directory_that_is_not_https_is_refused_before_the_ca_is_asked() {
    let (_dir, database) = database();
    let ca = fresh_ca();

    let error = open_account(
        &database,
        &ring(1),
        &owner(),
        "http://ca.test/directory",
        None,
        builder(&ca),
    )
    .await
    .err()
    .unwrap();

    assert!(format!("{error:#}").contains("reading the ACME account"));
    assert_eq!(ca.log().len(), 0);
}

#[tokio::test]
async fn a_client_that_cannot_be_set_up_is_an_error() {
    let (_dir, database) = database();

    let error = open_account(&database, &ring(1), &owner(), DIRECTORY, None, || {
        Err(instant_acme::Error::Str("no roots"))
    })
    .await
    .err()
    .unwrap();

    assert!(format!("{error:#}").contains("setting up the ACME client"));
}
