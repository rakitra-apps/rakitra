//! The panel's domain (step 5.7c, ADR 0022): its types and its path in the
//! document.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa::openapi::PathsBuilder;
use utoipa::openapi::path::{HttpMethod, PathItemBuilder};

use super::app_config::CertificateInfo;
use super::workloads::read;
use super::{NO_SESSION, SUDO, error, ok, operation, signed_in, with_body};

/// `GET`: the panel's domain ([`PanelDomain`]); `PUT`: set it
/// ([`PanelDomainRequest`]).
pub const PANEL_DOMAIN_PATH: &str = "/v1/panel/domain";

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
        signed_in(operation(
            "set_panel_domain",
            "Sets the panel's domain, replacing the one it had with its \
             certificate. Only while the panel is private, and in sudo mode",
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
    paths.path(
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
}
