//! The ACME answers on their way to `rakitra-proxy`.
//!
//! The proxy answers the CA's validation requests, so `rakitrad` hands it
//! each challenge and waits for `Stored` before the CA is asked to validate
//! (ADR 0019). The proxy drops entries that are not refreshed, so a keeper
//! task sends the list again while an order is active, and sends an empty
//! one when it ends.

use std::sync::Arc;
use std::time::Duration;

use rakitra_ipc::proxy::{ChallengeList, ProxyRequest, ProxyResponse};
use tokio::sync::{Mutex, watch};
use tokio::time::{MissedTickBehavior, interval};
use tracing::warn;

use crate::acme::Publisher;
use crate::fleet::Fleet;
use crate::proxy_routes::ProxyLink;

/// How often an active list is sent again; well inside the proxy's 10
/// minutes.
pub(crate) const RESEND: Duration = Duration::from_secs(30);

/// A [`Publisher`] that talks to the proxy.
#[derive(Debug, Clone)]
pub(crate) struct ChallengeRelay {
    link: ProxyLink,
    /// The workers whose proxies are told too: a domain of an app on a
    /// worker is validated at that worker (ADR 0034).
    fleet: Option<Arc<Fleet>>,
    current: Arc<watch::Sender<ChallengeList>>,
    /// Held while a list is sent, so the keeper's send and a `put` reach
    /// the proxy one after the other, and the keeper always sends the
    /// newest list.
    sending: Arc<Mutex<()>>,
}

impl ChallengeRelay {
    /// The relay, and the keeper that must run for as long as it is used.
    #[cfg(test)]
    pub(crate) fn new(link: ProxyLink) -> (Self, impl Future<Output = ()> + Send + 'static) {
        Self::with_fleet(link, None)
    }

    /// As [`Self::new`], and each list also goes to the proxy of every
    /// connected worker.
    pub(crate) fn with_fleet(
        link: ProxyLink,
        fleet: Option<Arc<Fleet>>,
    ) -> (Self, impl Future<Output = ()> + Send + 'static) {
        let current = Arc::new(watch::Sender::new(ChallengeList::default()));
        let sending = Arc::new(Mutex::new(()));
        let keeper = keep(
            link.clone(),
            fleet.clone(),
            current.subscribe(),
            Arc::clone(&sending),
            RESEND,
        );
        (
            Self {
                link,
                fleet,
                current,
                sending,
            },
            keeper,
        )
    }
}

impl Publisher for ChallengeRelay {
    async fn put(&self, list: ChallengeList) -> Result<(), String> {
        self.current.send_replace(list.clone());
        let _turn = self.sending.lock().await;
        if let Some(fleet) = &self.fleet {
            tell_workers(fleet, &list).await;
        }
        let outcome = self.link.ask(ProxyRequest::Challenges(list)).await;
        problem(&outcome).map_or(Ok(()), Err)
    }

    fn clear(&self) {
        // Only a list that holds something wakes the keeper.
        self.current.send_if_modified(|list| {
            let held = !list.as_slice().is_empty();
            if held {
                *list = ChallengeList::default();
            }
            held
        });
    }
}

/// What is wrong with the proxy's answer to a list, if anything.
fn problem(outcome: &anyhow::Result<ProxyResponse>) -> Option<String> {
    match outcome {
        Ok(ProxyResponse::Stored) => None,
        Ok(ProxyResponse::Refused) => Some("rakitra-proxy refused the challenges".to_owned()),
        Ok(_) => Some("rakitra-proxy gave an unexpected answer".to_owned()),
        Err(error) => Some(format!("rakitra-proxy was not reached: {error:#}")),
    }
}

/// How long a worker's proxy has to take a list.
const WORKER_TIMEOUT: Duration = Duration::from_secs(10);

/// Gives `list` to the proxy of every connected worker. The tokens are
/// public (the CA asks for them over plain HTTP), so every worker may hold
/// them. One that cannot be reached is logged; the order goes on.
async fn tell_workers(fleet: &Fleet, list: &ChallengeList) {
    for name in fleet.connected() {
        let answer = fleet
            .proxy(
                &name,
                ProxyRequest::Challenges(list.clone()),
                WORKER_TIMEOUT,
            )
            .await;
        if !matches!(answer, Ok(ProxyResponse::Stored)) {
            warn!(server = %name, ?answer, "a worker's proxy did not take the ACME challenges");
        }
    }
}

/// Sends an empty list once the list is emptied, and the list again every
/// `period` while it holds anything.
async fn keep(
    link: ProxyLink,
    fleet: Option<Arc<Fleet>>,
    mut list: watch::Receiver<ChallengeList>,
    sending: Arc<Mutex<()>>,
    period: Duration,
) {
    let mut tick = interval(period);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    // The first tick is at once, and there is nothing to send yet.
    tick.tick().await;
    loop {
        let send = tokio::select! {
            changed = list.changed() => {
                if changed.is_err() {
                    return;
                }
                // A new list was sent by `put`; only its removal is ours.
                list.borrow_and_update().as_slice().is_empty()
            }
            _ = tick.tick() => !list.borrow().as_slice().is_empty(),
        };
        if !send {
            continue;
        }
        let _turn = sending.lock().await;
        // Read after the turn is won: a `put` that went first is the newest.
        let now = list.borrow().clone();
        if let Some(fleet) = &fleet {
            tell_workers(fleet, &now).await;
        }
        let outcome = link.ask(ProxyRequest::Challenges(now)).await;
        if let Some(problem) = problem(&outcome) {
            warn!(%problem, "rakitra-proxy did not take the ACME challenges");
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::path::PathBuf;

    use rakitra_core::Hostname;
    use rakitra_ipc::proxy::{AcmeToken, Challenge, KeyAuthorization, proxy_limits};
    use rakitra_ipc::{Envelope, receive, send};
    use tokio::net::UnixListener;

    use super::*;
    use crate::socket::own_uid;

    /// A stand-in for the proxy that keeps every challenge list it is sent.
    struct FakeProxy {
        _dir: tempfile::TempDir,
        socket: PathBuf,
        lists: Arc<std::sync::Mutex<Vec<ProxyRequest>>>,
        arrivals: tokio::sync::mpsc::UnboundedReceiver<()>,
        task: tokio::task::JoinHandle<()>,
    }

    impl FakeProxy {
        fn start(answer: ProxyResponse) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let socket = dir.path().join("proxy.sock");
            let listener = UnixListener::bind(&socket).unwrap();
            let lists = Arc::<std::sync::Mutex<Vec<ProxyRequest>>>::default();
            let kept = Arc::clone(&lists);
            let (told, arrivals) = tokio::sync::mpsc::unbounded_channel();
            let task = tokio::spawn(async move {
                loop {
                    let (mut stream, _) = listener.accept().await.unwrap();
                    let request: Envelope<ProxyRequest> =
                        receive(&mut stream, proxy_limits()).await.unwrap();
                    kept.lock().unwrap().push(request.body().clone());
                    told.send(()).unwrap();
                    let reply = Envelope::new(request.id(), answer.clone());
                    send(&mut stream, &reply, proxy_limits()).await.unwrap();
                }
            });
            Self {
                _dir: dir,
                socket,
                lists,
                arrivals,
                task,
            }
        }

        fn link(&self) -> ProxyLink {
            ProxyLink {
                socket: self.socket.clone(),
                uid: own_uid().unwrap(),
            }
        }

        /// Waits until one more list has arrived.
        async fn arrival(&mut self) {
            tokio::time::timeout(Duration::from_secs(10), self.arrivals.recv())
                .await
                .expect("waited too long")
                .unwrap();
        }

        fn received(&self) -> Vec<ProxyRequest> {
            self.lists.lock().unwrap().clone()
        }
    }

    impl Drop for FakeProxy {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    fn sent(list: ChallengeList) -> ProxyRequest {
        ProxyRequest::Challenges(list)
    }

    fn one() -> ChallengeList {
        let host: Hostname = "app.example.com".parse().unwrap();
        let token = "abc".to_owned();
        let challenge = Challenge::Http01 {
            host,
            token: AcmeToken::try_from(token).unwrap(),
            key_authorization: KeyAuthorization::try_from("abc.thumb".to_owned()).unwrap(),
        };
        ChallengeList::try_from(vec![challenge]).unwrap()
    }

    /// Lets the keeper run, in paused time, until it has nothing to do.
    async fn settle() {
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
    }

    #[tokio::test]
    async fn put_returns_once_the_proxy_stored_the_list() {
        rakitra_testkit::log::init();
        let proxy = FakeProxy::start(ProxyResponse::Stored);
        let (relay, _keeper) = ChallengeRelay::new(proxy.link());
        relay.put(one()).await.unwrap();
        assert_eq!(proxy.received(), vec![sent(one())]);
    }

    #[tokio::test]
    async fn put_fails_when_the_proxy_refuses() {
        rakitra_testkit::log::init();
        let proxy = FakeProxy::start(ProxyResponse::Refused);
        let (relay, _keeper) = ChallengeRelay::new(proxy.link());
        let error = relay.put(one()).await.unwrap_err();
        assert!(error.contains("refused"), "{error}");
    }

    #[tokio::test]
    async fn put_fails_on_an_answer_that_is_not_stored() {
        rakitra_testkit::log::init();
        let proxy = FakeProxy::start(ProxyResponse::Failed);
        let (relay, _keeper) = ChallengeRelay::new(proxy.link());
        let error = relay.put(one()).await.unwrap_err();
        assert!(error.contains("unexpected"), "{error}");
    }

    #[tokio::test]
    async fn put_fails_when_no_proxy_listens() {
        rakitra_testkit::log::init();
        let dir = tempfile::tempdir().unwrap();
        let link = ProxyLink {
            socket: dir.path().join("none.sock"),
            uid: own_uid().unwrap(),
        };
        let (relay, _keeper) = ChallengeRelay::new(link);
        let error = relay.put(one()).await.unwrap_err();
        assert!(error.contains("not reached"), "{error}");
    }

    #[test]
    fn only_stored_is_a_good_answer() {
        rakitra_testkit::log::init();
        assert_eq!(problem(&Ok(ProxyResponse::Stored)), None);
        let refused = problem(&Ok(ProxyResponse::Refused)).unwrap();
        assert!(refused.contains("refused"), "{refused}");
        let other = problem(&Ok(ProxyResponse::Failed)).unwrap();
        assert!(other.contains("unexpected"), "{other}");
        let down = problem(&Err(anyhow::anyhow!("no socket"))).unwrap();
        assert!(down.contains("not reached"), "{down}");
        assert!(down.contains("no socket"), "{down}");
    }

    /// What each worker was asked, in order.
    type Asked = Arc<std::sync::Mutex<Vec<(String, crate::fleet::Task)>>>;

    /// A fleet of two workers: `edge-1` takes lists, `edge-2` cannot be
    /// reached by its proxy. What each was asked is kept.
    fn workers() -> (Arc<Fleet>, Vec<crate::fleet::Registration>, Asked) {
        use rakitra_link::ProxyOutcome;
        let fleet = Fleet::new();
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut registrations = Vec::new();
        for (name, takes) in [("edge-1", true), ("edge-2", false)] {
            let (registration, mut incoming) = fleet.register(&name.parse().unwrap());
            registrations.push(registration);
            let record = Arc::clone(&seen);
            tokio::spawn(async move {
                while let Some(call) = incoming.recv().await {
                    record
                        .lock()
                        .unwrap()
                        .push((name.to_owned(), call.task.clone()));
                    call.finish_proxy(if takes {
                        ProxyOutcome::Answered {
                            response: ProxyResponse::Stored,
                        }
                    } else {
                        ProxyOutcome::Unavailable
                    });
                }
            });
        }
        (fleet, registrations, seen)
    }

    #[tokio::test(start_paused = true)]
    async fn every_connected_worker_is_told_and_one_that_cannot_take_it_does_not_stop_the_order() {
        rakitra_testkit::log::init();
        let mut proxy = FakeProxy::start(ProxyResponse::Stored);
        let (fleet, _registrations, seen) = workers();
        let (relay, keeper) = ChallengeRelay::with_fleet(proxy.link(), Some(fleet));
        let keeper = tokio::spawn(keeper);

        relay.put(one()).await.unwrap();
        proxy.arrival().await;
        relay.clear();
        proxy.arrival().await;

        let seen = seen.lock().unwrap();
        for name in ["edge-1", "edge-2"] {
            let asked: Vec<_> = seen
                .iter()
                .filter(|(who, _)| who == name)
                .map(|(_, task)| task.clone())
                .collect();
            assert_eq!(
                asked,
                vec![
                    crate::fleet::Task::Proxy(sent(one())),
                    crate::fleet::Task::Proxy(sent(ChallengeList::default())),
                ],
                "{name}: the list, then its removal by the keeper"
            );
        }
        keeper.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn only_a_worker_that_did_not_take_the_list_is_logged() {
        let log = rakitra_testkit::log::capture();
        let (fleet, _registrations, _seen) = workers();
        tell_workers(&fleet, &one()).await;
        let text = log.text();
        assert!(text.contains("did not take the ACME challenges"), "{text}");
        assert!(text.contains("edge-2"), "{text}");
        assert!(!text.contains("edge-1"), "{text}");
    }

    #[tokio::test(start_paused = true)]
    async fn the_keeper_sends_an_empty_list_after_clear() {
        rakitra_testkit::log::init();
        let mut proxy = FakeProxy::start(ProxyResponse::Stored);
        let (relay, keeper) = ChallengeRelay::new(proxy.link());
        let keeper = tokio::spawn(keeper);
        relay.put(one()).await.unwrap();
        proxy.arrival().await;
        relay.clear();
        proxy.arrival().await;
        assert_eq!(
            proxy.received(),
            vec![sent(one()), sent(ChallengeList::default())]
        );
        keeper.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn clear_of_an_empty_list_and_a_put_are_not_sent_by_the_keeper() {
        rakitra_testkit::log::init();
        let mut proxy = FakeProxy::start(ProxyResponse::Stored);
        let (relay, keeper) = ChallengeRelay::new(proxy.link());
        let keeper = tokio::spawn(keeper);
        relay.clear();
        settle().await;
        relay.put(one()).await.unwrap();
        proxy.arrival().await;
        settle().await;
        assert_eq!(proxy.received(), vec![sent(one())]);
        keeper.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn the_keeper_sends_an_active_list_again_and_an_empty_one_never() {
        rakitra_testkit::log::init();
        let mut proxy = FakeProxy::start(ProxyResponse::Stored);
        let (relay, keeper) = ChallengeRelay::new(proxy.link());
        let keeper = tokio::spawn(keeper);
        tokio::time::advance(RESEND * 2).await;
        settle().await;
        assert!(proxy.received().is_empty(), "nothing is active");
        relay.put(one()).await.unwrap();
        proxy.arrival().await;
        tokio::time::advance(RESEND).await;
        proxy.arrival().await;
        assert_eq!(proxy.received(), vec![sent(one()), sent(one())]);
        keeper.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn the_keeper_survives_a_proxy_that_refuses() {
        rakitra_testkit::log::init();
        let mut proxy = FakeProxy::start(ProxyResponse::Refused);
        let (relay, keeper) = ChallengeRelay::new(proxy.link());
        let keeper = tokio::spawn(keeper);
        assert!(relay.put(one()).await.is_err());
        proxy.arrival().await;
        tokio::time::advance(RESEND).await;
        proxy.arrival().await;
        settle().await;
        assert!(!keeper.is_finished());
        keeper.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn the_keeper_ends_with_the_relay() {
        rakitra_testkit::log::init();
        let proxy = FakeProxy::start(ProxyResponse::Stored);
        let (relay, keeper) = ChallengeRelay::new(proxy.link());
        let keeper = tokio::spawn(keeper);
        drop(relay);
        settle().await;
        assert!(keeper.is_finished());
    }
}
