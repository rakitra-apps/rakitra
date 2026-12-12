//! The audit log (step 2.5f): its types and its path in the document.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa::openapi::path::{HttpMethod, ParameterBuilder, ParameterIn, PathItemBuilder};
use utoipa::openapi::schema::{ObjectBuilder, Type};
use utoipa::openapi::{PathsBuilder, Required};

use super::workloads::read;
use super::{error, operation, signed_in};

/// `GET`: audit events, oldest first ([`AuditEvents`]), from after the
/// event `after` (0, the default, for the start), at most `limit` (1 to
/// [`MAX_AUDIT_LIMIT`], default [`DEFAULT_AUDIT_LIMIT`]) at a time.
pub const AUDIT_PATH: &str = "/v1/audit";

/// The most events one `GET /v1/audit` answers.
pub const MAX_AUDIT_LIMIT: u32 = 1000;

/// How many events `GET /v1/audit` answers without a `limit`.
pub const DEFAULT_AUDIT_LIMIT: u32 = 100;

/// An event of the audit log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AuditEventInfo {
    /// Its place in the log: later events have larger numbers. Pass the
    /// last one as `after` for the next page.
    pub seq: i64,
    /// Its id.
    pub id: String,
    /// When it was recorded, in Unix milliseconds.
    pub at_unix_ms: i64,
    /// Who acted: a username, `root` or `rakitrad`.
    pub actor: String,
    /// What was done, such as `project.create` or `env.reveal`.
    pub action: String,
    /// What it was done to, such as `shop (<id>)`; `null` when nothing in
    /// particular.
    #[schema(required = true)]
    pub target: Option<String>,
    /// Where the request came from, such as `socket:uid=1000`.
    pub source: String,
}

/// The answer of `GET /v1/audit`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AuditEvents {
    /// The events, oldest first. Fewer than `limit` means the log ends
    /// there, for now.
    pub events: Vec<AuditEventInfo>,
}

/// `paths`, with the path of this module.
pub(super) fn add_paths(paths: PathsBuilder) -> PathsBuilder {
    let mut list = signed_in(operation(
        "audit_events",
        "Audit events, oldest first, a page at a time",
        read("The events", "AuditEvents").response(
            "400",
            error("after or limit is not a number in range, or the query holds anything else"),
        ),
    ));
    list.parameters = Some(vec![
        query(
            "after",
            "The seq of the last event already read; 0, the default, for the start",
            ObjectBuilder::new()
                .schema_type(Type::Integer)
                .format(Some(utoipa::openapi::SchemaFormat::KnownFormat(
                    utoipa::openapi::KnownFormat::Int64,
                )))
                .minimum(Some(0))
                .default(Some(0.into())),
        ),
        query(
            "limit",
            "The most events to answer",
            ObjectBuilder::new()
                .schema_type(Type::Integer)
                .minimum(Some(1))
                .maximum(Some(MAX_AUDIT_LIMIT))
                .default(Some(DEFAULT_AUDIT_LIMIT.into())),
        ),
    ]);
    paths.path(
        AUDIT_PATH,
        PathItemBuilder::new()
            .operation(HttpMethod::Get, list)
            .build(),
    )
}

/// An optional query parameter `name` of `schema`.
pub(super) fn query(
    name: &str,
    description: &str,
    schema: ObjectBuilder,
) -> utoipa::openapi::path::Parameter {
    ParameterBuilder::new()
        .name(name)
        .parameter_in(ParameterIn::Query)
        .required(Required::False)
        .description(Some(description))
        .schema(Some(schema))
        .build()
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use serde_json::json;

    use super::super::tests::{document, properties, set};
    use super::*;

    #[test]
    fn audit_answers_serialize_as_documented() {
        let events = AuditEvents {
            events: vec![AuditEventInfo {
                seq: 7,
                id: "e".to_owned(),
                at_unix_ms: 1,
                actor: "ops".to_owned(),
                action: "env.reveal".to_owned(),
                target: None,
                source: "socket:uid=1000".to_owned(),
            }],
        };

        assert_eq!(
            serde_json::to_value(&events).unwrap(),
            json!({"events": [{
                "seq": 7, "id": "e", "at_unix_ms": 1, "actor": "ops",
                "action": "env.reveal", "target": null, "source": "socket:uid=1000"
            }]})
        );
        let (names, required) = properties("AuditEvents");
        assert_eq!((names, required), (set(&["events"]), set(&["events"])));
        let all = set(&[
            "seq",
            "id",
            "at_unix_ms",
            "actor",
            "action",
            "target",
            "source",
        ]);
        let (names, required) = properties("AuditEventInfo");
        assert_eq!((names, required), (all.clone(), all));
    }

    #[test]
    fn the_audit_page_is_chosen_in_the_query() {
        let document = document();
        let operation = &document["paths"][AUDIT_PATH]["get"];
        let parameters = operation["parameters"].as_array().unwrap();

        let described: Vec<(&str, &str, bool)> = parameters
            .iter()
            .map(|parameter| {
                (
                    parameter["name"].as_str().unwrap(),
                    parameter["in"].as_str().unwrap(),
                    parameter["required"].as_bool().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            described,
            [("after", "query", false), ("limit", "query", false)]
        );
        assert_eq!(parameters[0]["schema"]["minimum"], 0);
        assert_eq!(parameters[0]["schema"]["default"], 0);
        assert_eq!(parameters[1]["schema"]["minimum"], 1);
        assert_eq!(parameters[1]["schema"]["maximum"], 1000);
        assert_eq!(parameters[1]["schema"]["default"], 100);
        let responses: Vec<&String> = operation["responses"].as_object().unwrap().keys().collect();
        assert_eq!(responses, ["200", "400", "401", "403", "default"]);
    }
}
