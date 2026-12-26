//! The panel's domain and mode (steps 5.7c and 5.7d, ADR 0022): their types
//! and paths in the document.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa::openapi::PathsBuilder;
use utoipa::openapi::path::{HttpMethod, PathItemBuilder};

use super::app_config::CertificateInfo;
use super::workloads::read;
use super::{NO_SESSION, SUDO, emergency, error, ok, operation, signed_in, with_body};

/// `GET`: the panel's domain ([`PanelDomain`]); `PUT`: set it
/// ([`PanelDomainRequest`]).
pub const PANEL_DOMAIN_PATH: &str = "/v1/panel/domain";

/// `GET`: the panel's mode and what waits to be confirmed
/// ([`PanelStatus`]).
pub const PANEL_PATH: &str = "/v1/panel";

/// `PUT`: switch the panel's mode ([`PanelModeRequest`]).
pub const PANEL_MODE_PATH: &str = "/v1/panel/mode";

/// `POST`: confirm the switch that waits.
pub const PANEL_CONFIRM_PATH: &str = "/v1/panel/confirm";

/// Whether the panel is reached through its domain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum PanelMode {
    /// Only the server's own socket reaches the API.
    Private,
    /// The panel domain does too.
    Public,
}

/// A switch that is undone at its deadline unless it is confirmed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PanelPending {
    /// The mode the panel goes back to.
    pub back_to: PanelMode,
    /// When it does, in Unix milliseconds.
    pub deadline_unix_ms: i64,
}

/// The panel's mode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PanelStatus {
    /// The mode now.
    pub mode: PanelMode,
    /// The panel's domain, when one is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    /// The switch that waits to be confirmed, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending: Option<PanelPending>,
}

/// The body of `PUT /v1/panel/mode`.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PanelModeRequest {
    /// The mode to switch to.
    pub mode: PanelMode,
}

/// The domain the panel is served on once it is public.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PanelDomain {
    /// The hostname, such as `panel.example.com`: one exact host.
    pub host: String,
    /// Its certificate, ordered also while the panel is private so that
    /// going public does not wait for one.
    pub certificate: CertificateInfo,
}

/// The body of `PUT /v1/panel/domain`.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PanelDomainRequest {
    /// One hostname, such as `panel.example.com`; not a wildcard.
    /// Uppercase letters are read as lowercase.
    pub host: String,
}

/// `paths`, with the path of this module.
pub(super) fn add_paths(paths: PathsBuilder) -> PathsBuilder {
    let show = signed_in(operation(
        "panel_domain",
        "The panel's domain",
        read("Found", "PanelDomain").response("404", error("No domain was set for the panel")),
    ));
    let set = with_body(
        emergency(operation(
            "set_panel_domain",
            "Sets the panel's domain, replacing the one it had with its \
             certificate. Only while the panel is private, and in sudo mode; \
             root without a session may do it from the server's own socket, \
             without sudo",
            ok("Set", "PanelDomain")
                .response("401", error(NO_SESSION))
                .response("403", error(SUDO))
                .response(
                    "409",
                    error("domain_taken, domain_limit_reached or panel_is_public"),
                )
                .response("422", error("domain_invalid")),
        )),
        "PanelDomainRequest",
    );
    let status = signed_in(operation(
        "panel_status",
        "The panel's mode, and the switch that waits to be confirmed",
        read("Found", "PanelStatus"),
    ));
    let switch = with_body(
        emergency(operation(
            "set_panel_mode",
            "Switches the panel between public and private, in sudo mode. A \
             switch is undone after 5 minutes unless `POST /v1/panel/confirm` \
             arrives through the new path. Public needs a domain with a valid \
             certificate and an owner with a second factor; private is \
             accepted only from the server's own socket. Root without a \
             session may do it there, without sudo, confirmation or those \
             checks",
            ok("Switched", "PanelStatus")
                .response("401", error(NO_SESSION))
                .response("403", error("panel_wrong_path, or the errors of sudo mode"))
                .response("409", error("panel_not_ready")),
        )),
        "PanelModeRequest",
    );
    let confirm = signed_in(operation(
        "confirm_panel_mode",
        "Confirms the switch that waits, so it stands. It must arrive through \
         the new path: the panel domain after going public, the server's own \
         socket after going private",
        ok("Confirmed", "PanelStatus")
            .response("401", error(NO_SESSION))
            .response("403", error("panel_wrong_path, or forbidden"))
            .response("404", error("Nothing waits to be confirmed")),
    ));
    paths
        .path(
            PANEL_PATH,
            PathItemBuilder::new()
                .operation(HttpMethod::Get, status)
                .build(),
        )
        .path(
            PANEL_CONFIRM_PATH,
            PathItemBuilder::new()
                .operation(HttpMethod::Post, confirm)
                .build(),
        )
        .path(
            PANEL_MODE_PATH,
            PathItemBuilder::new()
                .operation(HttpMethod::Put, switch)
                .build(),
        )
        .path(
            PANEL_DOMAIN_PATH,
            PathItemBuilder::new()
                .operation(HttpMethod::Get, show)
                .operation(HttpMethod::Put, set)
                .build(),
        )
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use serde_json::json;

    use super::super::app_config::CertificateState;
    use super::super::tests::{document, properties, set};
    use super::*;

    #[test]
    fn the_panel_domain_serializes_as_documented() {
        let shown = PanelDomain {
            host: "panel.example.com".to_owned(),
            certificate: CertificateInfo {
                state: CertificateState::None,
                not_after_unix_ms: None,
                failures: 0,
                next_attempt_unix_ms: None,
                last_error: None,
            },
        };

        assert_eq!(
            serde_json::to_value(&shown).unwrap(),
            json!({"host": "panel.example.com", "certificate": {"state": "none", "failures": 0}})
        );
        let all = set(&["host", "certificate"]);
        assert_eq!(properties("PanelDomain"), (all.clone(), all));
        let host = set(&["host"]);
        assert_eq!(properties("PanelDomainRequest"), (host.clone(), host));
    }

    #[test]
    fn the_request_refuses_anything_else() {
        let extra = r#"{"host": "panel.example.com", "app": "x"}"#;

        assert!(serde_json::from_str::<PanelDomainRequest>(extra).is_err());
    }

    #[test]
    fn the_path_takes_get_and_put_and_both_need_a_session() {
        let doc = document();
        let item = &doc["paths"][PANEL_DOMAIN_PATH];

        assert_eq!(item["get"]["operationId"], "panel_domain");
        assert_eq!(item["put"]["operationId"], "set_panel_domain");
        assert!(item["put"]["requestBody"].is_object());
        assert!(item["get"]["security"].is_array() && item["put"]["security"].is_array());
    }

    #[test]
    fn the_status_shows_the_mode_and_leaves_out_what_is_not_there() {
        let bare = PanelStatus {
            mode: PanelMode::Private,
            domain: None,
            pending: None,
        };
        assert_eq!(
            serde_json::to_value(&bare).unwrap(),
            json!({"mode": "private"})
        );

        let waiting = PanelStatus {
            mode: PanelMode::Public,
            domain: Some("panel.example.com".to_owned()),
            pending: Some(PanelPending {
                back_to: PanelMode::Private,
                deadline_unix_ms: 7,
            }),
        };
        assert_eq!(
            serde_json::to_value(&waiting).unwrap(),
            json!({
                "mode": "public",
                "domain": "panel.example.com",
                "pending": {"back_to": "private", "deadline_unix_ms": 7}
            })
        );
        assert_eq!(
            serde_json::from_value::<PanelStatus>(json!({"mode": "private"})).unwrap(),
            bare
        );
        assert_eq!(
            properties("PanelStatus").0,
            set(&["mode", "domain", "pending"])
        );
    }

    #[test]
    fn the_mode_request_takes_only_a_known_mode() {
        let public: PanelModeRequest = serde_json::from_str(r#"{"mode": "public"}"#).unwrap();
        assert_eq!(public.mode, PanelMode::Public);
        for bad in [
            r#"{"mode": "Public"}"#,
            r#"{"mode": "open"}"#,
            "{}",
            r#"{"mode": "public", "x": 1}"#,
        ] {
            assert!(
                serde_json::from_str::<PanelModeRequest>(bad).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn the_mode_paths_take_their_methods() {
        let doc = document();
        assert_eq!(
            doc["paths"][PANEL_PATH]["get"]["operationId"],
            "panel_status"
        );
        assert_eq!(
            doc["paths"][PANEL_MODE_PATH]["put"]["operationId"],
            "set_panel_mode"
        );
        assert!(doc["paths"][PANEL_MODE_PATH]["put"]["requestBody"].is_object());
        assert_eq!(
            doc["paths"][PANEL_CONFIRM_PATH]["post"]["operationId"],
            "confirm_panel_mode"
        );
    }
}
