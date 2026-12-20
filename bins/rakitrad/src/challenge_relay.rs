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
use tokio::sync::watch;
use tokio::time::{MissedTickBehavior, interval};
use tracing::warn;

use crate::acme::Publisher;
use crate::proxy_routes::ProxyLink;

/// How often an active list is sent again; well inside the proxy's 10
/// minutes.
pub(crate) const RESEND: Duration = Duration::from_secs(30);

/// A [`Publisher`] that talks to the proxy.
#[derive(Debug, Clone)]
pub(crate) struct ChallengeRelay {
    link: ProxyLink,
    current: Arc<watch::Sender<ChallengeList>>,
}

impl ChallengeRelay {
    /// The relay, and the keeper that must run for as long as it is used.
    pub(crate) fn new(link: ProxyLink) -> (Self, impl Future<Output = ()> + Send + 'static) {
        let current = Arc::new(watch::Sender::new(ChallengeList::default()));
        let keeper = keep(link.clone(), current.subscribe(), RESEND);
        (Self { link, current }, keeper)
    }
}

impl Publisher for ChallengeRelay {
    async fn put(&self, list: ChallengeList) -> Result<(), String> {
        self.current.send_replace(list.clone());
        match self.link.ask(ProxyRequest::Challenges(list)).await {
            Ok(ProxyResponse::Stored) => Ok(()),
            Ok(ProxyResponse::Refused) => Err("rakitra-proxy refused the challenges".to_owned()),
            Ok(_) => Err("rakitra-proxy gave an unexpected answer".to_owned()),
            Err(error) => Err(format!("rakitra-proxy was not reached: {error:#}")),
        }
    }

    fn clear(&self) {
        self.current.send_replace(ChallengeList::default());
    }
}

/// Sends an empty list once the list is emptied, and the list again every
/// `period` while it holds anything.
async fn keep(link: ProxyLink, mut list: watch::Receiver<ChallengeList>, period: Duration) {
    let mut tick = interval(period);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    // The first tick is at once, and there is nothing to send yet.
    tick.tick().await;
    let mut last_failed = false;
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
        let now = list.borrow().clone();
        let outcome = link.ask(ProxyRequest::Challenges(now)).await;
        let failed = !matches!(outcome, Ok(ProxyResponse::Stored));
        if failed && !last_failed {
            warn!("rakitra-proxy did not take the ACME challenges");
        }
        last_failed = failed;
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Mutex;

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
        lists: Arc<Mutex<Vec<ChallengeList>>>,
        task: tokio::task::JoinHandle<()>,
    }

    impl FakeProxy {
        fn start(answer: ProxyResponse) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let socket = dir.path().join("proxy.sock");
            let listener = UnixListener::bind(&socket).unwrap();
            let lists = Arc::<Mutex<Vec<ChallengeList>>>::default();
            let kept = Arc::clone(&lists);
            let task = tokio::spawn(async move {
                loop {
                    let (mut stream, _) = listener.accept().await.unwrap();
                    let request: Envelope<ProxyRequest> =
                        receive(&mut stream, proxy_limits()).await.unwrap();
                    let ProxyRequest::Challenges(list) = request.body().clone() else {
                        panic!("only challenges are sent");
                    };
                    kept.lock().unwrap().push(list);
                    let reply = Envelope::new(request.id(), answer.clone());
                    send(&mut stream, &reply, proxy_limits()).await.unwrap();
                }
            });
            Self {
                _dir: dir,
                socket,
                lists,
                task,
            }
        }

        fn link(&self) -> ProxyLink {
            ProxyLink {
                socket: self.socket.clone(),
                uid: own_uid().unwrap(),
            }
        }

        fn received(&self) -> Vec<ChallengeList> {
            self.lists.lock().unwrap().clone()
        }
    }

    impl Drop for FakeProxy {
        fn drop(&mut self) {
            self.task.abort();
        }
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
        let proxy = FakeProxy::start(ProxyResponse::Stored);
        let (relay, _keeper) = ChallengeRelay::new(proxy.link());
        relay.put(one()).await.unwrap();
        assert_eq!(proxy.received(), vec![one()]);
    }

    #[tokio::test]
    async fn put_fails_when_the_proxy_refuses() {
        let proxy = FakeProxy::start(ProxyResponse::Refused);
        let (relay, _keeper) = ChallengeRelay::new(proxy.link());
        let error = relay.put(one()).await.unwrap_err();
        assert!(error.contains("refused"), "{error}");
    }

    #[tokio::test]
    async fn put_fails_on_an_answer_that_is_not_stored() {
        let proxy = FakeProxy::start(ProxyResponse::Failed);
        let (relay, _keeper) = ChallengeRelay::new(proxy.link());
        let error = relay.put(one()).await.unwrap_err();
        assert!(error.contains("unexpected"), "{error}");
    }

    #[tokio::test]
    async fn put_fails_when_no_proxy_listens() {
        let dir = tempfile::tempdir().unwrap();
        let link = ProxyLink {
            socket: dir.path().join("none.sock"),
            uid: own_uid().unwrap(),
        };
        let (relay, _keeper) = ChallengeRelay::new(link);
        let error = relay.put(one()).await.unwrap_err();
        assert!(error.contains("not reached"), "{error}");
    }

    #[tokio::test(start_paused = true)]
    async fn the_keeper_sends_an_empty_list_after_clear() {
        let proxy = FakeProxy::start(ProxyResponse::Stored);
        let (relay, keeper) = ChallengeRelay::new(proxy.link());
        let keeper = tokio::spawn(keeper);
        relay.put(one()).await.unwrap();
        settle().await;
        assert_eq!(proxy.received().len(), 1, "a put is not sent twice");
        relay.clear();
        settle().await;
        assert_eq!(proxy.received(), vec![one(), ChallengeList::default()]);
        keeper.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn the_keeper_sends_an_active_list_again_and_an_empty_one_never() {
        let proxy = FakeProxy::start(ProxyResponse::Stored);
        let (relay, keeper) = ChallengeRelay::new(proxy.link());
        let keeper = tokio::spawn(keeper);
        tokio::time::advance(RESEND * 2).await;
        settle().await;
        assert!(proxy.received().is_empty(), "nothing is active");
        relay.put(one()).await.unwrap();
        tokio::time::advance(RESEND).await;
        settle().await;
        assert_eq!(proxy.received(), vec![one(), one()]);
        keeper.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn the_keeper_survives_a_proxy_that_is_down() {
        let dir = tempfile::tempdir().unwrap();
        let link = ProxyLink {
            socket: dir.path().join("none.sock"),
            uid: own_uid().unwrap(),
        };
        let (relay, keeper) = ChallengeRelay::new(link);
        let keeper = tokio::spawn(keeper);
        relay.clear();
        settle().await;
        relay.clear();
        settle().await;
        assert!(!keeper.is_finished());
        keeper.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn the_keeper_ends_with_the_relay() {
        let proxy = FakeProxy::start(ProxyResponse::Stored);
        let (relay, keeper) = ChallengeRelay::new(proxy.link());
        let keeper = tokio::spawn(keeper);
        drop(relay);
        settle().await;
        assert!(keeper.is_finished());
    }
}
