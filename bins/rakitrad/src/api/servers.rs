//! The join of a worker (step 7.1, ADR 0026): `POST /v1/agent/join`. It
//! takes no session and no CSRF token: the one-time join token is the only
//! proof. A client that keeps failing is made to wait, as for webhooks, and
//! only a few joins are read at once. Every refusal of the token answers
//! alike (`401`), and no answer or log line repeats the token.

use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse as _, Response};
use rakitra_api::{ErrorCode, JoinRequest, JoinResponse};
use tracing::{error, warn};

use super::{App, answer, failure, throttled};
use crate::access::Peer;
use crate::servers::{self, JoinError};

/// How many joins may be read at once. Anyone can send one, so this bounds
/// what they hold.
pub(super) const MAX_JOIN_READS: usize = 4;

/// `POST /v1/agent/join`.
pub(super) async fn join(State(app): State<App>, request: Request) -> Response {
    let pending = match admit_client(&app, &request) {
        Ok(pending) => pending,
        Err(refused) => return refused,
    };
    let Ok(place) = app.receivers.joins.try_acquire() else {
        warn!("a join was turned away: {MAX_JOIN_READS} are being read");
        return failure(ErrorCode::Unavailable);
    };
    let read = super::body::<JoinRequest>(request).await;
    drop(place);
    let joining = match read {
        Ok(joining) => joining,
        Err(refused) => {
            if let Some(pending) = pending {
                pending.failed();
            }
            return refused;
        }
    };
    let joined = servers::join(
        &app.database,
        &app.keyring,
        &joining.token,
        &joining.csr_pem,
        app.now(),
    )
    .await;
    match joined {
        Ok(joined) => answer(
            StatusCode::OK,
            &JoinResponse {
                certificate_pem: joined.certificate_pem,
                ca_pem: joined.ca_pem,
            },
        ),
        Err(JoinError::Refused) => {
            if let Some(pending) = pending {
                pending.failed();
            }
            failure(ErrorCode::Unauthorized)
        }
        Err(JoinError::BadRequest) => {
            if let Some(pending) = pending {
                pending.failed();
            }
            failure(ErrorCode::BadRequest)
        }
        Err(JoinError::Internal(cause)) => {
            error!(error = format!("{cause:#}"), "a join failed");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

/// Through the panel, joins come from anywhere: a client that keeps
/// failing is made to wait. `None` for a join on the local socket.
fn admit_client<'a>(
    app: &'a App,
    request: &Request,
) -> Result<Option<crate::throttle::Pending<'a>>, Response> {
    let Some(client) = request
        .extensions()
        .get::<Peer>()
        .and_then(|peer| peer.client())
    else {
        return Ok(None);
    };
    app.join_failures
        .admit(&client.to_string(), app.now())
        .map(Some)
        .map_err(|wait| throttled(wait.secs()))
}
