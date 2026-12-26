//! The workers that are connected now, and asking their helpers to do
//! things (ADR 0030).
//!
//! Each open channel registers itself under its worker's name. [`Fleet::ask`]
//! hands a request to that channel's session, which sends it as a
//! [`rakitra_link::Message::Call`] and gives back the worker's answer. A
//! worker that is not connected, or that stops being, is an error the
//! caller sees at once: nothing is queued for a worker that is away.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use rakitra_core::ServerName;
use rakitra_ipc::helper::{HelperRequest, HelperResponse};
use rakitra_ipc::proxy::{ProxyRequest, ProxyResponse};
use rakitra_link::{DiskOutcome, DiskRequest, Outcome, ProxyOutcome};
use tokio::sync::{mpsc, oneshot};

/// How many calls may wait to be sent on one channel.
pub(crate) const QUEUE: usize = 16;

/// How many calls may be open on one channel at once.
pub(crate) const OPEN_CALLS: usize = 32;

/// Why a call to a worker did not get an answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CallError {
    /// The worker is not connected.
    Away,
    /// The channel is already carrying as many calls as it takes.
    Busy,
    /// The worker did not answer in time.
    TimedOut,
    /// The worker could not reach its helper in time.
    Unavailable,
    /// The worker does not pass this request on.
    NotAllowed,
    /// The request does not fit a frame of the channel.
    TooLarge,
    /// The channel closed before the answer came.
    Closed,
}

impl std::fmt::Display for CallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Away => "the worker is not connected",
            Self::Busy => "the worker has too many calls open",
            Self::TimedOut => "the worker did not answer in time",
            Self::Unavailable => "the worker could not reach its helper or proxy",
            Self::NotAllowed => "the worker does not pass this request on",
            Self::TooLarge => "the request is larger than the channel carries",
            Self::Closed => "the channel to the worker closed",
        })
    }
}

impl std::error::Error for CallError {}

/// What a session is asked to carry to its worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Task {
    /// A request for the worker's helper.
    Helper(HelperRequest),
    /// Work on the worker's own disk.
    Disk(DiskRequest),
    /// A request for the worker's proxy.
    Proxy(ProxyRequest),
}

/// What the worker answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Answer {
    Helper(HelperResponse),
    Disk(DiskOutcome),
    Proxy(ProxyResponse),
}

/// A call on its way to a session.
pub(crate) struct Outgoing {
    pub(crate) task: Task,
    pub(crate) answer: oneshot::Sender<Result<Answer, CallError>>,
}

impl Outgoing {
    /// Delivers what came of a helper call. `false` when this call was not
    /// one: the worker answered the wrong kind, and the call fails.
    pub(crate) fn finish(self, outcome: Outcome) -> bool {
        if !matches!(self.task, Task::Helper(_)) {
            self.fail(CallError::Closed);
            return false;
        }
        let result = match outcome {
            Outcome::Answered { response } => Ok(Answer::Helper(response)),
            Outcome::Unavailable => Err(CallError::Unavailable),
            Outcome::NotAllowed => Err(CallError::NotAllowed),
            Outcome::Busy => Err(CallError::Busy),
        };
        // The asker may have given up.
        let _ = self.answer.send(result);
        true
    }

    /// Delivers what came of disk work; `false` as for [`Self::finish`].
    pub(crate) fn finish_disk(self, outcome: DiskOutcome) -> bool {
        if !matches!(self.task, Task::Disk(_)) {
            self.fail(CallError::Closed);
            return false;
        }
        let result = match outcome {
            DiskOutcome::Busy => Err(CallError::Busy),
            other => Ok(Answer::Disk(other)),
        };
        let _ = self.answer.send(result);
        true
    }

    /// Delivers what came of a proxy call; `false` as for [`Self::finish`].
    pub(crate) fn finish_proxy(self, outcome: ProxyOutcome) -> bool {
        if !matches!(self.task, Task::Proxy(_)) {
            self.fail(CallError::Closed);
            return false;
        }
        let result = match outcome {
            ProxyOutcome::Answered { response } => Ok(Answer::Proxy(response)),
            ProxyOutcome::Unavailable => Err(CallError::Unavailable),
            ProxyOutcome::Busy => Err(CallError::Busy),
        };
        let _ = self.answer.send(result);
        true
    }

    /// Delivers a failure.
    pub(crate) fn fail(self, error: CallError) {
        let _ = self.answer.send(Err(error));
    }
}

struct Link {
    generation: u64,
    calls: mpsc::Sender<Outgoing>,
}

#[derive(Default)]
struct Table {
    next: u64,
    links: HashMap<String, Link>,
}

/// The connected workers.
#[derive(Default)]
pub(crate) struct Fleet {
    table: Mutex<Table>,
}

/// A channel's place in the [`Fleet`]; leaving it empties the place, unless
/// a newer channel of the same worker already took it.
pub(crate) struct Registration {
    fleet: Arc<Fleet>,
    name: String,
    generation: u64,
}

impl Drop for Registration {
    fn drop(&mut self) {
        let mut table = self
            .fleet
            .table
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if table
            .links
            .get(&self.name)
            .is_some_and(|link| link.generation == self.generation)
        {
            table.links.remove(&self.name);
        }
    }
}

impl std::fmt::Debug for Fleet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Fleet").finish_non_exhaustive()
    }
}

impl Fleet {
    /// A fleet with no worker in it.
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Enters a new channel of `name`. A channel of the same worker that is
    /// still open is replaced: its calls fail with [`CallError::Closed`]
    /// when its session ends.
    pub(crate) fn register(
        self: &Arc<Self>,
        name: &ServerName,
    ) -> (Registration, mpsc::Receiver<Outgoing>) {
        let (calls, incoming) = mpsc::channel(QUEUE);
        let mut table = self.table.lock().unwrap_or_else(PoisonError::into_inner);
        table.next = table.next.wrapping_add(1);
        let generation = table.next;
        table
            .links
            .insert(name.as_str().to_owned(), Link { generation, calls });
        drop(table);
        (
            Registration {
                fleet: Arc::clone(self),
                name: name.as_str().to_owned(),
                generation,
            },
            incoming,
        )
    }

    /// The names of the workers that are connected now.
    pub(crate) fn connected(&self) -> Vec<ServerName> {
        self.table
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .links
            .keys()
            .filter_map(|name| name.parse().ok())
            .collect()
    }

    /// Whether `name` is connected.
    pub(crate) fn is_connected(&self, name: &ServerName) -> bool {
        self.table
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .links
            .contains_key(name.as_str())
    }

    /// Asks the helper of worker `name` to carry out `request`, waiting at
    /// most `timeout` for the answer.
    ///
    /// # Errors
    ///
    /// [`CallError`], by what went wrong.
    pub(crate) async fn ask(
        &self,
        name: &ServerName,
        request: HelperRequest,
        timeout: Duration,
    ) -> Result<HelperResponse, CallError> {
        match self.send(name, Task::Helper(request), timeout).await? {
            Answer::Helper(response) => Ok(response),
            Answer::Disk(_) | Answer::Proxy(_) => Err(CallError::Closed),
        }
    }

    /// Asks worker `name` to do `request` on its disk, waiting at most
    /// `timeout` for the answer.
    ///
    /// # Errors
    ///
    /// [`CallError`], by what went wrong.
    pub(crate) async fn work(
        &self,
        name: &ServerName,
        request: DiskRequest,
        timeout: Duration,
    ) -> Result<DiskOutcome, CallError> {
        match self.send(name, Task::Disk(request), timeout).await? {
            Answer::Disk(outcome) => Ok(outcome),
            Answer::Helper(_) | Answer::Proxy(_) => Err(CallError::Closed),
        }
    }

    /// Asks the proxy of worker `name` to carry out `request`, waiting at
    /// most `timeout` for the answer (ADR 0034).
    ///
    /// # Errors
    ///
    /// [`CallError`], by what went wrong.
    pub(crate) async fn proxy(
        &self,
        name: &ServerName,
        request: ProxyRequest,
        timeout: Duration,
    ) -> Result<ProxyResponse, CallError> {
        match self.send(name, Task::Proxy(request), timeout).await? {
            Answer::Proxy(response) => Ok(response),
            Answer::Helper(_) | Answer::Disk(_) => Err(CallError::Closed),
        }
    }

    async fn send(
        &self,
        name: &ServerName,
        task: Task,
        timeout: Duration,
    ) -> Result<Answer, CallError> {
        let calls = self
            .table
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .links
            .get(name.as_str())
            .map(|link| link.calls.clone())
            .ok_or(CallError::Away)?;
        let (answer, waiting) = oneshot::channel();
        calls
            .try_send(Outgoing { task, answer })
            .map_err(|error| match error {
                mpsc::error::TrySendError::Full(_) => CallError::Busy,
                mpsc::error::TrySendError::Closed(_) => CallError::Away,
            })?;
        // Held while waiting, it would keep a replaced channel open.
        drop(calls);
        match tokio::time::timeout(timeout, waiting).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(CallError::Closed),
            Err(_) => Err(CallError::TimedOut),
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn a_fleet_prints_its_name_and_not_its_workers() {
        assert_eq!(format!("{:?}", Fleet::new()), "Fleet { .. }");
    }

    fn name(text: &str) -> ServerName {
        text.parse().unwrap()
    }

    #[tokio::test]
    async fn a_worker_that_is_not_connected_is_away() {
        rakitra_testkit::log::init();
        let fleet = Fleet::new();

        let asked = fleet
            .ask(&name("edge-1"), HelperRequest::Ping, Duration::from_secs(1))
            .await;

        assert_eq!(asked, Err(CallError::Away));
        assert!(!fleet.is_connected(&name("edge-1")));
    }

    #[tokio::test]
    async fn a_call_reaches_the_session_and_its_answer_comes_back() {
        rakitra_testkit::log::init();
        let fleet = Fleet::new();
        let (_registration, mut incoming) = fleet.register(&name("edge-1"));
        let session = tokio::spawn(async move {
            let call = incoming.recv().await.unwrap();
            assert_eq!(call.task, Task::Helper(HelperRequest::Version));
            call.finish(Outcome::Answered {
                response: HelperResponse::Pong,
            });
        });

        let asked = fleet
            .ask(
                &name("edge-1"),
                HelperRequest::Version,
                Duration::from_secs(5),
            )
            .await;

        assert_eq!(asked, Ok(HelperResponse::Pong));
        session.await.unwrap();
    }

    #[tokio::test]
    async fn a_proxy_call_reaches_the_session_and_its_answer_comes_back() {
        rakitra_testkit::log::init();
        let fleet = Fleet::new();
        let (_registration, mut incoming) = fleet.register(&name("edge-1"));
        let session = tokio::spawn(async move {
            let call = incoming.recv().await.unwrap();
            assert_eq!(call.task, Task::Proxy(ProxyRequest::Status));
            call.finish_proxy(ProxyOutcome::Answered {
                response: ProxyResponse::Stored,
            });
        });

        let asked = fleet
            .proxy(
                &name("edge-1"),
                ProxyRequest::Status,
                Duration::from_secs(5),
            )
            .await;

        assert_eq!(asked, Ok(ProxyResponse::Stored));
        assert_eq!(fleet.connected(), [name("edge-1")]);
        session.await.unwrap();
    }

    #[tokio::test]
    async fn a_proxy_that_is_not_there_or_busy_fails_the_call() {
        rakitra_testkit::log::init();
        let fleet = Fleet::new();
        let (_registration, mut incoming) = fleet.register(&name("edge-1"));
        let session = tokio::spawn(async move {
            let call = incoming.recv().await.unwrap();
            call.finish_proxy(ProxyOutcome::Unavailable);
            let call = incoming.recv().await.unwrap();
            call.finish_proxy(ProxyOutcome::Busy);
            let call = incoming.recv().await.unwrap();
            // A proxy answer to a helper call is the wrong kind.
            assert!(!call.finish_proxy(ProxyOutcome::Busy));
        });

        for expected in [CallError::Unavailable, CallError::Busy] {
            let asked = fleet
                .proxy(
                    &name("edge-1"),
                    ProxyRequest::Status,
                    Duration::from_secs(5),
                )
                .await;
            assert_eq!(asked, Err(expected));
        }
        let asked = fleet
            .ask(&name("edge-1"), HelperRequest::Ping, Duration::from_secs(5))
            .await;
        assert_eq!(asked, Err(CallError::Closed));
        session.await.unwrap();
    }

    #[tokio::test]
    async fn disk_work_reaches_the_session_and_its_outcome_comes_back() {
        rakitra_testkit::log::init();
        let fleet = Fleet::new();
        let (_registration, mut incoming) = fleet.register(&name("edge-1"));
        let session = tokio::spawn(async move {
            let call = incoming.recv().await.unwrap();
            assert_eq!(call.task, Task::Disk(DiskRequest::Apps));
            assert!(call.finish_disk(DiskOutcome::Names {
                names: vec!["shop".to_owned()],
            }));
        });

        let asked = fleet
            .work(&name("edge-1"), DiskRequest::Apps, Duration::from_secs(5))
            .await;

        assert_eq!(
            asked,
            Ok(DiskOutcome::Names {
                names: vec!["shop".to_owned()]
            })
        );
        session.await.unwrap();
    }

    #[tokio::test]
    async fn a_busy_worker_is_an_error_not_an_outcome() {
        rakitra_testkit::log::init();
        let fleet = Fleet::new();
        let (_registration, mut incoming) = fleet.register(&name("edge-1"));
        tokio::spawn(async move {
            incoming
                .recv()
                .await
                .unwrap()
                .finish_disk(DiskOutcome::Busy)
        });

        let asked = fleet
            .work(&name("edge-1"), DiskRequest::Apps, Duration::from_secs(5))
            .await;

        assert_eq!(asked, Err(CallError::Busy));
    }

    #[tokio::test]
    async fn an_answer_of_the_wrong_kind_fails_the_call() {
        rakitra_testkit::log::init();
        let fleet = Fleet::new();
        let (_registration, mut incoming) = fleet.register(&name("edge-1"));
        tokio::spawn(async move {
            let call = incoming.recv().await.unwrap();
            assert!(!call.finish(Outcome::Busy));
        });

        let asked = fleet
            .work(&name("edge-1"), DiskRequest::Apps, Duration::from_secs(5))
            .await;

        assert_eq!(asked, Err(CallError::Closed));
    }

    #[tokio::test]
    async fn each_outcome_is_its_own_error() {
        rakitra_testkit::log::init();
        let cases = [
            (Outcome::Unavailable, CallError::Unavailable),
            (Outcome::NotAllowed, CallError::NotAllowed),
            (Outcome::Busy, CallError::Busy),
        ];
        for (outcome, expected) in cases {
            let fleet = Fleet::new();
            let (_registration, mut incoming) = fleet.register(&name("edge-1"));
            tokio::spawn(async move { incoming.recv().await.unwrap().finish(outcome) });

            let asked = fleet
                .ask(&name("edge-1"), HelperRequest::Ping, Duration::from_secs(5))
                .await;

            assert_eq!(asked, Err(expected));
        }
    }

    #[tokio::test]
    async fn a_session_that_ends_fails_the_call() {
        rakitra_testkit::log::init();
        let fleet = Fleet::new();
        let (registration, mut incoming) = fleet.register(&name("edge-1"));
        tokio::spawn(async move {
            let call = incoming.recv().await.unwrap();
            drop(call);
            drop(registration);
        });

        let asked = fleet
            .ask(&name("edge-1"), HelperRequest::Ping, Duration::from_secs(5))
            .await;

        assert_eq!(asked, Err(CallError::Closed));
    }

    #[tokio::test(start_paused = true)]
    async fn a_worker_that_does_not_answer_times_out() {
        rakitra_testkit::log::init();
        let fleet = Fleet::new();
        let (_registration, _incoming) = fleet.register(&name("edge-1"));

        let asked = fleet
            .ask(&name("edge-1"), HelperRequest::Ping, Duration::from_secs(5))
            .await;

        assert_eq!(asked, Err(CallError::TimedOut));
    }

    #[tokio::test]
    async fn a_full_queue_is_busy_and_does_not_wait() {
        rakitra_testkit::log::init();
        let fleet = Fleet::new();
        let (_registration, _incoming) = fleet.register(&name("edge-1"));
        let mut waiting = Vec::new();
        for _ in 0..QUEUE {
            let fleet = Arc::clone(&fleet);
            waiting.push(tokio::spawn(async move {
                fleet
                    .ask(
                        &name("edge-1"),
                        HelperRequest::Ping,
                        Duration::from_secs(60),
                    )
                    .await
            }));
        }
        tokio::task::yield_now().await;

        let asked = fleet
            .ask(
                &name("edge-1"),
                HelperRequest::Ping,
                Duration::from_secs(60),
            )
            .await;

        assert_eq!(asked, Err(CallError::Busy));
        for task in waiting {
            task.abort();
        }
    }

    #[tokio::test]
    async fn leaving_empties_the_place_but_not_a_newer_channels() {
        rakitra_testkit::log::init();
        let fleet = Fleet::new();
        let (old, _old_incoming) = fleet.register(&name("edge-1"));
        let (new, _new_incoming) = fleet.register(&name("edge-1"));

        drop(old);
        assert!(fleet.is_connected(&name("edge-1")));
        drop(new);

        assert!(!fleet.is_connected(&name("edge-1")));
    }
}
