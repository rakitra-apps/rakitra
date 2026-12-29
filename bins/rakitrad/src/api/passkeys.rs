//! Passkeys (ADR 0060): signing in and re-authenticating with one, and the
//! caller's own.
//!
//! A request on `panel.sock` speaks to the panel's domain, one on the local
//! socket to `localhost`; a challenge answers only on the side that asked
//! for it.

use axum::Extension;
use axum::extract::{FromRequest, Request, State};
use axum::http::header::USER_AGENT;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use rakitra_api::{
    ErrorCode, NewPasskeyRequest, PasskeyAssertion, PasskeyChallenge, PasskeyInfo,
    PasskeySignInRequest, Passkeys, Transport,
};
use rakitra_core::{PasskeyId, PasskeyName};
use rakitra_db::PasskeyRecord;
use serde::Serialize;
use tracing::error;

use super::account::{refused, sudo};
use super::session::{not_signed_in, signed_in};
use super::{App, Json, Shown, answer, caller_of, denied, failure, unauthenticated};
use crate::access::{Caller, Peer};
use crate::account::{self, PasskeyAnswered, passkey_refused};
use crate::login::{self, PasskeyAttempt};
use crate::passkey::Party;

/// [`rakitra_api::CreatedPasskey`], with its secrets borrowed.
#[derive(Serialize)]
struct CreatedBody<'a> {
    passkey: PasskeyInfo,
    recovery_codes: Vec<Shown<'a>>,
}

/// `POST /v1/session/passkey-challenge`: needs no session. How many wait is
/// bounded per client and in all.
pub(super) async fn challenge(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
) -> Response {
    let party = match Party::of(&app.database, peer.on_panel_socket()).await {
        Ok(party) => party,
        Err(error) => return refused(passkey_refused(error)),
    };
    match app.ceremonies.challenge(&peer.source(), &party, app.now()) {
        Ok((ceremony, options)) => challenged(ceremony, &options),
        Err(error) => refused(passkey_refused(error)),
    }
}

/// `POST /v1/session/passkey`: signs in.
pub(super) async fn sign_in(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    headers: HeaderMap,
    Json(request): Json<PasskeySignInRequest>,
) -> Response {
    let now = app.now();
    let source = peer.source();
    let attempt = PasskeyAttempt {
        ceremonies: &app.ceremonies,
        on_panel: peer.on_panel_socket(),
        ceremony: &request.ceremony,
        credential: request.credential,
        now_unix_ms: now,
        source: &source,
    };
    let agent = headers
        .get(USER_AGENT)
        .and_then(|agent| agent.to_str().ok());
    match login::sign_in_with_passkey(&app.database, attempt, agent).await {
        Ok(signed) => signed_in(&signed, request.transport, now),
        Err(error) => not_signed_in(error),
    }
}

/// `POST /v1/session/reauth/passkey`. As with a password, the session and its
/// CSRF token are checked before the body is read.
pub(super) async fn reauth(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    request: Request,
) -> Response {
    let now = app.now();
    let checked = Caller::of(
        &app.database,
        peer,
        request.method(),
        request.headers(),
        &app.clock,
    )
    .await;
    let caller = match checked {
        Ok(caller) => caller,
        Err(error) => return unauthenticated(&error),
    };
    let (found, _) = match caller.session() {
        Ok(own) => own,
        Err(why) => return denied(why),
    };
    let body = match Json::<PasskeyAssertion>::from_request(request, &()).await {
        Ok(Json(body)) => body,
        Err(refused) => return refused,
    };
    let source = peer.source();
    let attempt = PasskeyAttempt {
        ceremonies: &app.ceremonies,
        on_panel: peer.on_panel_socket(),
        ceremony: &body.ceremony,
        credential: body.credential,
        now_unix_ms: now,
        source: &source,
    };
    let transport = if found.by_cookie {
        Transport::Cookie
    } else {
        Transport::Bearer
    };
    match login::reauth_with_passkey(&app.database, attempt, &found.session).await {
        Ok(signed) => signed_in(&signed, transport, now),
        Err(error) => not_signed_in(error),
    }
}

/// `GET /v1/account/passkeys`.
pub(super) async fn list(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = match caller_of(&app, peer, &method, &headers).await {
        Ok(caller) => caller,
        Err(refused) => return refused,
    };
    let (found, _) = match caller.session() {
        Ok(own) => own,
        Err(why) => return denied(why),
    };
    match app.database.passkeys(found.session.user.id).await {
        Ok(passkeys) => answer(
            StatusCode::OK,
            &Passkeys {
                passkeys: passkeys.iter().map(info).collect(),
            },
        ),
        Err(error) => {
            error!(%error, "listing passkeys failed");
            failure(ErrorCode::Internal)
        }
    }
}

/// `POST /v1/account/passkeys/challenge`.
pub(super) async fn registration_challenge(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = match caller_of(&app, peer, &method, &headers).await {
        Ok(caller) => caller,
        Err(refused) => return refused,
    };
    let now = app.now();
    let (_, own) = match sudo(&caller, now) {
        Ok(allowed) => allowed,
        Err(refused) => return refused,
    };
    let party = match Party::of(&app.database, peer.on_panel_socket()).await {
        Ok(party) => party,
        Err(error) => return refused(passkey_refused(error)),
    };
    let held = match app.database.passkeys(own.user.id).await {
        Ok(held) => held,
        Err(error) => {
            error!(%error, "listing passkeys failed");
            return failure(ErrorCode::Internal);
        }
    };
    let started = app.ceremonies.start_registration(
        &peer.source(),
        &party,
        (own.user.id, own.user.username.as_str()),
        own.id,
        &held,
        now,
    );
    match started {
        Ok((ceremony, options)) => challenged(ceremony, &options),
        Err(error) => refused(passkey_refused(error)),
    }
}

/// `POST /v1/account/passkeys`.
pub(super) async fn register(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    request: Request,
) -> Response {
    let caller = match caller_of(&app, peer, request.method(), request.headers()).await {
        Ok(caller) => caller,
        Err(refused) => return refused,
    };
    let (permit, own) = match sudo(&caller, app.now()) {
        Ok(allowed) => allowed,
        Err(refused) => return refused,
    };
    let body = match Json::<NewPasskeyRequest>::from_request(request, &()).await {
        Ok(Json(body)) => body,
        Err(refused) => return refused,
    };
    let Ok(name) = body.name.parse::<PasskeyName>() else {
        return failure(ErrorCode::BadRequest);
    };
    let asked = PasskeyAnswered {
        on_panel: peer.on_panel_socket(),
        name,
        ceremony: &body.ceremony,
        credential: body.credential,
    };
    let added = account::add_passkey(
        &app.database,
        &app.clock,
        &app.ceremonies,
        permit,
        own,
        asked,
    )
    .await;
    match added {
        Ok((record, codes)) => answer(
            StatusCode::CREATED,
            &CreatedBody {
                passkey: info(&record),
                recovery_codes: codes
                    .iter()
                    .map(|code| Shown(code.expose_secret()))
                    .collect(),
            },
        ),
        Err(error) => refused(error),
    }
}

/// `DELETE /v1/account/passkeys/{id}`. The id is read from the path only
/// after the caller is known.
pub(super) async fn delete(
    State(app): State<App>,
    Extension(peer): Extension<Peer>,
    uri: Uri,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let caller = match caller_of(&app, peer, &method, &headers).await {
        Ok(caller) => caller,
        Err(refused) => return refused,
    };
    let (permit, own) = match sudo(&caller, app.now()) {
        Ok(allowed) => allowed,
        Err(refused) => return refused,
    };
    let segment = uri.path().rsplit('/').next().unwrap_or_default();
    let Ok(id) = segment.parse::<PasskeyId>() else {
        return failure(ErrorCode::NotFound);
    };
    match account::remove_passkey(&app.database, &app.clock, permit, own, id).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => refused(error),
    }
}

/// A challenge, with its options as the browser takes them.
fn challenged(ceremony: String, options: &impl Serialize) -> Response {
    match serde_json::to_value(options) {
        Ok(options) => answer(StatusCode::OK, &PasskeyChallenge { ceremony, options }),
        Err(error) => {
            error!(%error, "a passkey challenge did not serialize");
            failure(ErrorCode::Internal)
        }
    }
}

/// `record`, as the API shows it.
fn info(record: &PasskeyRecord) -> PasskeyInfo {
    PasskeyInfo {
        id: record.id.to_string(),
        name: record.name.as_str().to_owned(),
        relying_party: record.relying_party.clone(),
        created_at_unix_ms: record.created_at_unix_ms,
        last_used_at_unix_ms: record.last_used_at_unix_ms,
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
