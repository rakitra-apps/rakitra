//! Passkeys (ADR 0060): signing in with one, and a user's own.
//!
//! The `options` of a challenge and the `credential` of an answer are the
//! JSON forms `WebAuthn` defines, which a browser turns into and out of the
//! objects of `navigator.credentials`.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;
use utoipa::openapi::path::{HttpMethod, PathItemBuilder};
use utoipa::openapi::{PathsBuilder, ResponseBuilder, Responses};

use super::{
    CSRF, NO_SESSION, SUDO, Secret, Transport, error, json_response, operation, signed_in,
    with_body, with_cookie, with_id,
};
use crate::SET_SESSION;

/// `POST`: a challenge to sign in or re-authenticate with
/// ([`PasskeyChallenge`]). Needs no session.
pub const PASSKEY_CHALLENGE_PATH: &str = "/v1/session/passkey-challenge";

/// `POST`: signs in with a passkey alone ([`PasskeySignInRequest`]).
pub const PASSKEY_SIGN_IN_PATH: &str = "/v1/session/passkey";

/// `POST`: re-authenticates the request's session with a passkey alone
/// ([`PasskeyAssertion`]).
pub const PASSKEY_REAUTH_PATH: &str = "/v1/session/reauth/passkey";

/// `GET`: the caller's own passkeys ([`Passkeys`]). `POST`: register one
/// ([`NewPasskeyRequest`], answered with [`CreatedPasskey`]), in sudo mode.
pub const ACCOUNT_PASSKEYS_PATH: &str = "/v1/account/passkeys";

/// `POST`: a challenge to register a passkey with ([`PasskeyChallenge`]), in
/// sudo mode.
pub const ACCOUNT_PASSKEY_CHALLENGE_PATH: &str = "/v1/account/passkeys/challenge";

/// `DELETE`: remove one of the caller's own passkeys, in sudo mode.
pub const ACCOUNT_PASSKEY_PATH: &str = "/v1/account/passkeys/{id}";

/// A challenge for an authenticator to answer, once, within 5 minutes.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PasskeyChallenge {
    /// Names the challenge in the answer.
    pub ceremony: String,
    /// The `WebAuthn` options, as JSON.
    #[schema(value_type = Object)]
    pub options: Value,
}

/// An authenticator's answer to a sign-in challenge.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PasskeyAssertion {
    /// The challenge answered.
    pub ceremony: String,
    /// The `WebAuthn` credential, as JSON.
    #[schema(value_type = Object)]
    pub credential: Value,
}

/// The body of `POST /v1/session/passkey`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PasskeySignInRequest {
    /// The challenge answered.
    pub ceremony: String,
    /// The `WebAuthn` credential, as JSON.
    #[schema(value_type = Object)]
    pub credential: Value,
    /// How the client keeps the session.
    pub transport: Transport,
}

/// One passkey.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PasskeyInfo {
    /// Its id.
    pub id: String,
    /// What its user calls it.
    pub name: String,
    /// The domain it works on.
    pub relying_party: String,
    /// When it was registered, in Unix milliseconds.
    pub created_at_unix_ms: i64,
    /// When it last signed in, or `null` when never.
    #[schema(required = true)]
    pub last_used_at_unix_ms: Option<i64>,
}

/// The answer of `GET /v1/account/passkeys`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Passkeys {
    /// The passkeys, by name.
    pub passkeys: Vec<PasskeyInfo>,
}

/// The body of `POST /v1/account/passkeys`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewPasskeyRequest {
    /// 1 to 63 lowercase letters, digits and single hyphens, unique among
    /// the caller's passkeys.
    pub name: String,
    /// The challenge answered.
    pub ceremony: String,
    /// The `WebAuthn` credential, as JSON.
    #[schema(value_type = Object)]
    pub credential: Value,
}

/// A passkey just registered.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CreatedPasskey {
    /// What was registered.
    pub passkey: PasskeyInfo,
    /// New recovery codes, shown this once, when this passkey is the
    /// account's first second factor; empty otherwise.
    pub recovery_codes: Vec<Secret>,
}

pub(super) fn add_paths(paths: PathsBuilder) -> PathsBuilder {
    add_account_paths(add_session_paths(paths))
}

fn add_session_paths(paths: PathsBuilder) -> PathsBuilder {
    let challenge = operation(
        "passkey_challenge",
        "A challenge to sign in or re-authenticate with a passkey",
        Responses::builder()
            .response("200", json_response("The challenge", "PasskeyChallenge"))
            .response("409", error("conflict: the panel has no domain")),
    );
    let sign_in = with_body(
        operation(
            "sign_in_with_passkey",
            "Signs in with a passkey and opens a session, in sudo mode",
            Responses::builder()
                .response(
                    "200",
                    with_cookie(json_response("Signed in", "SignedIn"), SET_SESSION),
                )
                .response("401", error("sign_in_failed")),
        ),
        "PasskeySignInRequest",
    );
    let reauth = signed_in(with_body(
        operation(
            "reauth_with_passkey",
            "Re-authenticates the request's session with a passkey",
            Responses::builder()
                .response(
                    "200",
                    with_cookie(json_response("Re-authenticated", "SignedIn"), SET_SESSION),
                )
                .response("401", error("No session, or sign_in_failed"))
                .response("403", error(CSRF)),
        ),
        "PasskeyAssertion",
    ));
    paths
        .path(
            PASSKEY_CHALLENGE_PATH,
            PathItemBuilder::new()
                .operation(HttpMethod::Post, challenge)
                .build(),
        )
        .path(
            PASSKEY_SIGN_IN_PATH,
            PathItemBuilder::new()
                .operation(HttpMethod::Post, sign_in)
                .build(),
        )
        .path(
            PASSKEY_REAUTH_PATH,
            PathItemBuilder::new()
                .operation(HttpMethod::Post, reauth)
                .build(),
        )
}

fn add_account_paths(paths: PathsBuilder) -> PathsBuilder {
    let list = signed_in(operation(
        "own_passkeys",
        "The caller's own passkeys",
        Responses::builder()
            .response("200", json_response("The passkeys", "Passkeys"))
            .response("401", error(NO_SESSION)),
    ));
    let challenge = signed_in(operation(
        "passkey_registration_challenge",
        "A challenge to register a passkey with, in sudo mode",
        Responses::builder()
            .response("200", json_response("The challenge", "PasskeyChallenge"))
            .response("401", error(NO_SESSION))
            .response("403", error(SUDO))
            .response("409", error("conflict: the panel has no domain")),
    ));
    let register = signed_in(with_body(
        operation(
            "register_passkey",
            "Registers a passkey, in sudo mode",
            Responses::builder()
                .response("201", json_response("The passkey", "CreatedPasskey"))
                .response("401", error(NO_SESSION))
                .response("403", error(SUDO))
                .response(
                    "409",
                    error("conflict: the name or passkey is taken, or too many"),
                )
                .response("422", error("code_rejected: the answer did not verify")),
        ),
        "NewPasskeyRequest",
    ));
    let remove = signed_in(operation(
        "delete_passkey",
        "Removes one of the caller's own passkeys, in sudo mode",
        Responses::builder()
            .response("204", ResponseBuilder::new().description("Removed").build())
            .response("401", error(NO_SESSION))
            .response("403", error(SUDO))
            .response("404", error("No such passkey of the caller's"))
            .response("409", error("second_factor_kept")),
    ));
    paths
        .path(
            ACCOUNT_PASSKEYS_PATH,
            PathItemBuilder::new()
                .operation(HttpMethod::Get, list)
                .operation(HttpMethod::Post, register)
                .build(),
        )
        .path(
            ACCOUNT_PASSKEY_CHALLENGE_PATH,
            PathItemBuilder::new()
                .operation(HttpMethod::Post, challenge)
                .build(),
        )
        .path(
            ACCOUNT_PASSKEY_PATH,
            PathItemBuilder::new()
                .operation(HttpMethod::Delete, with_id(remove, "The passkey's id"))
                .build(),
        )
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn passkey_bodies_take_their_fields_and_nothing_else() {
        let assertion = json!({"ceremony": "c", "credential": {}});
        assert!(serde_json::from_value::<PasskeyAssertion>(assertion).is_ok());
        for body in [
            json!({"ceremony": "c"}),
            json!({"credential": {}}),
            json!({"ceremony": "c", "credential": {}, "x": 1}),
        ] {
            assert!(serde_json::from_value::<PasskeyAssertion>(body).is_err());
        }
        for body in [
            json!({"ceremony": "c", "credential": {}}),
            json!({"ceremony": "c", "credential": {}, "transport": "other"}),
        ] {
            assert!(serde_json::from_value::<PasskeySignInRequest>(body).is_err());
        }
        let register = json!({"name": "laptop", "ceremony": "c", "credential": {}});
        assert!(serde_json::from_value::<NewPasskeyRequest>(register).is_ok());
    }
}
