//! The client end of `helper.sock`.

use std::path::PathBuf;

use rakitra_core::RequestId;
use rakitra_ipc::helper::{HelperRequest, HelperResponse, helper_answer_limits, helper_limits};
use rakitra_ipc::{Envelope, IpcError, receive, require_peer_uid, send};
use tokio::net::UnixStream;

use crate::RuntimeError;

/// Where `rakitra-helper` listens.
pub const DEFAULT_HELPER_SOCKET: &str = "/run/rakitra/helper/helper.sock";

/// The uid of root, which `rakitra-helper` runs as.
const ROOT_UID: u32 = 0;

/// Asks `rakitra-helper` to do things, one request per connection
/// (ADR 0002).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelperClient {
    socket: PathBuf,
    helper_uid: u32,
}

impl Default for HelperClient {
    /// The helper at [`DEFAULT_HELPER_SOCKET`].
    fn default() -> Self {
        Self::new(PathBuf::from(DEFAULT_HELPER_SOCKET))
    }
}

impl HelperClient {
    /// A client for the helper listening on `socket`, which must run as
    /// root: `rakitrad` sends nothing to another process that happens to
    /// listen on that path.
    #[must_use]
    pub const fn new(socket: PathBuf) -> Self {
        Self {
            socket,
            helper_uid: ROOT_UID,
        }
    }

    /// A client that expects the helper to run as `uid`. For tests, which
    /// cannot run a helper as root.
    #[doc(hidden)]
    #[must_use]
    pub const fn expecting_uid(socket: PathBuf, uid: u32) -> Self {
        Self {
            socket,
            helper_uid: uid,
        }
    }

    /// Sends `request` and waits for the answer, for as long as the
    /// longest request takes (`HELPER_ANSWER_TIMEOUT`).
    ///
    /// # Errors
    ///
    /// The socket cannot be reached, the peer is not the helper, or the
    /// exchange fails (see [`IpcError`]).
    pub async fn ask(&self, request: HelperRequest) -> Result<HelperResponse, IpcError> {
        let mut stream = UnixStream::connect(&self.socket)
            .await
            .map_err(IpcError::Io)?;
        require_peer_uid(&stream, self.helper_uid)?;
        let id = RequestId::generate();
        send(&mut stream, &Envelope::new(id, request), helper_limits()).await?;
        let answer: Envelope<HelperResponse> = receive(&mut stream, helper_answer_limits()).await?;
        Ok(answer.into_body())
    }

    /// Sends a request that changes the system and turns the answer into a
    /// result.
    pub(crate) async fn carry_out(&self, request: HelperRequest) -> Result<(), RuntimeError> {
        match self.ask(request).await.map_err(RuntimeError::Helper)? {
            HelperResponse::Done => Ok(()),
            HelperResponse::Failed { reason } => Err(RuntimeError::Refused(reason)),
            HelperResponse::Pong | HelperResponse::Version { .. } => {
                Err(RuntimeError::UnexpectedAnswer)
            }
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
pub(crate) mod tests {
    use std::path::Path;
    use std::sync::{Arc, Mutex};

    use rakitra_ipc::helper::HelperFailure;
    use tokio::net::UnixListener;

    use super::*;

    /// A stand-in for the helper: records each request and answers with the
    /// next scripted response.
    pub(crate) struct FakeHelper {
        pub(crate) _dir: tempfile::TempDir,
        pub(crate) socket: PathBuf,
        pub(crate) asked: Arc<Mutex<Vec<HelperRequest>>>,
        pub(crate) task: tokio::task::JoinHandle<()>,
    }

    impl FakeHelper {
        pub(crate) fn start(answers: Vec<HelperResponse>) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let socket = dir.path().join("helper.sock");
            let listener = UnixListener::bind(&socket).unwrap();
            let asked = Arc::new(Mutex::new(Vec::new()));
            let task = tokio::spawn({
                let asked = Arc::clone(&asked);
                async move {
                    for answer in answers {
                        let (mut stream, _) = listener.accept().await.unwrap();
                        let request: Envelope<HelperRequest> =
                            receive(&mut stream, helper_limits()).await.unwrap();
                        asked.lock().unwrap().push(request.body().clone());
                        let reply = Envelope::new(request.id(), answer);
                        send(&mut stream, &reply, helper_limits()).await.unwrap();
                    }
                }
            });
            Self {
                _dir: dir,
                socket,
                asked,
                task,
            }
        }

        pub(crate) fn client(&self) -> HelperClient {
            HelperClient::expecting_uid(self.socket.clone(), own_uid())
        }

        pub(crate) fn asked(&self) -> Vec<HelperRequest> {
            self.asked.lock().unwrap().clone()
        }
    }

    pub(crate) fn own_uid() -> u32 {
        rakitra_testkit::own_uid().unwrap()
    }

    #[test]
    fn the_default_client_talks_to_root_on_the_helper_socket() {
        let client = HelperClient::default();
        assert_eq!(client.socket, Path::new("/run/rakitra/helper/helper.sock"));
        assert_eq!(client.helper_uid, 0);
    }

    #[tokio::test]
    async fn a_request_gets_its_answer() {
        let helper = FakeHelper::start(vec![HelperResponse::Pong]);

        let answer = helper.client().ask(HelperRequest::Ping).await.unwrap();

        assert_eq!(answer, HelperResponse::Pong);
        assert_eq!(helper.asked(), [HelperRequest::Ping]);
    }

    #[tokio::test]
    async fn a_helper_that_is_not_root_is_not_talked_to() {
        let helper = FakeHelper::start(vec![HelperResponse::Pong]);
        let client = HelperClient::new(helper.socket.clone());

        let error = client.ask(HelperRequest::Ping).await.unwrap_err();

        assert!(
            matches!(error, IpcError::PeerNotAllowed { allowed: 0, .. }),
            "{error:?}"
        );
        assert_eq!(helper.asked(), []);
        helper.task.abort();
    }

    #[tokio::test]
    async fn a_missing_socket_is_an_io_error() {
        let dir = tempfile::tempdir().unwrap();
        let client = HelperClient::expecting_uid(dir.path().join("none.sock"), own_uid());

        let error = client.ask(HelperRequest::Ping).await.unwrap_err();

        assert!(matches!(error, IpcError::Io(_)), "{error:?}");
    }

    #[tokio::test]
    async fn answers_become_results() {
        let helper = FakeHelper::start(vec![
            HelperResponse::Done,
            HelperResponse::Failed {
                reason: HelperFailure::InUse,
            },
            HelperResponse::Pong,
            HelperResponse::Version {
                version: "0.1.0".to_owned(),
                protocol: 2,
            },
        ]);
        let client = helper.client();
        let request = || HelperRequest::RemoveAppData {
            app: "web".parse().unwrap(),
        };

        assert!(client.carry_out(request()).await.is_ok());
        assert!(matches!(
            client.carry_out(request()).await,
            Err(RuntimeError::Refused(HelperFailure::InUse))
        ));
        for _ in 0..2 {
            assert!(matches!(
                client.carry_out(request()).await,
                Err(RuntimeError::UnexpectedAnswer)
            ));
        }
    }

    #[tokio::test]
    async fn a_helper_that_hangs_up_is_a_helper_error() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("helper.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let task = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            drop(stream);
        });
        let client = HelperClient::expecting_uid(socket, own_uid());
        let request = HelperRequest::CreateAppUser {
            app: "web".parse().unwrap(),
        };

        let error = client.carry_out(request).await.unwrap_err();

        assert!(matches!(error, RuntimeError::Helper(_)), "{error:?}");
        task.await.unwrap();
    }
}
