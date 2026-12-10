//! Messages on `helper.sock`, between `rakitrad` and `rakitra-helper`.
//!
//! The helper runs as root, so this list is its whole allowlist: a request
//! that is not a variant here cannot reach it. Every variant that does
//! something privileged gets its own typed fields (ADR 0002), never a
//! command line or a free-form string. The enums are deliberately not
//! `#[non_exhaustive]`: the helper must match every request explicitly, so a
//! new variant cannot slip through a catch-all arm.

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::Limits;

/// The largest frame on the helper link: 64 KiB keeps a connection well
/// inside the helper's 3 MB memory budget.
pub const HELPER_MAX_FRAME_LEN: usize = 64 * 1024;

/// How long one frame on the helper link may take.
pub const HELPER_FRAME_TIMEOUT: Duration = Duration::from_secs(5);

/// The limits of the helper link.
///
/// # Panics
///
/// Never: the constants above are valid limits, which a test checks.
#[must_use]
pub fn helper_limits() -> Limits {
    match Limits::new(HELPER_MAX_FRAME_LEN, HELPER_FRAME_TIMEOUT) {
        Ok(limits) => limits,
        Err(_) => unreachable!("the helper limits are within MAX_FRAME_LEN"),
    }
}

/// What `rakitrad` may ask the helper to do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum HelperRequest {
    /// Checks that the helper is up and answering.
    Ping,
    /// Asks which build of the helper is running.
    Version,
}

/// The helper's answer to a [`HelperRequest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum HelperResponse {
    /// The answer to [`HelperRequest::Ping`].
    Pong,
    /// The answer to [`HelperRequest::Version`].
    Version {
        /// The helper's package version, such as `0.1.0`.
        version: String,
        /// The IPC protocol version it speaks.
        protocol: u16,
    },
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use rakitra_core::RequestId;

    use super::*;
    use crate::Envelope;

    #[test]
    fn helper_limits_are_64_kib_and_5_seconds() {
        let limits = helper_limits();

        assert_eq!(limits.max_len(), 65_536);
        assert_eq!(limits.timeout(), Duration::from_secs(5));
    }

    #[test]
    fn requests_have_the_documented_json_form() {
        let cases = [
            (HelperRequest::Ping, r#""ping""#),
            (HelperRequest::Version, r#""version""#),
        ];
        for (request, json) in cases {
            let payload = Envelope::new(RequestId::generate(), request.clone())
                .to_payload(helper_limits())
                .unwrap();
            let text = String::from_utf8(payload).unwrap();
            assert!(text.ends_with(&format!(r#""body":{json}}}"#)), "{text}");
        }
    }

    #[test]
    fn responses_round_trip() {
        let id = RequestId::generate();
        for response in [
            HelperResponse::Pong,
            HelperResponse::Version {
                version: "0.1.0".to_owned(),
                protocol: 1,
            },
        ] {
            let envelope = Envelope::new(id, response);
            let payload = envelope.to_payload(helper_limits()).unwrap();
            assert_eq!(Envelope::from_payload(&payload).unwrap(), envelope);
        }
    }

    #[test]
    fn version_response_json_is_explicit() {
        let response = HelperResponse::Version {
            version: "0.1.0".to_owned(),
            protocol: 1,
        };

        assert_eq!(
            serde_json::to_string(&response).unwrap(),
            r#"{"version":{"version":"0.1.0","protocol":1}}"#
        );
    }

    #[test]
    fn anything_outside_the_allowlist_is_refused() {
        let cases = [
            r#""reboot""#,
            r#""PING""#,
            r#"{"ping":{}}"#,
            r#"{"version":{"verbose":true}}"#,
            r#"["ping"]"#,
            "null",
        ];
        for body in cases {
            let result = serde_json::from_str::<HelperRequest>(body);
            assert!(result.is_err(), "{body} was accepted as {result:?}");
        }
    }

    #[test]
    fn serde_alternative_form_of_a_unit_variant_means_the_same_request() {
        // serde_json also reads {"ping":null} as the unit variant. It names
        // the same allowlisted request, so it grants nothing new.
        assert_eq!(
            serde_json::from_str::<HelperRequest>(r#"{"ping":null}"#).unwrap(),
            HelperRequest::Ping
        );
    }

    #[test]
    fn version_response_requires_both_fields() {
        for json in [
            r#"{"version":{"version":"0.1.0"}}"#,
            r#"{"version":{"protocol":1}}"#,
        ] {
            assert!(
                serde_json::from_str::<HelperResponse>(json).is_err(),
                "{json}"
            );
        }
    }
}
