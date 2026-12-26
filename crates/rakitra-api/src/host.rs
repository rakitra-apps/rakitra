//! The host's firewall and hardening (step 6.4, ADR 0025): their types and
//! paths in the document. Root only, on the server's own socket.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa::openapi::PathsBuilder;
use utoipa::openapi::ResponseBuilder;
use utoipa::openapi::path::{HttpMethod, PathItemBuilder};
use utoipa::openapi::response::Responses;
use utoipa::openapi::response::ResponsesBuilder;

use super::{NO_SESSION, emergency, error, json_response, operation, with_body};

/// `POST`: load the firewall, to be undone after 60 seconds unless
/// confirmed ([`FirewallRequest`]).
pub const HOST_FIREWALL_PATH: &str = "/v1/host/firewall";

/// `POST`: keep the firewall that waits.
pub const HOST_FIREWALL_CONFIRM_PATH: &str = "/v1/host/firewall/confirm";

/// `POST`: apply one hardening step ([`HardenRequest`]).
pub const HOST_HARDEN_PATH: &str = "/v1/host/harden";

/// `GET`: whether certificates are ordered ([`AcmeStatus`]). `PUT`: agree
/// to the CA's terms and order them ([`AcmeRequest`]).
pub const HOST_ACME_PATH: &str = "/v1/host/acme";

/// Where Let's Encrypt publishes the terms the operator agrees to.
pub const ACME_TERMS_URL: &str = "https://letsencrypt.org/repository/";

/// The CA that certificates are ordered from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AcmeCaName {
    /// Let's Encrypt.
    Production,
    /// Let's Encrypt's staging CA, whose certificates browsers refuse.
    Staging,
    /// Another CA, set with `rakitrad --acme-directory`.
    Custom,
}

/// The answer of `GET /v1/host/acme`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AcmeStatus {
    /// The CA, when certificates are ordered; nothing when they are not.
    pub ca: Option<AcmeCaName>,
    /// Whether `rakitrad` was started with `--acme-terms-agreed`, which
    /// wins over `PUT`.
    pub set_by_flag: bool,
}

/// The body of `PUT /v1/host/acme`.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AcmeRequest {
    /// Must be `true`: the operator agrees to the CA's terms.
    pub terms_agreed: bool,
    /// Order from the staging CA instead of the production one.
    #[serde(default)]
    pub staging: bool,
    /// A contact address, sent to the CA only.
    pub email: Option<String>,
}

/// The body of `POST /v1/host/firewall`.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct FirewallRequest {
    /// The port SSH listens on: 1 to 65535, not 80, not 443 and not one of
    /// the app ports 20000 to 29999.
    pub ssh_port: u16,
}

/// One step of hardening the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum HardenStep {
    /// Kernel settings that close what a server does not need.
    Sysctl,
    /// A 1 GiB swap file.
    Swap,
    /// Unattended security updates.
    AutoUpdates,
    /// SSH without passwords and without root's password.
    Ssh,
}

/// The body of `POST /v1/host/harden`.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct HardenRequest {
    /// The step to apply; applying it again changes nothing.
    pub step: HardenStep,
}

/// The responses of an operation that answers `204`, with the `409` it
/// may give instead.
fn done(description: &str, conflict: &str) -> ResponsesBuilder {
    Responses::builder()
        .response(
            "204",
            ResponseBuilder::new().description(description).build(),
        )
        .response("401", error(NO_SESSION))
        .response("403", error("Only root on the server's own socket may"))
        .response("409", error(conflict))
}

/// `paths`, with the paths of this module.
pub(super) fn add_paths(paths: PathsBuilder) -> PathsBuilder {
    let firewall = with_body(
        emergency(operation(
            "apply_firewall",
            "Loads the firewall: everything closed but SSH, 80 and 443, and \
             the app ports closed to the outside. It is undone after 60 \
             seconds unless `POST /v1/host/firewall/confirm` arrives, so a \
             rule that locks the administrator out does not stay",
            done(
                "Loaded; confirm from a new SSH session",
                "A firewall already waits to be confirmed",
            ),
        )),
        "FirewallRequest",
    );
    let confirm = emergency(operation(
        "confirm_firewall",
        "Keeps the firewall that waits, and loads it at every boot",
        done("Kept", "Nothing waits to be confirmed, or its time ran out"),
    ));
    let harden = with_body(
        emergency(operation(
            "harden_host",
            "Applies one hardening step; applying it again changes nothing",
            done(
                "Applied",
                "The step is refused: for ssh, no login has an authorized key",
            ),
        )),
        "HardenRequest",
    );
    let acme_status = emergency(operation(
        "acme_status",
        "Whether certificates are ordered, and from which CA",
        Responses::builder()
            .response("200", json_response("The status", "AcmeStatus"))
            .response("401", error(NO_SESSION))
            .response("403", error("Only an owner or root may")),
    ));
    let agree = with_body(
        emergency(operation(
            "agree_acme",
            "Agrees to the CA's terms: certificates are ordered from then \
             on, without a restart",
            Responses::builder()
                .response("204", ResponseBuilder::new().description("Agreed").build())
                .response("401", error(NO_SESSION))
                .response("403", error("Only an owner or root may"))
                .response(
                    "409",
                    error("rakitrad's flags decide, so this changes nothing"),
                ),
        )),
        "AcmeRequest",
    );
    paths
        .path(
            HOST_ACME_PATH,
            PathItemBuilder::new()
                .operation(HttpMethod::Get, acme_status)
                .operation(HttpMethod::Put, agree)
                .build(),
        )
        .path(
            HOST_FIREWALL_PATH,
            PathItemBuilder::new()
                .operation(HttpMethod::Post, firewall)
                .build(),
        )
        .path(
            HOST_FIREWALL_CONFIRM_PATH,
            PathItemBuilder::new()
                .operation(HttpMethod::Post, confirm)
                .build(),
        )
        .path(
            HOST_HARDEN_PATH,
            PathItemBuilder::new()
                .operation(HttpMethod::Post, harden)
                .build(),
        )
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use serde_json::json;

    use super::super::tests::{document, properties, set};
    use super::*;

    #[test]
    fn the_requests_take_only_what_is_documented() {
        let port: FirewallRequest = serde_json::from_str(r#"{"ssh_port": 22}"#).unwrap();
        assert_eq!(port.ssh_port, 22);
        for bad in [
            "{}",
            r#"{"ssh_port": "22"}"#,
            r#"{"ssh_port": 70000}"#,
            r#"{"ssh_port": 22, "x": 1}"#,
        ] {
            assert!(
                serde_json::from_str::<FirewallRequest>(bad).is_err(),
                "{bad}"
            );
        }
        let step: HardenRequest = serde_json::from_str(r#"{"step": "auto_updates"}"#).unwrap();
        assert_eq!(step.step, HardenStep::AutoUpdates);
        for bad in [
            "{}",
            r#"{"step": "Ssh"}"#,
            r#"{"step": "reboot"}"#,
            r#"{"step": "ssh", "x": 1}"#,
        ] {
            assert!(serde_json::from_str::<HardenRequest>(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_steps_serialize_in_snake_case() {
        let all = [
            (HardenStep::Sysctl, "sysctl"),
            (HardenStep::Swap, "swap"),
            (HardenStep::AutoUpdates, "auto_updates"),
            (HardenStep::Ssh, "ssh"),
        ];
        for (step, name) in all {
            assert_eq!(serde_json::to_value(step).unwrap(), json!(name));
        }
    }

    #[test]
    fn the_schemas_list_their_properties() {
        let port = set(&["ssh_port"]);
        assert_eq!(properties("FirewallRequest"), (port.clone(), port));
        let step = set(&["step"]);
        assert_eq!(properties("HardenRequest"), (step.clone(), step));
    }

    #[test]
    fn the_paths_take_post_and_root_may_call_them_without_a_session() {
        let doc = document();
        let or_root = json!([{"bearer": []}, {"cookie": []}, {}]);
        for (path, id) in [
            (HOST_FIREWALL_PATH, "apply_firewall"),
            (HOST_FIREWALL_CONFIRM_PATH, "confirm_firewall"),
            (HOST_HARDEN_PATH, "harden_host"),
        ] {
            assert_eq!(doc["paths"][path]["post"]["operationId"], id);
            assert_eq!(doc["paths"][path]["post"]["security"], or_root);
        }
        assert!(doc["paths"][HOST_FIREWALL_PATH]["post"]["requestBody"].is_object());
        assert!(doc["paths"][HOST_HARDEN_PATH]["post"]["requestBody"].is_object());
        assert!(doc["paths"][HOST_FIREWALL_CONFIRM_PATH]["post"]["requestBody"].is_null());
    }
}
