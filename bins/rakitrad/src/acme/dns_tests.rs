//! DNS-01 against the fake CA, the fake providers and the fake DNS world.

use std::future::Future;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;
use std::time::Duration;

use instant_acme::Account;
use rakitra_core::Hostname;
use rakitra_dns::{
    Behavior, DnsError, FakeDns, FakeProvider, Propagation, RESOLVER, RecordName, Registry,
    Timing as Check, ZoneName,
};
use rakitra_ipc::proxy::ChallengeList;
use tokio::sync::watch;

use super::dns::Dns;
use super::fake::{DIRECTORY, FakeCa, Mode};
use super::{Failure, Publisher, Timing, issue_with};

const NS1: IpAddr = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 1));
const NS2: IpAddr = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 2));

const FAST: Timing = Timing {
    poll_start: Duration::from_millis(1),
    wait: Duration::from_secs(5),
    attempt: Duration::from_secs(600),
};

/// A proxy that takes what it is given and forgets it.
struct Proxy;

impl Publisher for Proxy {
    fn put(&self, _list: ChallengeList) -> impl Future<Output = Result<(), String>> + Send {
        std::future::ready(Ok(()))
    }

    fn clear(&self) {}
}

fn host() -> Hostname {
    "example.com".parse().unwrap()
}

fn certificate() -> String {
    let mut params = rcgen::CertificateParams::new(vec!["example.com".to_owned()]).unwrap();
    params.not_before = rcgen::date_time_ymd(2026, 12, 1);
    params.not_after = rcgen::date_time_ymd(2027, 3, 1);
    let key = rcgen::KeyPair::generate().unwrap();
    params.self_signed(&key).unwrap().pem()
}

fn zone(text: &str) -> ZoneName {
    ZoneName::parse(text).unwrap()
}

struct World {
    ca: FakeCa,
    account: Account,
    fake_dns: Arc<FakeDns>,
    provider: Arc<FakeProvider>,
    dns: Dns,
}

/// A world with the zone `example.com` on two name servers and a provider
/// for `provider_zone`.
async fn world(mode: Mode, provider_zone: &str) -> World {
    world_of(mode, provider_zone, false).await
}

/// As [`world`], with a provider that takes delegated challenges when
/// `delegating`.
async fn world_of(mode: Mode, provider_zone: &str, delegating: bool) -> World {
    world_beside(mode, provider_zone, delegating, false).await
}

/// As [`world_of`], with another provider that cannot list its zones when
/// `broken`.
async fn world_beside(mode: Mode, provider_zone: &str, delegating: bool, broken: bool) -> World {
    let world = Arc::new(FakeDns::new());
    world.add_zone(
        &zone("example.com"),
        &[("ns1.example.net", NS1), ("ns2.example.net", NS2)],
    );
    world.add_zone(&zone("target.org"), &[("ns1.example.net", NS1)]);
    let fake = FakeProvider::with_dns(vec![zone(provider_zone)], world.clone());
    let provider = Arc::new(if delegating { fake.delegating() } else { fake });
    let mut registry = Registry::new();
    if broken {
        let other = FakeProvider::new(vec![zone("broken.example")]);
        other.fail_zones(rakitra_dns::DnsError::Auth);
        registry.add(Arc::new(other));
    }
    registry.add(provider.clone());
    let propagation = Propagation::new(world.clone(), world.clone(), vec![RESOLVER])
        .allow_private()
        .with_timing(Check {
            interval: Duration::from_secs(5),
            deadline: Duration::from_secs(120),
            settle: Duration::from_secs(2),
        });
    let (_sender, watching) = watch::channel(ChallengeList::default());
    let ca = FakeCa::new(mode, watching, certificate()).with_dns(provider.clone());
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
    World {
        ca,
        account,
        fake_dns: world,
        provider,
        dns: Dns::new(registry, propagation),
    }
}

async fn run(w: &World) -> Result<super::Issued, super::IssueError> {
    issue_with(&w.account, &host(), false, &Proxy, Some(&w.dns), FAST).await
}

fn rejecting_the_others() -> Mode {
    Mode {
        rejects: vec!["http-01", "tls-alpn-01"],
        ..Mode::default()
    }
}

#[tokio::test(start_paused = true)]
async fn dns_01_is_the_third_kind_and_its_record_is_taken_back() {
    rakitra_testkit::log::init();
    let w = world(rejecting_the_others(), "example.com").await;

    let issued = run(&w).await.unwrap();

    assert!(issued.chain.contains("BEGIN CERTIFICATE"));
    assert_eq!(
        w.ca.validations(),
        vec![
            ("http-01".to_owned(), false),
            ("tls-alpn-01".to_owned(), false),
            ("dns-01".to_owned(), true),
        ]
    );
    assert!(w.provider.records().is_empty(), "the record is gone");
    assert_eq!(w.provider.cleanups(), 1);
}

#[tokio::test(start_paused = true)]
async fn the_ca_is_asked_only_after_every_name_server_shows_the_record() {
    rakitra_testkit::log::init();
    let w = world(rejecting_the_others(), "example.com").await;

    run(&w).await.unwrap();

    let asked: Vec<_> = w
        .fake_dns
        .queries()
        .into_iter()
        .filter(|(server, _, _, _)| server.ip() == NS1 || server.ip() == NS2)
        .collect();
    assert!(
        asked.iter().any(|(s, ..)| s.ip() == NS1) && asked.iter().any(|(s, ..)| s.ip() == NS2),
        "both name servers were asked: {asked:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn every_kind_rejected_is_three_failures() {
    rakitra_testkit::log::init();
    let mode = Mode {
        rejects: vec!["http-01", "tls-alpn-01", "dns-01"],
        ..Mode::default()
    };
    let w = world(mode, "example.com").await;

    let error = run(&w).await.err().unwrap();

    assert_eq!(error.failure, Failure::Rejected);
    assert_eq!(error.weight, 3);
    assert_eq!(w.provider.cleanups(), 1, "taken back after a rejection too");
}

#[tokio::test(start_paused = true)]
async fn a_provider_that_refuses_the_credentials_ends_the_order_as_rejected() {
    rakitra_testkit::log::init();
    let w = world(rejecting_the_others(), "example.com").await;
    w.provider.fail_present(DnsError::Auth);

    let error = run(&w).await.err().unwrap();

    assert_eq!(error.failure, Failure::Rejected);
    assert_eq!(error.weight, 1);
    assert_eq!(w.provider.cleanups(), 0, "nothing was made");
}

#[tokio::test(start_paused = true)]
async fn a_provider_that_is_down_is_unreachable_and_one_that_limits_is_rate_limited() {
    rakitra_testkit::log::init();
    for (error, expected) in [
        (DnsError::Unavailable, Failure::Unreachable),
        (DnsError::RateLimited, Failure::RateLimited),
    ] {
        let w = world(rejecting_the_others(), "example.com").await;
        w.provider.fail_present(error);

        let got = run(&w).await.err().unwrap();

        assert_eq!(got.failure, expected, "{error:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn no_provider_for_the_zone_is_a_rejection_before_anything_is_published() {
    rakitra_testkit::log::init();
    let w = world(rejecting_the_others(), "elsewhere.net").await;

    let error = run(&w).await.err().unwrap();

    assert_eq!(error.failure, Failure::Rejected);
    assert!(error.detail.contains("no DNS provider"), "{}", error.detail);
    assert!(
        w.provider.records().is_empty(),
        "{:?}",
        w.provider.records()
    );
}

#[tokio::test(start_paused = true)]
async fn a_record_that_never_reaches_the_name_servers_is_rejected_and_removed() {
    rakitra_testkit::log::init();
    let w = world(rejecting_the_others(), "example.com").await;
    w.fake_dns.behave(
        NS2,
        Behavior {
            lagging: true,
            ..Behavior::default()
        },
    );

    let error = run(&w).await.err().unwrap();

    assert_eq!(error.failure, Failure::Rejected);
    assert_eq!(error.weight, 1);
    assert_eq!(w.provider.cleanups(), 1);
    assert_eq!(
        w.ca.validations().last().map(|(kind, _)| kind.as_str()),
        Some("tls-alpn-01"),
        "the CA was never asked about dns-01"
    );
}

#[tokio::test(start_paused = true)]
async fn a_cleanup_that_fails_does_not_spoil_the_certificate() {
    rakitra_testkit::log::init();
    let w = world(rejecting_the_others(), "example.com").await;
    w.provider.fail_cleanup(DnsError::Unavailable);

    assert!(run(&w).await.is_ok());
}

#[tokio::test(start_paused = true)]
async fn a_cname_at_the_challenge_name_sends_the_record_to_its_target() {
    rakitra_testkit::log::init();
    // Only `target.org` is the provider's: the record can go nowhere else.
    let w = world(rejecting_the_others(), "target.org").await;
    w.fake_dns.add_cname(
        &RecordName::challenge("example.com").unwrap(),
        &RecordName::parse("_acme-challenge.target.org").unwrap(),
    );

    assert!(run(&w).await.is_ok());
    assert_eq!(w.provider.cleanups(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_cname_to_a_zone_nobody_holds_goes_to_the_provider_that_takes_delegations() {
    rakitra_testkit::log::init();
    // The provider's zone is the operator's own, as acme-dns is set up: the
    // CNAME target `target.org` is held by no provider.
    let w = world_of(rejecting_the_others(), "example.com", true).await;
    w.fake_dns.add_cname(
        &RecordName::challenge("example.com").unwrap(),
        &RecordName::parse("_acme-challenge.target.org").unwrap(),
    );

    assert!(run(&w).await.is_ok());
    assert_eq!(w.provider.cleanups(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_broken_provider_does_not_stop_a_delegated_challenge() {
    rakitra_testkit::log::init();
    let w = world_beside(rejecting_the_others(), "example.com", true, true).await;
    w.fake_dns.add_cname(
        &RecordName::challenge("example.com").unwrap(),
        &RecordName::parse("_acme-challenge.target.org").unwrap(),
    );

    assert!(run(&w).await.is_ok());
    assert_eq!(w.provider.cleanups(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_cname_to_a_zone_nobody_holds_is_refused_by_a_provider_that_does_not_take_delegations() {
    rakitra_testkit::log::init();
    let w = world(rejecting_the_others(), "example.com").await;
    w.fake_dns.add_cname(
        &RecordName::challenge("example.com").unwrap(),
        &RecordName::parse("_acme-challenge.target.org").unwrap(),
    );

    assert!(run(&w).await.is_err());
    assert!(
        w.provider.records().is_empty(),
        "{:?}",
        w.provider.records()
    );
}

#[tokio::test(start_paused = true)]
async fn without_dns_the_third_kind_is_not_tried() {
    rakitra_testkit::log::init();
    let w = world(rejecting_the_others(), "example.com").await;

    let error = issue_with(&w.account, &host(), false, &Proxy, None, FAST)
        .await
        .err()
        .unwrap();

    assert_eq!(error.weight, 2);
    assert!(
        w.provider.records().is_empty(),
        "{:?}",
        w.provider.records()
    );
}

#[tokio::test(start_paused = true)]
async fn a_wildcard_is_answered_by_dns_01_alone() {
    rakitra_testkit::log::init();
    let w = world(rejecting_the_others(), "example.com").await;

    let issued = issue_with(&w.account, &host(), true, &Proxy, Some(&w.dns), FAST).await;

    assert!(issued.is_ok(), "{issued:?}");
    assert_eq!(w.provider.cleanups(), 1);
    assert_eq!(
        w.ca.orders(),
        1,
        "no HTTP-01 or TLS-ALPN-01 order came first"
    );
}

#[tokio::test(start_paused = true)]
async fn a_wildcard_without_a_provider_is_not_ordered() {
    rakitra_testkit::log::init();
    let w = world(rejecting_the_others(), "example.com").await;

    let error = issue_with(&w.account, &host(), true, &Proxy, None, FAST)
        .await
        .err()
        .unwrap();

    assert_eq!(error.failure, Failure::Rejected);
    assert_eq!(w.ca.orders(), 0, "the CA is never asked");
    assert!(
        w.provider.records().is_empty(),
        "{:?}",
        w.provider.records()
    );
}

// --- Loading the providers the database holds ---------------------------------

mod load {
    use rakitra_core::DnsProviderId;
    use rakitra_crypto::{KeyId, Keyring, MasterKey};
    use rakitra_db::{Actor, Database, NewDnsProvider};
    use zeroize::Zeroizing;

    use super::super::dns::Dns;

    fn ring(id: u32) -> Keyring {
        let key = MasterKey::from_bytes(KeyId::new(id).unwrap(), &[7; 32]).unwrap();
        Keyring::new([key]).unwrap()
    }

    async fn add(database: &Database, keyring: &Keyring, name: &str, kind: &str, config: &str) {
        database
            .add_dns_provider(
                &Actor::new("owner", "socket").unwrap(),
                keyring,
                NewDnsProvider {
                    id: DnsProviderId::generate(),
                    name: name.to_owned(),
                    kind: kind.to_owned(),
                    config: config.to_owned(),
                    credentials: Zeroizing::new("a-token-long-enough".to_owned()),
                },
            )
            .await
            .unwrap();
    }

    fn database() -> (tempfile::TempDir, Database) {
        let dir = tempfile::tempdir().unwrap();
        let database = Database::open(&dir.path().join("data")).unwrap();
        (dir, database)
    }

    #[tokio::test]
    async fn without_a_provider_there_is_no_dns() {
        rakitra_testkit::log::init();
        let (_dir, database) = database();

        assert!(Dns::load(&database, &ring(1)).await.is_none());
    }

    #[tokio::test]
    async fn a_provider_that_builds_gives_dns() {
        rakitra_testkit::log::init();
        let (_dir, database) = database();
        add(&database, &ring(1), "main", "cloudflare", "{}").await;

        assert!(Dns::load(&database, &ring(1)).await.is_some());
    }

    #[tokio::test]
    async fn providers_that_do_not_open_or_build_are_left_out() {
        rakitra_testkit::log::init();
        let (_dir, database) = database();
        // Sealed with key 1, which the keyring below does not hold.
        add(&database, &ring(1), "sealed", "cloudflare", "{}").await;
        // Opens, but no code reads this kind.
        add(&database, &ring(2), "unknown", "nonesuch", "{}").await;
        // Opens, but a Cloudflare provider takes no configuration.
        add(&database, &ring(2), "misfit", "cloudflare", r#"{"x":1}"#).await;

        assert!(Dns::load(&database, &ring(2)).await.is_none());
    }
}
