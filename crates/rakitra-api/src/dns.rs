//! DNS providers (step 9.4, ADR 0042): the types and paths of adding a
//! provider that answers the DNS-01 challenge, listing them and removing
//! one. The credentials go in with the request and never come out.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa::openapi::PathsBuilder;
use utoipa::openapi::path::{HttpMethod, PathItem, PathItemBuilder};
use utoipa::openapi::response::Responses;

use super::workloads::{delete, read};
use super::{NO_SESSION, SUDO, error, json_response, operation, signed_in, with_body, with_id};

/// `GET` and `POST`: the DNS providers ([`DnsProviders`]), and adding one.
pub const DNS_PROVIDERS_PATH: &str = "/v1/dns-providers";

/// `DELETE`: remove the provider the path names by its name.
pub const DNS_PROVIDER_PATH: &str = "/v1/dns-providers/{id}";

/// A stored DNS provider, without its credentials.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct DnsProviderInfo {
    /// Its id.
    pub id: String,
    /// Its name, unique in the installation.
    pub name: String,
    /// Which provider's code reads it, such as `cloudflare`.
    pub kind: String,
    /// What is not secret, as a JSON object in a string.
    pub config: String,
    /// When it was added, in Unix milliseconds.
    pub created_at_unix_ms: i64,
}

/// The answer of `GET /v1/dns-providers`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct DnsProviders {
    /// Every provider, by name.
    pub providers: Vec<DnsProviderInfo>,
}

/// The body of `POST /v1/dns-providers`.
#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewDnsProviderRequest {
    /// Its name: lowercase letters, digits and hyphens, at most 63
    /// characters, unique in the installation.
    pub name: String,
    /// Which provider: one of `rfc2136`, `acme-dns`, `cloudflare`,
    /// `digitalocean`, `hetzner`, `vultr`, `linode`, `desec`, `route53` and
    /// `gcloud`.
    pub kind: String,
    /// What is not secret, as a JSON object in a string; `{}` when the kind
    /// needs none.
    pub config: String,
    /// The secret (a token, a TSIG key): 1 to 4096 bytes. It is sealed in
    /// the database and never shown again.
    pub credentials: String,
}

impl std::fmt::Debug for NewDnsProviderRequest {
    /// Without the credentials.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NewDnsProviderRequest")
            .field("name", &self.name)
            .field("kind", &self.kind)
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

/// `paths`, with the paths of this module.
pub(super) fn add_paths(paths: PathsBuilder) -> PathsBuilder {
    paths.path(DNS_PROVIDERS_PATH, providers_item()).path(
        DNS_PROVIDER_PATH,
        PathItemBuilder::new()
            .operation(
                HttpMethod::Delete,
                with_id(
                    delete(
                        "remove_dns_provider",
                        "Removes a DNS provider and its credentials. Certificates it \
                         ordered stay; renewing a wildcard needs a provider again",
                        SUDO,
                        "No such DNS provider",
                    ),
                    "The provider's name",
                ),
            )
            .build(),
    )
}

/// `GET` and `POST` of `/v1/dns-providers`.
fn providers_item() -> PathItem {
    let list = signed_in(operation(
        "dns_providers",
        "Every DNS provider, by name, without its credentials",
        read("The providers", "DnsProviders"),
    ));
    let made = Responses::builder()
        .response("201", json_response("Created", "DnsProviderInfo"))
        .response("401", error(NO_SESSION))
        .response("403", error(SUDO))
        .response("409", error("name_taken or dns_provider_limit_reached"))
        .response(
            "422",
            error("name_invalid, or dns_provider_invalid when the kind, config or credentials do not fit or the provider refuses them"),
        )
        .response("503", error("unavailable, when the provider could not be reached to check them"));
    let add = signed_in(with_body(
        operation(
            "add_dns_provider",
            "Adds a DNS provider after checking its credentials against the provider \
             (listing its zones). Needs sudo mode. The credentials are shown never again",
            made,
        ),
        "NewDnsProviderRequest",
    ));
    PathItemBuilder::new()
        .operation(HttpMethod::Get, list)
        .operation(HttpMethod::Post, add)
        .build()
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::super::tests::{document, properties, set};
    use super::*;

    #[test]
    fn the_request_takes_only_what_is_documented() {
        let ok = r#"{"name":"cf","kind":"cloudflare","config":"{}","credentials":"t"}"#;
        assert!(serde_json::from_str::<NewDnsProviderRequest>(ok).is_ok());
        for bad in [
            "{}",
            r#"{"name":"cf","kind":"cloudflare","config":"{}"}"#,
            r#"{"name":"cf","kind":"cloudflare","config":{},"credentials":"t"}"#,
            r#"{"name":"cf","kind":"cloudflare","config":"{}","credentials":"t","x":1}"#,
        ] {
            assert!(
                serde_json::from_str::<NewDnsProviderRequest>(bad).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn the_request_does_not_print_its_credentials() {
        let request = NewDnsProviderRequest {
            name: "cf".to_owned(),
            kind: "cloudflare".to_owned(),
            config: "{}".to_owned(),
            credentials: "hunter2-secret".to_owned(),
        };

        let shown = format!("{request:?}");

        assert!(shown.contains("cloudflare"));
        assert!(!shown.contains("hunter2"));
    }

    #[test]
    fn the_schemas_list_their_properties() {
        let all = set(&["id", "name", "kind", "config", "created_at_unix_ms"]);
        assert_eq!(properties("DnsProviderInfo"), (all.clone(), all));
        let providers = set(&["providers"]);
        assert_eq!(properties("DnsProviders"), (providers.clone(), providers));
        let new = set(&["name", "kind", "config", "credentials"]);
        assert_eq!(properties("NewDnsProviderRequest"), (new.clone(), new));
    }

    #[test]
    fn adding_and_removing_need_sudo_and_no_schema_shows_credentials() {
        let doc = document();

        assert_eq!(
            doc["paths"][DNS_PROVIDERS_PATH]["post"]["operationId"],
            "add_dns_provider"
        );
        assert_eq!(
            doc["paths"][DNS_PROVIDER_PATH]["delete"]["responses"]["403"]["description"],
            SUDO
        );
        let info = &doc["components"]["schemas"]["DnsProviderInfo"]["properties"];
        assert!(info.get("credentials").is_none());
    }
}
