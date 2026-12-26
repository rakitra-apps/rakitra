//! Worker servers and how they join (step 7.1, ADR 0026): the types and
//! paths of adding a worker, removing it, and the join a worker makes with
//! the one-time token it was given.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa::openapi::PathsBuilder;
use utoipa::openapi::path::{HttpMethod, PathItem, PathItemBuilder};
use utoipa::openapi::response::Responses;

use super::workloads::{delete, read};
use super::{
    NO_SESSION, SERVERS_PATH, SUDO, ServerInfo, error, json_response, operation, signed_in,
    with_body, with_id,
};

/// `DELETE`: remove a worker, which revokes its certificate at once.
pub const SERVER_PATH: &str = "/v1/servers/{id}";

/// `POST`: a worker's join, with its one-time token and a certificate
/// request ([`JoinRequest`]). It takes no session: the token is the proof.
pub const AGENT_JOIN_PATH: &str = "/v1/agent/join";

/// The body of `POST /v1/servers`.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewServerRequest {
    /// The worker's name: lowercase letters, digits and hyphens, at most
    /// 63 characters, unique in the installation.
    pub name: String,
}

/// The answer of `POST /v1/servers`: the new worker, and the token that
/// lets it join. The token is shown once and never again.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct WorkerInvite {
    /// The worker, not joined yet.
    pub server: ServerInfo,
    /// The one-time join token, `rjt1_` and 64 hex digits.
    pub token: String,
    /// When the token stops working, in Unix milliseconds.
    pub token_expires_at_unix_ms: i64,
}

/// The body of `POST /v1/agent/join`.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct JoinRequest {
    /// The one-time join token.
    pub token: String,
    /// A PKCS#10 certificate request in PEM, made on the worker with a key
    /// that never leaves it. Only its public key is used: the CA decides
    /// the name and the extensions.
    pub csr_pem: String,
    /// The public half of the X25519 key the worker made for its secrets,
    /// as 64 lowercase hex digits (ADR 0029). Main seals the worker's
    /// secrets to it; the private half never leaves the worker.
    pub box_public_key: String,
}

/// The answer of `POST /v1/agent/join`.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct JoinResponse {
    /// The worker's client certificate, in PEM.
    pub certificate_pem: String,
    /// The CA's certificate, in PEM: what the worker trusts the main
    /// server by.
    pub ca_pem: String,
}

/// `paths`, with the paths of this module.
pub(super) fn add_paths(paths: PathsBuilder) -> PathsBuilder {
    paths
        .path(SERVERS_PATH, servers_item())
        .path(
            SERVER_PATH,
            PathItemBuilder::new()
                .operation(
                    HttpMethod::Delete,
                    with_id(
                        delete(
                            "remove_server",
                            "Removes a worker and revokes its certificate: its connection \
                             is refused from then on. Refused while apps are on it",
                            SUDO,
                            "No such server",
                        ),
                        "The server's id",
                    ),
                )
                .build(),
        )
        .path(AGENT_JOIN_PATH, join_item())
}

/// `GET` and `POST` of `/v1/servers`.
fn servers_item() -> PathItem {
    let list = signed_in(operation(
        "servers",
        "Every server, by name; a worker says how far its joining got",
        read("The servers", "Servers"),
    ));
    let made = Responses::builder()
        .response("201", json_response("Created", "WorkerInvite"))
        .response("401", error(NO_SESSION))
        .response("403", error(SUDO))
        .response("409", error("name_taken"))
        .response("422", error("name_invalid"));
    let add = signed_in(with_body(
        operation(
            "add_server",
            "Adds a worker and gives the one-time token it joins with, valid for \
             15 minutes. Needs sudo mode. The token is shown once",
            made,
        ),
        "NewServerRequest",
    ));
    PathItemBuilder::new()
        .operation(HttpMethod::Get, list)
        .operation(HttpMethod::Post, add)
        .build()
}

/// `POST /v1/agent/join`.
fn join_item() -> PathItem {
    let responses = Responses::builder()
        .response("200", json_response("Joined", "JoinResponse"))
        .response(
            "401",
            error("The token is unknown, spent or expired; every case answers alike"),
        )
        .response("429", error("Too many failed joins from this address"))
        .response("503", error("Too many joins are being read"));
    let join = with_body(
        operation(
            "join",
            "Spends a join token and signs the worker's certificate request. \
             A bad request leaves the token unspent",
            responses,
        ),
        "JoinRequest",
    );
    PathItemBuilder::new()
        .operation(HttpMethod::Post, join)
        .build()
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::super::tests::{document, properties, set};
    use super::*;

    #[test]
    fn the_requests_take_only_what_is_documented() {
        assert!(serde_json::from_str::<NewServerRequest>(r#"{"name": "edge-1"}"#).is_ok());
        for bad in ["{}", r#"{"name": 1}"#, r#"{"name": "a", "x": 1}"#] {
            assert!(
                serde_json::from_str::<NewServerRequest>(bad).is_err(),
                "{bad}"
            );
        }
        let join = r#"{"token": "t", "csr_pem": "c", "box_public_key": "k"}"#;
        assert!(serde_json::from_str::<JoinRequest>(join).is_ok());
        for bad in [
            "{}",
            r#"{"token": "t"}"#,
            r#"{"csr_pem": "c", "box_public_key": "k"}"#,
            r#"{"token": "t", "csr_pem": "c"}"#,
            r#"{"token": "t", "csr_pem": "c", "box_public_key": "k", "x": 1}"#,
        ] {
            assert!(serde_json::from_str::<JoinRequest>(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_schemas_list_their_properties() {
        let name = set(&["name"]);
        assert_eq!(properties("NewServerRequest"), (name.clone(), name));
        let join = set(&["token", "csr_pem", "box_public_key"]);
        assert_eq!(properties("JoinRequest"), (join.clone(), join));
        let joined = set(&["certificate_pem", "ca_pem"]);
        assert_eq!(properties("JoinResponse"), (joined.clone(), joined));
        let invite = set(&["server", "token", "token_expires_at_unix_ms"]);
        assert_eq!(properties("WorkerInvite"), (invite.clone(), invite));
    }

    #[test]
    fn the_join_takes_no_session_and_adding_a_server_does() {
        let doc = document();

        assert!(doc["paths"][AGENT_JOIN_PATH]["post"]["security"].is_null());
        assert_eq!(doc["paths"][AGENT_JOIN_PATH]["post"]["operationId"], "join");
        assert_eq!(
            doc["paths"][SERVERS_PATH]["post"]["operationId"],
            "add_server"
        );
        assert_eq!(
            doc["paths"][SERVER_PATH]["delete"]["operationId"],
            "remove_server"
        );
    }
}
