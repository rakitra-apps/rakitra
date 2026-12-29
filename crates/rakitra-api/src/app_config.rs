//! An app's domains and env vars (step 2.5e), and its Git source (step
//! 3.5c) with its token (step 3.5d) and webhook (step 3.6b): their types
//! and their paths in the document.
//!
//! An env var's value is a [`Secret`]: it goes in when set and comes out
//! only from `GET /v1/apps/{id}/env/{name}`, which needs sudo mode and is
//! written to the audit log. Listing the env vars shows their names only.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa::openapi::path::{
    HttpMethod, Operation, ParameterBuilder, ParameterIn, PathItem, PathItemBuilder,
};
use utoipa::openapi::schema::{ObjectBuilder, Type};
use utoipa::openapi::{PathsBuilder, Required, ResponseBuilder, Responses};

use super::workloads::{Body, CHANGE_FORBIDDEN, Parent, collection, item, read};
use super::{
    NO_SESSION, SUDO, Secret, error, json_response, ok, operation, signed_in, with_body, with_id,
};

/// `GET`: an app's domains ([`Domains`]); `POST`: add one
/// ([`NewDomainRequest`]).
pub const APP_DOMAINS_PATH: &str = "/v1/apps/{id}/domains";

/// `GET`: one domain ([`DomainInfo`]); `DELETE`: remove it.
pub const DOMAIN_PATH: &str = "/v1/domains/{id}";

/// `POST`: ask for a certificate order for a domain now ([`DomainInfo`]).
pub const DOMAIN_RENEW_PATH: &str = "/v1/domains/{id}/renew";

/// `GET`: the names of an app's env vars ([`EnvVars`]).
pub const APP_ENV_PATH: &str = "/v1/apps/{id}/env";

/// `GET`: an env var's value ([`EnvValue`]), in sudo mode and audited;
/// `PUT`: set it ([`EnvValueRequest`]); `DELETE`: delete it.
pub const APP_ENV_VAR_PATH: &str = "/v1/apps/{id}/env/{name}";

/// `GET`: an app's Git source ([`GitSourceInfo`]); `PUT`: set it
/// ([`GitSourceRequest`]); `DELETE`: delete it.
pub const APP_GIT_PATH: &str = "/v1/apps/{id}/git";

/// `PUT`: set the token a private repository takes
/// ([`GitTokenRequest`]); `DELETE`: delete it.
pub const APP_GIT_TOKEN_PATH: &str = "/v1/apps/{id}/git/token";

/// `POST`: create or replace the secret of a Git source's webhook, shown
/// this once ([`GitWebhookSecret`]); `DELETE`: delete the webhook.
pub const APP_GIT_WEBHOOK_PATH: &str = "/v1/apps/{id}/git/webhook";

/// A domain an app answers for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct DomainInfo {
    /// Its id.
    pub id: String,
    /// The app it belongs to.
    pub app_id: String,
    /// The hostname, such as `shop.example.com`, or a wildcard, such as
    /// `*.example.com`; unique in the installation.
    pub host: String,
    /// The hostname of the same app its visitors are sent to; left out when
    /// the app answers itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redirect_to: Option<String>,
    /// When it was added, in Unix milliseconds.
    pub created_at_unix_ms: i64,
    /// Its certificate and how ordering it is going.
    pub certificate: CertificateInfo,
}

/// Whether a domain has a certificate that serves its visitors (ADR 0019).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum CertificateState {
    /// No certificate yet; one is ordered when the CA allows.
    None,
    /// Valid for more than the 30 days before renewal starts.
    Valid,
    /// Valid, but within the last 30 days (a server that orders renews it then).
    Expiring,
    /// Past its end; it is served until another takes its place.
    Expired,
    /// A wildcard: it needs the DNS-01 challenge, which is not built yet,
    /// so it takes a certificate that was set by hand.
    NeedsDns01,
    /// The server does not order certificates (no `--acme-terms-agreed` or
    /// `--proxy-uid`), and this domain has none.
    Disabled,
    /// A state this build does not know, sent by a later server.
    /// Never sent: serializing it fails.
    #[serde(other, skip_serializing)]
    Unknown,
}

/// A domain's certificate and what its failed orders left.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CertificateInfo {
    /// Where it stands.
    pub state: CertificateState,
    /// When it ends, in Unix milliseconds; left out without a certificate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_after_unix_ms: Option<i64>,
    /// How many orders failed in a row; 0 when none did.
    pub failures: u32,
    /// When the next order may start, in Unix milliseconds; left out when
    /// none failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_attempt_unix_ms: Option<i64>,
    /// Why the last order failed; left out when none did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

/// The answer of `GET /v1/apps/{id}/domains`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Domains {
    /// Every domain of the app, by host, each hostname before the wildcard
    /// over it.
    pub domains: Vec<DomainInfo>,
}

/// The body of `POST /v1/apps/{id}/domains`.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewDomainRequest {
    /// A hostname, such as `shop.example.com`, or a wildcard, such as
    /// `*.example.com`. Uppercase letters are read as lowercase.
    pub host: String,
    /// A hostname the same app already has, to send visitors to instead of
    /// letting the app answer. It must not redirect itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redirect_to: Option<String>,
}

/// An env var, without its value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct EnvVarInfo {
    /// Its name.
    pub name: String,
    /// When it was first set, in Unix milliseconds.
    pub created_at_unix_ms: i64,
    /// When its value last changed, in Unix milliseconds.
    pub updated_at_unix_ms: i64,
}

/// The answer of `GET /v1/apps/{id}/env`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct EnvVars {
    /// Every env var of the app, by name.
    pub env_vars: Vec<EnvVarInfo>,
}

/// The body of `PUT /v1/apps/{id}/env/{name}`.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct EnvValueRequest {
    /// The value: UTF-8 without NUL, at most 65536 bytes. The whole body
    /// may hold at most 64 KiB, so the API takes a value somewhat smaller,
    /// less its JSON and escapes; a larger body answers 413.
    pub value: Secret,
}

/// The answer of `GET /v1/apps/{id}/env/{name}`: an env var's value.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct EnvValue {
    /// Its name.
    pub name: String,
    /// Its value.
    pub value: Secret,
}

/// Where an app's deployments from Git fetch their source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct GitSourceInfo {
    /// The repository, such as `https://github.com/shop/web.git`.
    pub url: String,
    /// The branch whose last commit each deployment builds.
    pub branch: String,
    /// Whether a token for a private repository is set. Its value is
    /// never shown.
    pub has_token: bool,
    /// The username sent with the token; `null` without a token.
    #[schema(required = true)]
    pub username: Option<String>,
    /// Whether a webhook is set. Its secret is never shown again.
    pub has_webhook: bool,
    /// When it was first set, in Unix milliseconds.
    pub created_at_unix_ms: i64,
    /// When it last changed, in Unix milliseconds.
    pub updated_at_unix_ms: i64,
}

/// The body of `PUT /v1/apps/{id}/git`.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct GitSourceRequest {
    /// The repository: `https://`, without a user, a password, a query or
    /// a fragment, at most 512 characters. A private repository's token
    /// is not part of it.
    pub url: String,
    /// The branch, as git names it: 1 to 255 characters.
    pub branch: String,
}

/// The answer of `POST /v1/apps/{id}/git/webhook`: the webhook's secret,
/// shown this once. GitHub takes it as the webhook's secret, GitLab as its
/// secret token.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct GitWebhookSecret {
    /// `rkh1_` and 64 lowercase hex digits.
    pub secret: Secret,
}

/// The body of `PUT /v1/apps/{id}/git/token`.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct GitTokenRequest {
    /// The Git source's URL as the token was given for it. The token is
    /// kept only while the stored source points to the same server;
    /// otherwise the answer is 409 `git_source_changed`.
    pub url: String,
    /// The token: 1 to 1024 visible ASCII characters.
    pub token: Secret,
    /// The username sent with it: 1 to 64 letters, digits and `._@+-`;
    /// `x-access-token` when left out.
    #[serde(default)]
    pub username: Option<String>,
}

/// The description of an app's id in a path.
const APP_ID: &str = "The app's id";

/// `paths`, with the paths of this module.
pub(super) fn add_paths(paths: PathsBuilder) -> PathsBuilder {
    paths
        .path(
            APP_DOMAINS_PATH,
            collection(
                ("domains", "Every domain of an app", "Domains"),
                ("add_domain", "Adds a domain to an app", "DomainInfo"),
                Body {
                    schema: "NewDomainRequest",
                    invalid: "domain_invalid or redirect_invalid",
                    taken: "domain_taken or domain_limit_reached",
                },
                Some(Parent {
                    id: APP_ID,
                    missing: "No such app",
                    missing_on_create: "No such app",
                }),
            ),
        )
        .path(DOMAIN_PATH, domain_item())
        .path(DOMAIN_RENEW_PATH, domain_renew_item())
        .path(APP_ENV_PATH, env_item())
        .path(APP_ENV_VAR_PATH, env_var_item())
        .path(APP_GIT_PATH, git_item())
        .path(APP_GIT_TOKEN_PATH, git_token_item())
        .path(APP_GIT_WEBHOOK_PATH, git_webhook_item())
}

/// `/v1/apps/{id}/git/webhook`: create and delete the webhook of an app's
/// Git source.
fn git_webhook_item() -> PathItem {
    let create = operation(
        "create_git_webhook",
        "Creates the webhook of an app's Git source, or gives it a new \
         secret in place of the old one. The secret is shown this once; \
         the webhook is deleted when the Git source moves to another \
         repository",
        Responses::builder()
            .response("201", json_response("Created", "GitWebhookSecret"))
            .response("401", error(NO_SESSION))
            .response("403", error(CHANGE_FORBIDDEN))
            .response("404", error("No such app"))
            .response("409", error("no_git_source")),
    );
    let remove = operation(
        "delete_git_webhook",
        "Deletes the webhook of an app's Git source",
        Responses::builder()
            .response("204", ResponseBuilder::new().description("Deleted").build())
            .response("401", error(NO_SESSION))
            .response("403", error(CHANGE_FORBIDDEN))
            .response("404", error("No such app, or it has no webhook")),
    );
    let app = |operation: Operation| with_id(signed_in(operation), APP_ID);
    PathItemBuilder::new()
        .operation(HttpMethod::Post, app(create))
        .operation(HttpMethod::Delete, app(remove))
        .build()
}

/// `/v1/apps/{id}/git/token`: set and delete a private repository's
/// token.
fn git_token_item() -> PathItem {
    let set = with_body(
        operation(
            "set_git_token",
            "Sets the token a private repository takes, creating it or \
             replacing it. It is never shown again; it is deleted when the \
             Git source moves to another server",
            Responses::builder()
                .response("204", ResponseBuilder::new().description("Set").build())
                .response("401", error(NO_SESSION))
                .response("403", error(CHANGE_FORBIDDEN))
                .response("404", error("No such app"))
                .response("409", error("no_git_source or git_source_changed"))
                .response("422", error("git_source_invalid or git_token_invalid")),
        ),
        "GitTokenRequest",
    );
    let remove = operation(
        "delete_git_token",
        "Deletes a private repository's token",
        Responses::builder()
            .response("204", ResponseBuilder::new().description("Deleted").build())
            .response("401", error(NO_SESSION))
            .response("403", error(CHANGE_FORBIDDEN))
            .response("404", error("No such app, or it has no token")),
    );
    let app = |operation: Operation| with_id(signed_in(operation), APP_ID);
    PathItemBuilder::new()
        .operation(HttpMethod::Put, app(set))
        .operation(HttpMethod::Delete, app(remove))
        .build()
}

/// `/v1/apps/{id}/git`: read, set and delete an app's Git source.
fn git_item() -> PathItem {
    let show = operation(
        "git_source",
        "An app's Git source",
        read("Found", "GitSourceInfo").response("404", error("No such app, or it has none")),
    );
    let set = with_body(
        operation(
            "set_git_source",
            "Sets an app's Git source, creating it or replacing it. Deployments \
             already waiting fetch the new one",
            ok("Set", "GitSourceInfo")
                .response("401", error(NO_SESSION))
                .response("403", error(CHANGE_FORBIDDEN))
                .response("404", error("No such app"))
                .response("409", error("container_app"))
                .response("422", error("git_source_invalid")),
        ),
        "GitSourceRequest",
    );
    let remove = operation(
        "delete_git_source",
        "Deletes an app's Git source. Deployments from Git already waiting \
         fail",
        Responses::builder()
            .response("204", ResponseBuilder::new().description("Deleted").build())
            .response("401", error(NO_SESSION))
            .response("403", error(CHANGE_FORBIDDEN))
            .response("404", error("No such app, or it has none")),
    );
    let app = |operation: Operation| with_id(signed_in(operation), APP_ID);
    PathItemBuilder::new()
        .operation(HttpMethod::Get, app(show))
        .operation(HttpMethod::Put, app(set))
        .operation(HttpMethod::Delete, app(remove))
        .build()
}

/// `/v1/domains/{id}`: read a domain and remove it.
fn domain_item() -> PathItem {
    let remove = signed_in(operation(
        "remove_domain",
        "Removes a domain from its app",
        Responses::builder()
            .response("204", ResponseBuilder::new().description("Removed").build())
            .response("401", error(NO_SESSION))
            .response("403", error(CHANGE_FORBIDDEN))
            .response("404", error("No such domain"))
            .response("409", error("domain_redirect_target")),
    ));
    item(
        ("domain", "A domain", "DomainInfo", "No such domain"),
        remove,
        "The domain's id",
    )
}

/// `POST /v1/domains/{id}/renew`.
fn domain_renew_item() -> PathItem {
    let renew = with_id(
        signed_in(operation(
            "renew_domain_certificate",
            "Asks for a certificate order for the domain now, ending the wait \
             after its last failure. The order still counts against the cap \
             on new orders, and a domain may ask once every 10 minutes",
            Responses::builder()
                .response("202", json_response("Accepted", "DomainInfo"))
                .response("401", error(NO_SESSION))
                .response("403", error(CHANGE_FORBIDDEN))
                .response("404", error("No such domain"))
                .response(
                    "409",
                    error("certificate_not_due or certificate_not_orderable"),
                )
                .response(
                    "429",
                    error("Asked less than 10 minutes ago; see Retry-After"),
                ),
        )),
        "The domain's id",
    );
    PathItemBuilder::new()
        .operation(HttpMethod::Post, renew)
        .build()
}

/// `GET /v1/apps/{id}/env`.
fn env_item() -> PathItem {
    let list = with_id(
        signed_in(operation(
            "env_vars",
            "The names of an app's env vars, by name, without their values",
            read("Found", "EnvVars").response("404", error("No such app")),
        )),
        APP_ID,
    );
    PathItemBuilder::new()
        .operation(HttpMethod::Get, list)
        .build()
}

/// `/v1/apps/{id}/env/{name}`: reveal, set and delete an env var.
fn env_var_item() -> PathItem {
    const MISSING: &str = "No such app or env var";
    let reveal = operation(
        "env_value",
        "An env var's value. Needs sudo mode; each one shown is written to \
         the audit log",
        ok("The value", "EnvValue")
            .response("401", error(NO_SESSION))
            .response("403", error(SUDO))
            .response("404", error(MISSING)),
    );
    let set = with_body(
        operation(
            "set_env_var",
            "Sets an env var, creating it or replacing its value",
            ok("Set", "EnvVarInfo")
                .response("401", error(NO_SESSION))
                .response("403", error(CHANGE_FORBIDDEN))
                .response("404", error("No such app"))
                .response("409", error("too_many_env_vars or env_too_large"))
                .response("422", error("env_name_invalid or env_value_invalid")),
        ),
        "EnvValueRequest",
    );
    let remove = operation(
        "delete_env_var",
        "Deletes an env var",
        Responses::builder()
            .response("204", ResponseBuilder::new().description("Deleted").build())
            .response("401", error(NO_SESSION))
            .response("403", error(CHANGE_FORBIDDEN))
            .response("404", error(MISSING)),
    );
    let named = |operation: Operation| with_name(with_id(signed_in(operation), APP_ID));
    PathItemBuilder::new()
        .operation(HttpMethod::Get, named(reveal))
        .operation(HttpMethod::Put, named(set))
        .operation(HttpMethod::Delete, named(remove))
        .build()
}

/// `operation`, also taking the env var's `name` in its path.
fn with_name(mut operation: Operation) -> Operation {
    operation.parameters.get_or_insert_with(Vec::new).push(
        ParameterBuilder::new()
            .name("name")
            .parameter_in(ParameterIn::Path)
            .required(Required::True)
            .description(Some(
                "The env var's name, sent as is: 1 to 128 letters, digits and _, not \
                 starting with a digit; PORT and RAKITRA_* are set by rakitra",
            ))
            .schema(Some(ObjectBuilder::new().schema_type(Type::String)))
            .build(),
    );
    operation
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use serde_json::{Value, json};

    use super::super::tests::{document, properties, set};
    use super::*;

    #[test]
    fn domain_and_env_answers_serialize_as_documented() {
        let domains = Domains {
            domains: vec![DomainInfo {
                id: "d".to_owned(),
                app_id: "a".to_owned(),
                host: "*.example.com".to_owned(),
                redirect_to: None,
                created_at_unix_ms: 1,
                certificate: CertificateInfo {
                    state: CertificateState::NeedsDns01,
                    not_after_unix_ms: None,
                    failures: 0,
                    next_attempt_unix_ms: None,
                    last_error: None,
                },
            }],
        };
        let env = EnvVars {
            env_vars: vec![EnvVarInfo {
                name: "TOKEN".to_owned(),
                created_at_unix_ms: 2,
                updated_at_unix_ms: 3,
            }],
        };
        let value = EnvValue {
            name: "TOKEN".to_owned(),
            value: Secret::new("s3cret".to_owned()),
        };

        assert_eq!(
            serde_json::to_value(&domains).unwrap(),
            json!({"domains": [{"id": "d", "app_id": "a", "host": "*.example.com", "created_at_unix_ms": 1,
                "certificate": {"state": "needs_dns01", "failures": 0}}]})
        );
        assert_eq!(
            serde_json::to_value(&env).unwrap(),
            json!({"env_vars": [{"name": "TOKEN", "created_at_unix_ms": 2, "updated_at_unix_ms": 3}]})
        );
        assert_eq!(
            serde_json::to_value(&value).unwrap(),
            json!({"name": "TOKEN", "value": "s3cret"})
        );
        assert!(!format!("{value:?}").contains("s3cret"));
        for (name, fields) in [
            ("Domains", set(&["domains"])),
            ("EnvVars", set(&["env_vars"])),
            (
                "EnvVarInfo",
                set(&["name", "created_at_unix_ms", "updated_at_unix_ms"]),
            ),
            ("EnvValue", set(&["name", "value"])),
        ] {
            let (names, required) = properties(name);
            assert_eq!((names, required), (fields.clone(), fields), "{name}");
        }
        // Only a domain that redirects names a target.
        assert_eq!(
            properties("DomainInfo"),
            (
                set(&[
                    "id",
                    "app_id",
                    "host",
                    "redirect_to",
                    "created_at_unix_ms",
                    "certificate"
                ]),
                set(&["id", "app_id", "host", "created_at_unix_ms", "certificate"])
            )
        );
        // Only what a failed order left is optional, and the end of a
        // certificate that exists.
        assert_eq!(
            properties("CertificateInfo"),
            (
                set(&[
                    "state",
                    "not_after_unix_ms",
                    "failures",
                    "next_attempt_unix_ms",
                    "last_error"
                ]),
                set(&["state", "failures"])
            )
        );
    }

    #[test]
    fn a_certificate_state_a_later_server_sends_reads_as_unknown_and_is_never_sent() {
        let later: CertificateState = serde_json::from_value(json!("revoked")).unwrap();

        assert_eq!(later, CertificateState::Unknown);
        assert!(serde_json::to_value(CertificateState::Unknown).is_err());
        for (state, text) in [
            (CertificateState::None, "none"),
            (CertificateState::Valid, "valid"),
            (CertificateState::Expiring, "expiring"),
            (CertificateState::Expired, "expired"),
            (CertificateState::NeedsDns01, "needs_dns01"),
            (CertificateState::Disabled, "disabled"),
        ] {
            assert_eq!(serde_json::to_value(state).unwrap(), json!(text));
        }
    }

    #[test]
    fn domain_and_env_requests_take_exactly_their_fields() {
        let domain: NewDomainRequest =
            serde_json::from_value(json!({"host": "shop.example.com"})).unwrap();
        let value: EnvValueRequest = serde_json::from_value(json!({"value": "v"})).unwrap();

        assert_eq!(domain.host, "shop.example.com");
        assert_eq!(domain.redirect_to, None);
        assert_eq!(value.value.expose(), "v");
        for refused in [json!({}), json!({"host": "a.example.com", "app": "web"})] {
            assert!(serde_json::from_value::<NewDomainRequest>(refused).is_err());
        }
        for refused in [json!({}), json!({"value": "v", "secret": true})] {
            assert!(serde_json::from_value::<EnvValueRequest>(refused).is_err());
        }
        assert_eq!(
            properties("NewDomainRequest"),
            (set(&["host", "redirect_to"]), set(&["host"]))
        );
        assert_eq!(
            properties("EnvValueRequest"),
            (set(&["value"]), set(&["value"]))
        );
    }

    #[test]
    fn a_redirecting_domain_serializes_and_is_asked_for_as_documented() {
        let info = DomainInfo {
            id: "d".to_owned(),
            app_id: "a".to_owned(),
            host: "www.example.com".to_owned(),
            redirect_to: Some("example.com".to_owned()),
            created_at_unix_ms: 1,
            certificate: CertificateInfo {
                state: CertificateState::Expiring,
                not_after_unix_ms: Some(9),
                failures: 2,
                next_attempt_unix_ms: Some(10),
                last_error: Some("the CA said no".to_owned()),
            },
        };
        let asked = json!({"host": "www.example.com", "redirect_to": "example.com"});

        let request: NewDomainRequest = serde_json::from_value(asked.clone()).unwrap();

        assert_eq!(
            serde_json::to_value(&info).unwrap(),
            json!({
                "id": "d",
                "app_id": "a",
                "host": "www.example.com",
                "redirect_to": "example.com",
                "created_at_unix_ms": 1,
                "certificate": {
                    "state": "expiring",
                    "not_after_unix_ms": 9,
                    "failures": 2,
                    "next_attempt_unix_ms": 10,
                    "last_error": "the CA said no"
                }
            })
        );
        assert_eq!(serde_json::to_value(&request).unwrap(), asked);
    }

    #[test]
    fn a_git_source_serializes_and_is_asked_for_as_documented() {
        let info = GitSourceInfo {
            url: "https://github.com/shop/web.git".to_owned(),
            branch: "main".to_owned(),
            has_token: false,
            username: None,
            has_webhook: false,
            created_at_unix_ms: 1,
            updated_at_unix_ms: 2,
        };
        let private = GitSourceInfo {
            has_token: true,
            username: Some("x-access-token".to_owned()),
            has_webhook: true,
            ..info.clone()
        };
        assert_eq!(
            serde_json::to_value(&info).unwrap(),
            json!({"url": "https://github.com/shop/web.git", "branch": "main",
                   "has_token": false, "username": null, "has_webhook": false,
                   "created_at_unix_ms": 1, "updated_at_unix_ms": 2})
        );
        assert_eq!(
            serde_json::to_value(&private).unwrap(),
            json!({"url": "https://github.com/shop/web.git", "branch": "main",
                   "has_token": true, "username": "x-access-token", "has_webhook": true,
                   "created_at_unix_ms": 1, "updated_at_unix_ms": 2})
        );
        let asked: GitSourceRequest =
            serde_json::from_value(json!({"url": "https://a.b/c", "branch": "main"})).unwrap();
        assert_eq!(
            (asked.url.as_str(), asked.branch.as_str()),
            ("https://a.b/c", "main")
        );
        for refused in [
            json!({"url": "https://a.b/c"}),
            json!({"branch": "main"}),
            json!({"url": "https://a.b/c", "branch": "main", "token": "t"}),
        ] {
            assert!(serde_json::from_value::<GitSourceRequest>(refused).is_err());
        }
        let all = set(&[
            "url",
            "branch",
            "has_token",
            "username",
            "has_webhook",
            "created_at_unix_ms",
            "updated_at_unix_ms",
        ]);
        assert_eq!(properties("GitSourceInfo"), (all.clone(), all));
        let asked = set(&["url", "branch"]);
        assert_eq!(properties("GitSourceRequest"), (asked.clone(), asked));
    }

    #[test]
    fn a_git_token_is_asked_for_with_its_url_and_kept_out_of_debug() {
        let full: GitTokenRequest = serde_json::from_value(
            json!({"url": "https://a.b/c", "token": "ghp_s3cret", "username": "bot"}),
        )
        .unwrap();
        let bare: GitTokenRequest =
            serde_json::from_value(json!({"url": "https://a.b/c", "token": "t"})).unwrap();
        let null: GitTokenRequest =
            serde_json::from_value(json!({"url": "https://a.b/c", "token": "t", "username": null}))
                .unwrap();

        assert!(!format!("{full:?}").contains("ghp_s3cret"));
        assert_eq!(
            (
                full.url.as_str(),
                full.token.expose().as_str(),
                full.username.as_deref()
            ),
            ("https://a.b/c", "ghp_s3cret", Some("bot"))
        );
        assert_eq!((bare.token.expose().as_str(), bare.username), ("t", None));
        assert_eq!(null.username, None);
        for refused in [
            json!({"token": "t"}),
            json!({"url": "https://a.b/c"}),
            json!({"url": "https://a.b/c", "token": "t", "branch": "main"}),
            json!({"url": "https://a.b/c", "token": 1}),
        ] {
            assert!(serde_json::from_value::<GitTokenRequest>(refused).is_err());
        }
        assert_eq!(
            properties("GitTokenRequest"),
            (set(&["url", "token", "username"]), set(&["url", "token"]))
        );
    }

    #[test]
    fn webhook_operations_document_their_answers() {
        let document = document();
        let responses = |path: &str, method: &str| -> Vec<String> {
            document["paths"][path][method]["responses"]
                .as_object()
                .unwrap()
                .keys()
                .cloned()
                .collect()
        };
        let description = |path: &str, method: &str, status: &str| -> Value {
            document["paths"][path][method]["responses"][status]["description"].clone()
        };

        assert_eq!(
            responses(APP_GIT_WEBHOOK_PATH, "post"),
            ["201", "401", "403", "404", "409", "default"]
        );
        assert_eq!(
            document["paths"][APP_GIT_WEBHOOK_PATH]["post"]["responses"]["201"]["content"]["application/json"]
                ["schema"]["$ref"],
            "#/components/schemas/GitWebhookSecret"
        );
        assert_eq!(
            description(APP_GIT_WEBHOOK_PATH, "post", "409"),
            "no_git_source"
        );
        assert!(
            document["paths"][APP_GIT_WEBHOOK_PATH]["post"]
                .get("requestBody")
                .is_none()
        );
        assert_eq!(
            responses(APP_GIT_WEBHOOK_PATH, "delete"),
            ["204", "401", "403", "404", "default"]
        );
        assert_eq!(
            description(APP_GIT_WEBHOOK_PATH, "delete", "404"),
            "No such app, or it has no webhook"
        );
    }

    #[test]
    fn a_webhook_secret_is_shown_once_and_kept_out_of_debug() {
        let shown = GitWebhookSecret {
            secret: Secret::new("rkh1_s3cret".to_owned()),
        };

        assert!(!format!("{shown:?}").contains("s3cret"));
        assert_eq!(
            serde_json::to_value(&shown).unwrap(),
            json!({"secret": "rkh1_s3cret"})
        );
        let all = set(&["secret"]);
        assert_eq!(properties("GitWebhookSecret"), (all.clone(), all));
    }

    #[test]
    fn an_env_var_path_takes_the_app_id_and_the_name() {
        let document = document();

        for method in ["get", "put", "delete"] {
            let parameters = &document["paths"][APP_ENV_VAR_PATH][method]["parameters"];
            let names: Vec<&str> = parameters
                .as_array()
                .unwrap()
                .iter()
                .map(|parameter| parameter["name"].as_str().unwrap())
                .collect();
            assert_eq!(names, ["id", "name"], "{method}");
            assert_eq!(parameters[1]["in"], "path");
            assert_eq!(parameters[1]["required"], true);
        }
    }

    #[test]
    fn domain_and_env_operations_document_their_answers() {
        let document = document();
        let responses = |path: &str, method: &str| -> Vec<String> {
            document["paths"][path][method]["responses"]
                .as_object()
                .unwrap()
                .keys()
                .cloned()
                .collect()
        };
        let description = |path: &str, method: &str, status: &str| -> Value {
            document["paths"][path][method]["responses"][status]["description"].clone()
        };

        assert_eq!(
            responses(APP_DOMAINS_PATH, "post"),
            ["201", "400", "401", "403", "404", "409", "422", "default"]
        );
        assert_eq!(
            description(APP_DOMAINS_PATH, "post", "409"),
            "domain_taken or domain_limit_reached"
        );
        assert_eq!(
            description(APP_DOMAINS_PATH, "post", "422"),
            "domain_invalid or redirect_invalid"
        );
        assert_eq!(
            responses(DOMAIN_PATH, "delete"),
            ["204", "401", "403", "404", "409", "default"]
        );
        assert_eq!(
            description(DOMAIN_PATH, "delete", "409"),
            "domain_redirect_target"
        );
        assert_eq!(
            responses(APP_ENV_PATH, "get"),
            ["200", "401", "403", "404", "default"]
        );
        assert_eq!(
            responses(APP_ENV_VAR_PATH, "get"),
            ["200", "401", "403", "404", "default"]
        );
        assert_eq!(description(APP_ENV_VAR_PATH, "get", "403"), SUDO);
        assert_eq!(
            responses(APP_ENV_VAR_PATH, "put"),
            ["200", "400", "401", "403", "404", "409", "422", "default"]
        );
        assert_eq!(
            description(APP_ENV_VAR_PATH, "put", "422"),
            "env_name_invalid or env_value_invalid"
        );
        assert_eq!(
            responses(APP_ENV_VAR_PATH, "delete"),
            ["204", "401", "403", "404", "default"]
        );
        assert_eq!(
            responses(APP_GIT_PATH, "get"),
            ["200", "401", "403", "404", "default"]
        );
        assert_eq!(
            responses(APP_GIT_PATH, "put"),
            ["200", "400", "401", "403", "404", "409", "422", "default"]
        );
        assert_eq!(
            description(APP_GIT_PATH, "put", "422"),
            "git_source_invalid"
        );
        assert_eq!(
            responses(APP_GIT_PATH, "delete"),
            ["204", "401", "403", "404", "default"]
        );
        assert_eq!(
            responses(APP_GIT_TOKEN_PATH, "put"),
            ["204", "400", "401", "403", "404", "409", "422", "default"]
        );
        assert_eq!(
            description(APP_GIT_TOKEN_PATH, "put", "409"),
            "no_git_source or git_source_changed"
        );
        assert_eq!(
            description(APP_GIT_TOKEN_PATH, "put", "422"),
            "git_source_invalid or git_token_invalid"
        );
        assert_eq!(
            responses(APP_GIT_TOKEN_PATH, "delete"),
            ["204", "401", "403", "404", "default"]
        );
        assert_eq!(
            description(APP_GIT_TOKEN_PATH, "delete", "404"),
            "No such app, or it has no token"
        );
        assert_eq!(
            document["paths"][APP_ENV_VAR_PATH]["get"]["responses"]["200"]["content"]["application/json"]
                ["schema"]["$ref"],
            "#/components/schemas/EnvValue"
        );
    }
}
