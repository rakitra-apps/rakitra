//! Who is on the other end of a Unix domain socket.

use tokio::net::UnixStream;

use crate::IpcError;

/// Accepts the connection only if the peer process runs as `allowed`.
///
/// The kernel records the peer's credentials when the connection is made
/// (`SO_PEERCRED`), so the peer cannot change them afterwards. Call this
/// before reading anything from the stream.
///
/// # Errors
///
/// [`IpcError::PeerNotAllowed`] when the peer runs as another user and
/// [`IpcError::PeerCredentials`] when the kernel does not report the
/// peer's credentials.
pub fn require_peer_uid(stream: &UnixStream, allowed: u32) -> Result<(), IpcError> {
    let uid = stream.peer_cred().map_err(IpcError::PeerCredentials)?.uid();
    if uid == allowed {
        Ok(())
    } else {
        Err(IpcError::PeerNotAllowed { uid, allowed })
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::MetadataExt;

    use super::*;

    /// The uid of this test process, read from a directory it just created.
    fn own_uid() -> u32 {
        let dir = tempfile::tempdir().unwrap();
        std::fs::metadata(dir.path()).unwrap().uid()
    }

    #[tokio::test]
    async fn peer_running_as_the_allowed_user_is_accepted() {
        let (client, server) = UnixStream::pair().unwrap();

        assert!(require_peer_uid(&server, own_uid()).is_ok());
        assert!(require_peer_uid(&client, own_uid()).is_ok());
    }

    #[tokio::test]
    async fn peer_running_as_another_user_is_rejected() {
        let (_client, server) = UnixStream::pair().unwrap();
        let uid = own_uid();
        let allowed = uid.wrapping_add(1);

        let result = require_peer_uid(&server, allowed);

        assert!(
            matches!(result, Err(IpcError::PeerNotAllowed { uid: u, allowed: a }) if u == uid && a == allowed),
            "{result:?}"
        );
    }

    #[tokio::test]
    async fn rejection_message_names_both_users() {
        let error = IpcError::PeerNotAllowed {
            uid: 1000,
            allowed: 0,
        };

        assert_eq!(
            error.to_string(),
            "ipc peer runs as uid 1000, only uid 0 is allowed"
        );
    }

    #[tokio::test]
    async fn peer_check_still_works_after_the_peer_hung_up() {
        let (client, server) = UnixStream::pair().unwrap();
        drop(client);

        assert!(require_peer_uid(&server, own_uid()).is_ok());
    }
}
