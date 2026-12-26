//! What a delivery from a Git host asks for (step 3.6c, ADR 0014), read
//! only once its signature matched: the event, whether its push reaches
//! the Git source's branch, and the delivery's id.
//!
//! The payload is a third party's, with many fields that change over
//! time, so unknown fields are ignored; the ones read must have their
//! documented type, and each at most once.

use axum::http::{HeaderMap, HeaderValue};
use rakitra_core::{GitBranch, WebhookDelivery, WebhookProvider};
use serde::Deserialize;

/// What GitHub's `ref` and GitLab's start with for a branch.
const BRANCH_REF: &str = "refs/heads/";

/// A delivery's header or payload is not what its Git host sends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Malformed;

/// The fields of a push payload this reads. GitHub and GitLab both name
/// the ref `ref` and the commit after the push `after`; GitHub also says
/// `deleted`.
#[derive(Deserialize)]
struct PushPayload {
    #[serde(rename = "ref")]
    reference: String,
    #[serde(default)]
    deleted: bool,
    #[serde(default)]
    after: Option<String>,
}

/// The header that names the signature: GitHub's HMAC or GitLab's token.
pub(crate) const fn signature_header(provider: WebhookProvider) -> &'static str {
    match provider {
        WebhookProvider::Github => "x-hub-signature-256",
        WebhookProvider::Gitlab => "x-gitlab-token",
    }
}

/// Whether the delivery is a push: GitHub's `X-GitHub-Event: push`, or
/// GitLab's `X-Gitlab-Event: Push Hook`. Another event is not.
///
/// # Errors
///
/// [`Malformed`] when the header is missing, sent twice, or not text.
pub(crate) fn is_push(provider: WebhookProvider, headers: &HeaderMap) -> Result<bool, Malformed> {
    let (name, push) = match provider {
        WebhookProvider::Github => ("x-github-event", "push"),
        WebhookProvider::Gitlab => ("x-gitlab-event", "Push Hook"),
    };
    let event = single(headers, name).ok_or(Malformed)?;
    Ok(event.to_str().map_err(|_| Malformed)? == push)
}

/// Whether a push `payload` moves `branch` to a commit: its `ref` is
/// `refs/heads/<branch>` and it does not delete the branch (`deleted`
/// true, or `after` all zeros). Another branch or a tag does not.
///
/// # Errors
///
/// [`Malformed`] for a payload that is not a JSON object with a text
/// `ref`, or whose `deleted` or `after` has another type, or that names
/// one of them twice.
pub(crate) fn pushes_to(payload: &[u8], branch: &GitBranch) -> Result<bool, Malformed> {
    let push: PushPayload = serde_json::from_slice(payload).map_err(|_| Malformed)?;
    let deleted = push.deleted
        || push
            .after
            .is_some_and(|after| !after.is_empty() && after.bytes().all(|byte| byte == b'0'));
    let reached = push.reference.strip_prefix(BRANCH_REF) == Some(branch.as_str());
    Ok(reached && !deleted)
}

/// The delivery's id: GitHub's `X-GitHub-Delivery`; GitLab's
/// `Idempotency-Key`, or `X-Gitlab-Event-UUID` when it has none.
///
/// # Errors
///
/// [`Malformed`] when the header is missing, sent twice, or not an id of
/// 1 to 64 ASCII letters, digits and `-`. A GitLab `Idempotency-Key`
/// that is not an id is not passed over for the other header.
pub(crate) fn delivery(
    provider: WebhookProvider,
    headers: &HeaderMap,
) -> Result<WebhookDelivery, Malformed> {
    let name = match provider {
        WebhookProvider::Github => "x-github-delivery",
        WebhookProvider::Gitlab if headers.contains_key("idempotency-key") => "idempotency-key",
        WebhookProvider::Gitlab => "x-gitlab-event-uuid",
    };
    single(headers, name)
        .and_then(|value| value.to_str().ok())
        .and_then(|text| text.parse().ok())
        .ok_or(Malformed)
}

/// The value of the header `name`, when `headers` hold it exactly once.
pub(crate) fn single<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a HeaderValue> {
    let mut values = headers.get_all(name).iter();
    match (values.next(), values.next()) {
        (Some(value), None) => Some(value),
        _ => None,
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    const GITHUB: WebhookProvider = WebhookProvider::Github;
    const GITLAB: WebhookProvider = WebhookProvider::Gitlab;

    fn headers(pairs: &[(&'static str, &[u8])]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.append(*name, HeaderValue::from_bytes(value).unwrap());
        }
        map
    }

    fn main() -> GitBranch {
        "main".parse().unwrap()
    }

    #[test]
    fn each_host_names_its_signature_header() {
        rakitra_testkit::log::init();
        assert_eq!(signature_header(GITHUB), "x-hub-signature-256");
        assert_eq!(signature_header(GITLAB), "x-gitlab-token");
    }

    #[test]
    fn only_a_push_event_is_a_push() {
        rakitra_testkit::log::init();
        assert_eq!(
            is_push(GITHUB, &headers(&[("x-github-event", b"push")])),
            Ok(true)
        );
        assert_eq!(
            is_push(GITLAB, &headers(&[("x-gitlab-event", b"Push Hook")])),
            Ok(true)
        );
        for other in [
            &b"ping"[..],
            b"Push",
            b"push ",
            b"pull_request",
            b"",
            b"Push Hook",
        ] {
            assert_eq!(
                is_push(GITHUB, &headers(&[("x-github-event", other)])),
                Ok(false),
                "{other:?}"
            );
        }
        for other in [
            &b"push"[..],
            b"push hook",
            b"Tag Push Hook",
            b"Merge Request Hook",
        ] {
            assert_eq!(
                is_push(GITLAB, &headers(&[("x-gitlab-event", other)])),
                Ok(false),
                "{other:?}"
            );
        }
    }

    #[test]
    fn an_event_header_missing_twice_or_not_text_is_malformed() {
        rakitra_testkit::log::init();
        // Each host reads its own header only.
        assert_eq!(
            is_push(GITHUB, &headers(&[("x-gitlab-event", b"push")])),
            Err(Malformed)
        );
        assert_eq!(
            is_push(GITLAB, &headers(&[("x-github-event", b"Push Hook")])),
            Err(Malformed)
        );
        let twice = headers(&[("x-github-event", b"push"), ("x-github-event", b"push")]);
        assert_eq!(is_push(GITHUB, &twice), Err(Malformed));
        let binary = headers(&[("x-github-event", b"push\xff")]);
        assert_eq!(is_push(GITHUB, &binary), Err(Malformed));
    }

    #[test]
    fn a_push_to_the_branch_reaches_it() {
        rakitra_testkit::log::init();
        let github = br#"{"ref":"refs/heads/main","before":"a","after":"0123abc","deleted":false,"commits":[{"id":"x"}]}"#;
        let gitlab = br#"{"object_kind":"push","ref":"refs/heads/main","after":"da1560886d4f094c3e6c9ef40349f7d38b5d27d7"}"#;
        let bare = br#"{"ref":"refs/heads/main"}"#;
        let nested: &[u8] = "{\"ref\":\"refs/heads/release/2.x\"}".as_bytes();

        assert_eq!(pushes_to(github, &main()), Ok(true));
        assert_eq!(pushes_to(gitlab, &main()), Ok(true));
        assert_eq!(pushes_to(bare, &main()), Ok(true));
        assert_eq!(pushes_to(nested, &"release/2.x".parse().unwrap()), Ok(true));
    }

    #[test]
    fn another_branch_a_tag_or_a_deletion_does_not_reach_it() {
        rakitra_testkit::log::init();
        for payload in [
            &br#"{"ref":"refs/heads/dev"}"#[..],
            br#"{"ref":"refs/heads/main2"}"#,
            br#"{"ref":"refs/heads/mai"}"#,
            br#"{"ref":"refs/heads/main/x"}"#,
            br#"{"ref":"refs/tags/main"}"#,
            br#"{"ref":"refs/heads/Main"}"#,
            br#"{"ref":"main"}"#,
            br#"{"ref":"refs/heads/"}"#,
            br#"{"ref":""}"#,
            br#"{"ref":"refs/remotes/origin/main"}"#,
            br#"{"ref":"xrefs/heads/main"}"#,
            br#"{"ref":"refs/heads/main","deleted":true}"#,
            br#"{"ref":"refs/heads/main","after":"0000000000000000000000000000000000000000"}"#,
            br#"{"ref":"refs/heads/main","after":"0"}"#,
        ] {
            assert_eq!(
                pushes_to(payload, &main()),
                Ok(false),
                "{}",
                String::from_utf8_lossy(payload)
            );
        }
    }

    #[test]
    fn an_after_that_is_not_all_zeros_does_not_delete() {
        rakitra_testkit::log::init();
        for after in ["", "00000000000000000000000000000000000000a0", "a", "0 "] {
            let payload = format!(r#"{{"ref":"refs/heads/main","after":"{after}"}}"#);
            assert_eq!(pushes_to(payload.as_bytes(), &main()), Ok(true), "{after}");
        }
        let unset = br#"{"ref":"refs/heads/main","after":null,"deleted":false}"#;
        assert_eq!(pushes_to(unset, &main()), Ok(true));
    }

    #[test]
    fn a_payload_that_is_not_a_push_object_is_malformed() {
        rakitra_testkit::log::init();
        for payload in [
            &b""[..],
            b"null",
            b"[]",
            b"\"refs/heads/main\"",
            b"{}",
            br#"{"ref":null}"#,
            br#"{"ref":1}"#,
            br#"{"ref":"refs/heads/main","deleted":"true"}"#,
            br#"{"ref":"refs/heads/main","deleted":1}"#,
            br#"{"ref":"refs/heads/main","after":0}"#,
            br#"{"ref":"refs/heads/dev","ref":"refs/heads/main"}"#,
            br#"{"ref":"refs/heads/main","deleted":false,"deleted":true}"#,
            br#"{"ref":"refs/heads/main"} x"#,
            br#"{"ref":"refs/heads/main""#,
            b"{\"ref\":\"refs/heads/ma\xffin\"}",
        ] {
            assert_eq!(
                pushes_to(payload, &main()),
                Err(Malformed),
                "{}",
                String::from_utf8_lossy(payload)
            );
        }
    }

    #[test]
    fn a_deeply_nested_payload_does_not_overflow_the_stack() {
        rakitra_testkit::log::init();
        let nested = |field: &[u8]| {
            let mut deep = br#"{"ref":"refs/heads/main","#.to_vec();
            deep.extend_from_slice(field);
            deep.extend(std::iter::repeat_n(b'[', 100_000));
            deep.extend(std::iter::repeat_n(b']', 100_000));
            deep.push(b'}');
            deep
        };
        // A field the payload does not read is skipped without recursion.
        assert_eq!(pushes_to(&nested(br#""commits":"#), &main()), Ok(true));
        // A field it reads must have its own shape.
        assert_eq!(pushes_to(&nested(br#""after":"#), &main()), Err(Malformed));
    }

    #[test]
    fn github_names_its_delivery_in_x_github_delivery() {
        rakitra_testkit::log::init();
        let id = "72d3162e-cc78-11e3-81ab-4c9367dc0958";
        let found = delivery(GITHUB, &headers(&[("x-github-delivery", id.as_bytes())]));
        assert_eq!(found.map(|found| found.to_string()), Ok(id.to_owned()));
        // GitLab's headers are not GitHub's.
        let gitlab = headers(&[("idempotency-key", b"a"), ("x-gitlab-event-uuid", b"b")]);
        assert_eq!(delivery(GITHUB, &gitlab), Err(Malformed));
    }

    #[test]
    fn gitlab_names_its_delivery_in_idempotency_key_or_else_its_event_uuid() {
        rakitra_testkit::log::init();
        let both = headers(&[
            ("idempotency-key", b"key-1"),
            ("x-gitlab-event-uuid", b"uuid-1"),
        ]);
        let uuid = headers(&[("x-gitlab-event-uuid", b"uuid-1")]);
        let bad_key = headers(&[
            ("idempotency-key", b"no spaces"),
            ("x-gitlab-event-uuid", b"u"),
        ]);

        assert_eq!(delivery(GITLAB, &both).unwrap().as_str(), "key-1");
        assert_eq!(delivery(GITLAB, &uuid).unwrap().as_str(), "uuid-1");
        assert_eq!(delivery(GITLAB, &bad_key), Err(Malformed));
        assert_eq!(
            delivery(GITLAB, &headers(&[("x-github-delivery", b"a")])),
            Err(Malformed)
        );
    }

    #[test]
    fn a_delivery_id_missing_twice_or_out_of_shape_is_malformed() {
        rakitra_testkit::log::init();
        let long = "a".repeat(65);
        let longest = "a".repeat(64);
        for value in [
            &b""[..],
            b"a b",
            b"a_b",
            b"a/b",
            "é".as_bytes(),
            long.as_bytes(),
            b"\xff",
        ] {
            let found = delivery(GITHUB, &headers(&[("x-github-delivery", value)]));
            assert_eq!(found, Err(Malformed), "{value:?}");
        }
        assert!(
            delivery(
                GITHUB,
                &headers(&[("x-github-delivery", longest.as_bytes())])
            )
            .is_ok()
        );
        assert_eq!(delivery(GITHUB, &HeaderMap::new()), Err(Malformed));
        let twice = headers(&[("x-github-delivery", b"a"), ("x-github-delivery", b"a")]);
        assert_eq!(delivery(GITHUB, &twice), Err(Malformed));
    }

    #[test]
    fn single_takes_a_header_sent_exactly_once() {
        rakitra_testkit::log::init();
        let once = headers(&[("x", b"1")]);
        let twice = headers(&[("x", b"1"), ("x", b"2")]);
        assert_eq!(
            single(&once, "x").map(HeaderValue::as_bytes),
            Some(&b"1"[..])
        );
        assert_eq!(single(&twice, "x"), None);
        assert_eq!(single(&once, "y"), None);
    }
}
