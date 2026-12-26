//! The receivers of Git webhooks (step 3.6c, ADR 0014): the paths GitHub
//! and GitLab send a push to. They take no session: the webhook's secret
//! is the only proof of where a request comes from.

use utoipa::openapi::path::{
    HttpMethod, Operation, ParameterBuilder, ParameterIn, PathItemBuilder,
};
use utoipa::openapi::request_body::RequestBodyBuilder;
use utoipa::openapi::schema::{ObjectBuilder, Type};
use utoipa::openapi::{ContentBuilder, PathsBuilder, Required, ResponseBuilder, Responses};

use super::{JSON, error, operation};

/// `POST`: a delivery from a GitHub webhook, signed with HMAC-SHA256 in
/// `X-Hub-Signature-256`.
pub const GITHUB_HOOK_PATH: &str = "/v1/hooks/{id}/github";

/// `POST`: a delivery from a GitLab webhook, with the secret in
/// `X-Gitlab-Token`.
pub const GITLAB_HOOK_PATH: &str = "/v1/hooks/{id}/gitlab";

/// The largest delivery a receiver reads: 1 MiB.
pub const MAX_HOOK_BODY_BYTES: usize = 1024 * 1024;

/// Why a receiver answers 401: the same for every cause, so that it tells
/// nothing about the app.
const NOT_SIGNED: &str = "No such app, it has no webhook, or the delivery is not signed \
                          with its secret";

/// Adds the receivers to `paths`.
pub(crate) fn add_paths(paths: PathsBuilder) -> PathsBuilder {
    paths
        .path(
            GITHUB_HOOK_PATH,
            receiver(
                "receive_github_hook",
                "Takes a delivery from a GitHub webhook. Only a push to the \
                 Git source's branch queues a Git deployment; other events, \
                 a ping included, are taken and do nothing",
                &[
                    (
                        "X-Hub-Signature-256",
                        "sha256= and the hex HMAC-SHA256 of the body",
                    ),
                    ("X-GitHub-Event", "The event: push, ping, and so on"),
                    (
                        "X-GitHub-Delivery",
                        "The delivery's id, which a resent delivery repeats",
                    ),
                ],
            ),
        )
        .path(
            GITLAB_HOOK_PATH,
            receiver(
                "receive_gitlab_hook",
                "Takes a delivery from a GitLab webhook. Only a push to the \
                 Git source's branch queues a Git deployment; other events \
                 are taken and do nothing",
                &[
                    ("X-Gitlab-Token", "The webhook's secret"),
                    ("X-Gitlab-Event", "The event: Push Hook, and so on"),
                    (
                        "Idempotency-Key",
                        "The delivery's id, which a resent delivery repeats; \
                         X-Gitlab-Event-UUID without it",
                    ),
                ],
            ),
        )
}

/// The `POST` of one receiver, taking the app's id in its path and the
/// `headers` of its Git host.
fn receiver(id: &str, summary: &str, headers: &[(&str, &str)]) -> utoipa::openapi::path::PathItem {
    let empty = |what: &str| ResponseBuilder::new().description(what).build();
    let mut post: Operation = operation(
        id,
        summary,
        Responses::builder()
            .response(
                "202",
                empty(
                    "The push is queued, taken by a Git deployment that waits, \
                     or was taken before",
                ),
            )
            .response(
                "204",
                empty(
                    "Taken without doing anything: another event, branch or \
                     tag, or a branch deleted",
                ),
            )
            .response(
                "400",
                error("The event, body or delivery id is not what the Git host sends"),
            )
            .response("401", error(NOT_SIGNED))
            .response("413", error("The body is larger than 1 MiB"))
            .response("415", error("The body is not sent as application/json"))
            .response(
                "503",
                error("10 deployments of the app already wait: the Git host may resend it"),
            ),
    );
    let string = || ObjectBuilder::new().schema_type(Type::String);
    let mut parameters = vec![
        ParameterBuilder::new()
            .name("id")
            .parameter_in(ParameterIn::Path)
            .required(Required::True)
            .description(Some("The app's id"))
            .schema(Some(string()))
            .build(),
    ];
    parameters.extend(headers.iter().map(|(name, what)| {
        ParameterBuilder::new()
            .name(*name)
            .parameter_in(ParameterIn::Header)
            .required(Required::False)
            .description(Some(*what))
            .schema(Some(string()))
            .build()
    }));
    post.parameters = Some(parameters);
    post.request_body = Some(
        RequestBodyBuilder::new()
            .description(Some("The Git host's JSON payload, of at most 1 MiB"))
            .content(
                JSON,
                ContentBuilder::new()
                    .schema(Some(ObjectBuilder::new().schema_type(Type::Object)))
                    .build(),
            )
            .required(Some(Required::True))
            .build(),
    );
    PathItemBuilder::new()
        .operation(HttpMethod::Post, post)
        .build()
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn a_delivery_may_be_one_mib_as_adr_0014_says() {
        // GitHub caps its payloads at 25 MB, but a push names at most 20
        // commits, which fit with room to spare.
        assert_eq!(MAX_HOOK_BODY_BYTES, 1_048_576);
    }
}
