//! The client against the fake CA: orders that pass, that are rejected, that
//! are rate limited, and a CA that is down; the answers it publishes; and
//! the account it keeps.

use std::future::Future;
use std::time::Duration;

use instant_acme::Account;
use rakitra_core::Hostname;
use rakitra_crypto::{KeyId, Keyring, MasterKey};
use rakitra_db::{Actor, Database};
use rakitra_ipc::proxy::ChallengeList;
use tokio::sync::watch;

use super::fake::{DIRECTORY, FakeCa, Fault, Mode, Offer};
use super::orderer::{CaOrderer, builder_for};
use super::{
    AccountSpec, Failure, Publisher, Timing, alpn_certificate, issue, open_account, validity_ms,
};
use crate::acme_scheduler::Orderer;

/// 2026-12-01 and 2027-03-01, which is what the fake's certificate says.
const FROM_MS: i64 = 1_796_083_200_000;
const UNTIL_MS: i64 = 1_803_859_200_000;

const FAST: Timing = Timing {
    poll_start: Duration::from_millis(1),
    wait: Duration::from_secs(5),
    attempt: Duration::from_secs(60),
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

/// The path to the proxy, as the fake CA looks at it.
struct Wire {
    sender: watch::Sender<ChallengeList>,
    ca: FakeCa,
    broken: bool,
}

impl Publisher for Wire {
    fn put(&self, list: ChallengeList) -> impl Future<Output = Result<(), String>> + Send {
        self.ca.note("put");
        std::future::ready(if self.broken {
            Err("the proxy is gone".to_owned())
        } else {
            self.sender.send_replace(list);
            Ok(())
        })
    }

    fn clear(&self) {
        self.sender.send_replace(ChallengeList::default());
    }
}

struct Setup {
    ca: FakeCa,
    account: Account,
    published: Wire,
    watching: watch::Receiver<ChallengeList>,
}

async fn setup(mode: Mode) -> Setup {
    setup_with(mode, false).await
}

async fn setup_with(mode: Mode, broken: bool) -> Setup {
    rakitra_testkit::log::init();
    let (sender, watching) = watch::channel(ChallengeList::default());
    let ca = FakeCa::new(mode, watching.clone(), certificate_for("example.com"));
    let account = new_account(&ca).await;
    Setup {
        published: Wire {
            sender,
            ca: ca.clone(),
            broken,
        },
        ca,
        account,
        watching,
    }
}

/// The account is made while the CA is well; the fault starts afterwards.
async fn setup_with_account_first(mode: Mode) -> Setup {
    let fault = mode.fault;
    let s = setup(Mode {
        fault: None,
        ..mode
    })
    .await;
    s.ca.set_fault(fault);
    s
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
async fn the_issued_certificate_shows_its_dates_and_nothing_secret() {
    let s = setup(Mode::default()).await;

    let issued = run(&s).await.unwrap();
    let shown = format!("{issued:?}");

    assert!(shown.contains("not_after_unix_ms"));
    assert!(!shown.contains("PRIVATE KEY") && !shown.contains("CERTIFICATE"));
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
        offer: Offer::NoHttp,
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
async fn a_refused_order_is_one_failure_and_not_tried_with_another_kind() {
    let s = setup(Mode {
        order_problem: Some((403, "urn:ietf:params:acme:error:rejectedIdentifier")),
        ..Mode::default()
    })
    .await;

    let error = run(&s).await.err().unwrap();

    assert_eq!(error.failure, Failure::Rejected);
    assert_eq!(error.weight, 1);
    assert_eq!(new_orders(&s), 1, "no validation failed, so no second kind");
}

fn new_orders(s: &Setup) -> usize {
    s.ca.log()
        .iter()
        .filter(|l| *l == "POST /order/new")
        .count()
}

#[tokio::test]
async fn a_ca_with_trouble_of_its_own_is_unreachable_not_rejecting() {
    for (status, kind) in [
        (503, "urn:ietf:params:acme:error:serverInternal"),
        (400, "urn:ietf:params:acme:error:badNonce"),
    ] {
        let s = setup(Mode {
            order_problem: Some((status, kind)),
            ..Mode::default()
        })
        .await;

        let error = run(&s).await.err().unwrap();

        assert_eq!(error.failure, Failure::Unreachable, "{kind}");
        // instant-acme itself retries a bad nonce up to three times; a second
        // kind of challenge would show as more.
        assert!((1..=3).contains(&new_orders(&s)), "{kind}");
    }
}

#[tokio::test]
async fn an_account_the_ca_does_not_know_is_reported_as_gone() {
    let s = setup(Mode {
        order_problem: Some((400, "urn:ietf:params:acme:error:accountDoesNotExist")),
        ..Mode::default()
    })
    .await;

    let error = run(&s).await.err().unwrap();

    assert_eq!(error.failure, Failure::AccountGone);
    assert_eq!(new_orders(&s), 1);
}

#[tokio::test]
async fn a_failure_after_the_validation_is_not_tried_again_with_the_other_kind() {
    // The CA validates, then does not give a certificate it can be read from.
    let (sender, watching) = watch::channel(ChallengeList::default());
    let ca = FakeCa::new(Mode::default(), watching.clone(), "not a chain".to_owned());
    let account = new_account(&ca).await;
    let wire = Wire {
        sender,
        ca: ca.clone(),
        broken: false,
    };

    let error = issue(&account, &host(), &wire, FAST).await.err().unwrap();

    assert_eq!(error.failure, Failure::Rejected);
    assert_eq!(error.weight, 1);
    assert_eq!(ca.orders(), 1);
    assert_eq!(ca.finalized(), 1);
}

#[tokio::test]
async fn the_answer_reaches_the_proxy_before_the_ca_is_asked_to_validate() {
    let s = setup(Mode::default()).await;

    run(&s).await.unwrap();

    let log = s.ca.log();
    let put = log.iter().position(|l| l == "put").unwrap();
    let asked = log
        .iter()
        .position(|l| l == "POST /challenge/1/http-01")
        .unwrap();
    assert!(put < asked, "{log:?}");
}

#[tokio::test]
async fn a_proxy_that_does_not_take_the_answer_is_unreachable_and_the_ca_is_not_asked() {
    let s = setup_with(Mode::default(), true).await;

    let error = run(&s).await.err().unwrap();

    assert_eq!(error.failure, Failure::Unreachable);
    assert_eq!(error.weight, 1);
    assert!(error.detail.contains("proxy"));
    assert!(s.ca.log().iter().all(|l| !l.contains("/challenge/")));
    assert_eq!(s.ca.validations().len(), 0);
}

#[tokio::test(start_paused = true)]
async fn an_order_that_hangs_is_cut_off_as_unreachable() {
    let s = setup(Mode::default()).await;
    s.ca.set_hang();
    let timing = Timing {
        attempt: Duration::from_secs(10),
        ..FAST
    };

    let error = issue(&s.account, &host(), &s.published, timing)
        .await
        .err()
        .unwrap();

    assert_eq!(error.failure, Failure::Unreachable);
    assert_eq!(error.weight, 1);
    assert_eq!(s.ca.orders(), 0, "a hung CA gets no second order");
}

/// The CA stops answering after `n` requests, for each `n` an order takes.
#[tokio::test]
async fn a_ca_that_goes_away_at_any_step_fails_the_order_and_never_hangs() {
    for offer in [Offer::Normal, Offer::NoHttp] {
        let mut failed_at = 0;
        for n in 0..40 {
            let mode = Mode {
                offer,
                fault: Some(Fault::DownAfter(n)),
                rejects: if offer == Offer::NoHttp {
                    vec![]
                } else {
                    vec!["http-01"]
                },
                ..Mode::default()
            };
            let s = setup_with_account_first(mode).await;
            if run(&s).await.is_err() {
                failed_at = n;
            }
        }
        assert!(
            failed_at > 3,
            "the order needs several requests, not {failed_at}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_cancelled_order_takes_its_answers_back() {
    let s = setup(Mode {
        never_validates: true,
        ..Mode::default()
    })
    .await;
    let timing = Timing {
        wait: Duration::from_secs(3600),
        attempt: Duration::from_secs(7200),
        ..FAST
    };

    let cut = tokio::time::timeout(
        Duration::from_secs(30),
        issue(&s.account, &host(), &s.published, timing),
    )
    .await;

    assert!(cut.is_err(), "the order was still waiting");
    assert_eq!(s.ca.validations().len(), 1, "the answer had been published");
    assert_eq!(s.watching.borrow().as_slice().len(), 0);
}

#[tokio::test]
async fn an_error_while_waiting_for_the_validation_is_not_a_failed_validation() {
    let s = setup(Mode {
        poll_problem: Some(403),
        ..Mode::default()
    })
    .await;

    let error = run(&s).await.err().unwrap();

    assert_eq!(error.failure, Failure::Rejected);
    assert_eq!(error.weight, 1);
    assert_eq!(new_orders(&s), 1, "no second kind after it");
}

#[tokio::test]
async fn an_order_called_done_before_it_was_finalized_is_not_trusted() {
    let s = setup(Mode {
        offer: Offer::OrderValid,
        ..Mode::default()
    })
    .await;

    let error = run(&s).await.err().unwrap();

    assert_eq!(error.failure, Failure::Rejected);
    assert!(s.ca.finalized() == 0, "nothing was finalized");
}

#[tokio::test]
async fn an_authorization_that_is_valid_already_needs_no_answer() {
    let s = setup(Mode {
        offer: Offer::AlreadyValid,
        ..Mode::default()
    })
    .await;

    let issued = run(&s).await.unwrap();

    assert!(issued.chain.contains("BEGIN CERTIFICATE"));
    assert_eq!(s.ca.validations().len(), 0);
    assert!(s.ca.log().iter().all(|l| l != "put"));
    assert_eq!(s.ca.orders(), 1);
}

#[tokio::test(start_paused = true)]
async fn the_wait_for_a_validation_is_the_one_the_caller_asked_for() {
    let s = setup(Mode {
        never_validates: true,
        ..Mode::default()
    })
    .await;
    let timing = Timing {
        poll_start: Duration::from_millis(1),
        wait: Duration::from_millis(30),
        attempt: Duration::from_secs(3600),
    };
    let start = tokio::time::Instant::now();

    issue(&s.account, &host(), &s.published, timing)
        .await
        .err()
        .unwrap();

    // Two orders, each cut off after 30 ms: nowhere near a default wait.
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "{:?}",
        start.elapsed()
    );
}

#[tokio::test]
async fn an_order_with_two_authorizations_is_refused_before_a_second_answer_replaces_the_first() {
    let s = setup(Mode {
        offer: Offer::Two,
        ..Mode::default()
    })
    .await;

    let error = run(&s).await.err().unwrap();

    assert_eq!(error.failure, Failure::Rejected);
    assert_eq!(error.weight, 1);
    assert!(error.detail.contains("more than one authorization"));
    assert_eq!(s.ca.log().iter().filter(|l| *l == "put").count(), 1);
}

#[test]
fn a_wildcard_is_not_a_name_to_order_for() {
    assert!("*.example.com".parse::<Hostname>().is_err());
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
        attempt: Duration::from_secs(60),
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
fn the_validity_is_found_for_a_certificate_with_another_key_usage() {
    let mut params = rcgen::CertificateParams::new(vec!["a.example".to_owned()]).unwrap();
    params.not_before = rcgen::date_time_ymd(2026, 12, 1);
    params.not_after = rcgen::date_time_ymd(2027, 3, 1);
    params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ClientAuth];
    let key = rcgen::KeyPair::generate().unwrap();
    let chain = params.self_signed(&key).unwrap().pem();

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

#[test]
fn a_certificate_that_ends_before_it_starts_has_no_validity() {
    let mut params = rcgen::CertificateParams::new(vec!["a.example".to_owned()]).unwrap();
    params.not_before = rcgen::date_time_ymd(2027, 3, 1);
    params.not_after = rcgen::date_time_ymd(2026, 12, 1);
    let key = rcgen::KeyPair::generate().unwrap();
    let chain = params.self_signed(&key).unwrap().pem();

    assert_eq!(validity_ms(&chain), None);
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

fn spec(email: Option<&str>) -> AccountSpec<'_> {
    AccountSpec {
        directory: DIRECTORY,
        email,
        terms_agreed: true,
        replace: false,
    }
}

async fn open(
    database: &Database,
    keyring: &Keyring,
    ca: &FakeCa,
    spec: AccountSpec<'_>,
) -> anyhow::Result<Account> {
    open_account(database, keyring, &owner(), spec, builder(ca)).await
}

#[tokio::test]
async fn a_new_account_is_registered_with_the_contact_and_stored() {
    let (_dir, database) = database();
    let ca = fresh_ca();

    open(&database, &ring(1), &ca, spec(Some("ops@example.com")))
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

    open(&database, &ring(1), &ca, spec(None)).await.unwrap();
    open(&database, &ring(1), &ca, spec(None)).await.unwrap();

    assert_eq!(ca.accounts(), 1);
}

#[tokio::test]
async fn an_account_whose_key_is_gone_is_replaced_by_a_new_one() {
    let (_dir, database) = database();
    let ca = fresh_ca();
    open(&database, &ring(1), &ca, spec(None)).await.unwrap();

    // Key 2 only: what key 1 sealed does not open.
    open(&database, &ring(2), &ca, spec(None)).await.unwrap();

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
async fn an_account_the_ca_forgot_is_made_again_when_asked_to_replace_it() {
    let (_dir, database) = database();
    let ca = fresh_ca();
    open(&database, &ring(1), &ca, spec(None)).await.unwrap();

    let replace = AccountSpec {
        replace: true,
        ..spec(None)
    };
    open(&database, &ring(1), &ca, replace).await.unwrap();
    open(&database, &ring(1), &ca, spec(None)).await.unwrap();

    assert_eq!(ca.accounts(), 2, "replaced once, then the new one is kept");
}

#[tokio::test]
async fn nothing_is_asked_of_the_ca_without_the_terms_agreed() {
    let (_dir, database) = database();
    let ca = fresh_ca();
    let refused = AccountSpec {
        terms_agreed: false,
        ..spec(None)
    };

    let error = open(&database, &ring(1), &ca, refused).await.err().unwrap();

    assert!(format!("{error:#}").contains("terms of service"));
    assert_eq!(ca.log().len(), 0);
    assert!(
        database
            .acme_account(&ring(1), DIRECTORY)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn a_ca_that_is_down_makes_no_account() {
    let (_dir, database) = database();
    let ca = fresh_ca();
    ca.set_down();

    let error = open(&database, &ring(1), &ca, spec(None))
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
    open(&database, &ring(1), &ca, spec(None)).await.unwrap();
    ca.set_down();

    let error = open(&database, &ring(1), &ca, spec(None))
        .await
        .err()
        .unwrap();

    assert!(format!("{error:#}").contains("opening the ACME account"));
    assert_eq!(ca.accounts(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_ca_that_never_answers_ends_the_account_request() {
    let (_dir, database) = database();
    let ca = fresh_ca();
    ca.set_hang();

    let error = open(&database, &ring(1), &ca, spec(None))
        .await
        .err()
        .unwrap();

    assert!(format!("{error:#}").contains("took too long"));
}

#[tokio::test]
async fn a_directory_that_is_not_https_is_refused_before_the_ca_is_asked() {
    let (_dir, database) = database();
    let ca = fresh_ca();
    let plain = AccountSpec {
        directory: "http://ca.test/directory",
        ..spec(None)
    };

    let error = open(&database, &ring(1), &ca, plain).await.err().unwrap();

    assert!(format!("{error:#}").contains("reading the ACME account"));
    assert_eq!(ca.log().len(), 0);
}

#[tokio::test]
async fn a_client_that_cannot_be_set_up_is_an_error() {
    let (_dir, database) = database();

    let error = open_account(&database, &ring(1), &owner(), spec(None), || {
        Err(instant_acme::Error::Str("no roots"))
    })
    .await
    .err()
    .unwrap();

    assert!(format!("{error:#}").contains("setting up the ACME client"));
}

#[tokio::test]
async fn a_stored_account_that_is_not_an_account_is_an_error() {
    let (_dir, database) = database();
    let ca = fresh_ca();
    database
        .set_acme_account(
            &owner(),
            &ring(1),
            DIRECTORY,
            &zeroize::Zeroizing::new("not json".to_owned()),
        )
        .await
        .unwrap();

    let error = open(&database, &ring(1), &ca, spec(None))
        .await
        .err()
        .unwrap();

    assert!(format!("{error:#}").contains("reading the stored ACME account"));
    assert_eq!(ca.log().len(), 0);
}

#[tokio::test]
async fn a_database_that_fails_at_any_step_fails_the_account_and_never_hangs() {
    let mut walked = false;
    for n in 0..12 {
        let (_dir, database) = database();
        let ca = fresh_ca();
        database.fail_call(n);

        let result = open(&database, &ring(1), &ca, spec(Some("ops@example.com"))).await;

        if database.calls_made() <= n {
            assert!(result.is_ok(), "no call failed, so the account opens");
            walked = true;
            break;
        }
        assert!(result.is_err(), "call {n} failed and the account did not");
    }
    assert!(walked, "the walk reached the end of the operation");
}

// --- The orderer ----------------------------------------------------------------

fn orderer(
    database: &Database,
    ca: &FakeCa,
) -> CaOrderer<Wire, impl Fn() -> Result<instant_acme::AccountBuilder, instant_acme::Error> + Sync>
{
    let (sender, _) = watch::channel(ChallengeList::default());
    let wire = Wire {
        sender,
        ca: ca.clone(),
        broken: false,
    };
    let mut orderer = CaOrderer::new(
        database.clone(),
        std::sync::Arc::new(ring(1)),
        DIRECTORY.to_owned(),
        Some("ops@example.com".to_owned()),
        wire,
        builder(ca),
    );
    orderer.timing = FAST;
    orderer
}

#[tokio::test]
async fn wildcards_can_be_ordered_only_with_a_dns_provider_that_works() {
    rakitra_testkit::log::init();
    let (_dir, database) = database();
    let ca = fresh_ca();
    let mut orderer = orderer(&database, &ca);

    // No provider, fixed or read at each order.
    assert!(!orderer.wildcards().await);
    orderer.live_dns = true;
    assert!(!orderer.wildcards().await);

    let keyring = ring(1);
    database
        .add_dns_provider(
            &Actor::new("owner", "socket").unwrap(),
            &keyring,
            rakitra_db::NewDnsProvider {
                id: rakitra_core::DnsProviderId::generate(),
                name: "main".to_owned(),
                kind: "cloudflare".to_owned(),
                config: "{}".to_owned(),
                credentials: zeroize::Zeroizing::new("a-token-long-enough".to_owned()),
            },
        )
        .await
        .unwrap();

    // One added later counts at once when they are read at each order...
    assert!(orderer.wildcards().await);
    // ...and a fixed set is what it was when the orderer was made.
    orderer.live_dns = false;
    assert!(!orderer.wildcards().await);
    orderer.dns = super::dns::Dns::load(&database, &keyring).await;
    assert!(orderer.wildcards().await);
}

#[tokio::test]
async fn the_orderer_registers_the_account_once_and_orders_with_it_each_time() {
    let (_dir, database) = database();
    let (_, watching) = watch::channel(ChallengeList::default());
    let ca = FakeCa::new(Mode::default(), watching, certificate_for("example.com"));
    // The fake only passes a validation that was published, so the orderer
    // gets a CA whose validations are rejected: the failure is the point,
    // the account is what is checked.
    let orderer = orderer(&database, &ca);

    let first = orderer.order(&host(), false).await;
    let second = orderer.order(&host(), false).await;

    assert!(first.is_err() && second.is_err());
    assert_eq!(ca.accounts(), 1, "the second order reused the account");
    assert!(ca.orders() >= 2, "each call ordered");
}

#[tokio::test]
async fn an_account_the_ca_forgot_is_registered_again_for_the_next_order() {
    let (_dir, database) = database();
    let (_, watching) = watch::channel(ChallengeList::default());
    let ca = FakeCa::new(
        Mode {
            order_problem: Some((400, "urn:ietf:params:acme:error:accountDoesNotExist")),
            ..Mode::default()
        },
        watching,
        certificate_for("example.com"),
    );
    let orderer = orderer(&database, &ca);

    let first = orderer.order(&host(), false).await.unwrap_err();
    assert_eq!(first.failure, Failure::AccountGone);
    assert_eq!(ca.accounts(), 1);

    orderer.order(&host(), false).await.unwrap_err();
    assert_eq!(ca.accounts(), 2, "a new account, not the stored one");
}

#[tokio::test]
async fn a_ca_that_is_down_when_the_account_is_opened_is_unreachable() {
    let (_dir, database) = database();
    let ca = fresh_ca();
    ca.set_down();
    let orderer = orderer(&database, &ca);

    let error = orderer.order(&host(), false).await.unwrap_err();

    assert_eq!(error.failure, Failure::Unreachable);
    assert_eq!(error.weight, 1);
    assert!(
        error.detail.contains("registering the ACME account"),
        "{}",
        error.detail
    );
}

#[test]
fn the_client_is_built_with_the_system_roots_or_a_root_file() {
    let dir = tempfile::tempdir().unwrap();
    let good = dir.path().join("root.pem");
    std::fs::write(&good, certificate_for("ca.test")).unwrap();

    assert!(builder_for(None)().is_ok());
    assert!(builder_for(Some(good))().is_ok());
    assert!(builder_for(Some(dir.path().join("missing.pem")))().is_err());
}

#[tokio::test]
async fn a_round_with_the_real_orderer_books_a_failed_order_against_its_domain() {
    use crate::acme_scheduler::Scheduler;
    use rakitra_db::{NewApp, ServerRole};

    let (_dir, database) = database();
    let actor = owner();
    let server = database
        .add_server(&actor, &"main".parse().unwrap(), ServerRole::Main)
        .await
        .unwrap();
    let project = database
        .create_project(&actor, &"shop".parse().unwrap())
        .await
        .unwrap();
    let environment = database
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
    let app = database.create_app(&actor, &new).await.unwrap().id;
    let domain = database
        .add_domain(&actor, app, &"example.com".parse().unwrap())
        .await
        .unwrap()
        .id;
    let ca = fresh_ca();
    ca.set_down();
    let scheduler = Scheduler {
        database: database.clone(),
        keyring: std::sync::Arc::new(ring(1)),
        orderer: orderer(&database, &ca),
        routes: crate::proxy_routes::RoutesChanged::default(),
        clock: crate::acme_scheduler::now_unix_ms,
    };

    scheduler.round().await;

    let failure = database.certificate_attempt(domain).await.unwrap().unwrap();
    assert_eq!(failure.failures, 1);
}

#[test]
fn a_moment_beyond_the_calendar_has_no_milliseconds() {
    use rustls::pki_types::UnixTime;
    let late = UnixTime::since_unix_epoch(Duration::from_secs(u64::MAX));

    assert_eq!(super::millis(late), None);
    assert_eq!(
        super::millis(UnixTime::since_unix_epoch(Duration::from_secs(
            u64::try_from(i64::MAX).unwrap()
        ))),
        None,
        "the milliseconds would overflow"
    );
    assert_eq!(
        super::millis(UnixTime::since_unix_epoch(Duration::from_secs(2))),
        Some(2000)
    );
}
