//! An app's log (step 3.7c, ADR 0015): its types and its paths in the
//! document.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa::openapi::path::{HttpMethod, ParameterBuilder, ParameterIn, PathItemBuilder};
use utoipa::openapi::schema::{ObjectBuilder, Type};
use utoipa::openapi::{ContentBuilder, PathsBuilder, Required, ResponseBuilder};

use super::audit::query;
use super::workloads::read;
use super::{error, operation, signed_in, with_id};

/// `GET`: the last entries of an app's log, or those after `after`
/// ([`Logs`]), at most `lines` (1 to [`MAX_LOG_LINES`], default
/// [`DEFAULT_LOG_LINES`]).
pub const APP_LOGS_PATH: &str = "/v1/apps/{id}/logs";

/// `GET`: an app's log as it is written, as [`EVENT_STREAM`]: the last
/// entries first, or those after `after` or `Last-Event-ID`.
pub const APP_LOG_STREAM_PATH: &str = "/v1/apps/{id}/logs/stream";

/// The media type of a log stream.
pub const EVENT_STREAM: &str = "text/event-stream";

/// The most entries one `GET /v1/apps/{id}/logs` answers.
pub const MAX_LOG_LINES: u8 = 200;

/// How many entries `GET /v1/apps/{id}/logs` answers without `lines`.
pub const DEFAULT_LOG_LINES: u8 = 100;

/// The most log streams rakitrad serves at once; one more answers 429
/// `too_many_log_streams`.
pub const MAX_LOG_STREAMS: usize = 4;

/// The longest a log stream stays open, in seconds: then rakitrad ends it
/// and the client opens another, with `Last-Event-ID`.
pub const MAX_LOG_STREAM_SECS: u64 = 3600;

/// What the app's id means in these paths.
const APP_ID: &str = "The app's id";

/// An entry of an app's log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct LogEntryInfo {
    /// When it was written, in Unix microseconds.
    pub time_unix_us: u64,
    /// The port of the instance that wrote it.
    pub port: u16,
    /// Its syslog priority, from 0 (emergency) to 7 (debug); `null` when it
    /// has none.
    #[schema(required = true, minimum = 0, maximum = 7)]
    pub priority: Option<u8>,
    /// The message, cut at 16 KiB. Bytes that are not UTF-8 are replaced
    /// with U+FFFD.
    pub message: String,
}

/// The answer of `GET /v1/apps/{id}/logs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Logs {
    /// The entries, oldest first.
    pub entries: Vec<LogEntryInfo>,
    /// Where the next read goes on from, as its `after`; `null` while the
    /// log holds nothing.
    #[schema(required = true)]
    pub cursor: Option<String>,
}

/// `paths`, with the paths of this module.
pub(super) fn add_paths(paths: PathsBuilder) -> PathsBuilder {
    let mut list = with_id(
        signed_in(operation(
            "logs",
            "The last entries of an app's log, or those after a cursor",
            read("Found", "Logs")
                .response(
                    "400",
                    error("lines or after is not valid, or the query holds anything else"),
                )
                .response("404", error("No such app"))
                .response(
                    "503",
                    error("The log cannot be read now: no runtime, or two reads already running"),
                ),
        )),
        APP_ID,
    );
    list.parameters.get_or_insert_with(Vec::new).extend([
        after(),
        query(
            "lines",
            "The most entries to answer",
            ObjectBuilder::new()
                .schema_type(Type::Integer)
                .minimum(Some(1))
                .maximum(Some(MAX_LOG_LINES))
                .default(Some(DEFAULT_LOG_LINES.into())),
        ),
    ]);
    let mut stream = with_id(
        signed_in(operation(
            "log_stream",
            "An app's log as it is written",
            read("Found", "Logs")
                .response(
                    "200",
                    ResponseBuilder::new()
                        .description(
                            "The stream: an event `log` per entry, whose data is a \
                             LogEntryInfo as JSON, and the cursor as the `id` of the \
                             last event of each read. A comment keeps the stream alive \
                             every 15 seconds. It ends after an hour, or when the \
                             session ends.",
                        )
                        .content(
                            EVENT_STREAM,
                            ContentBuilder::new()
                                .schema(Some(ObjectBuilder::new().schema_type(Type::String)))
                                .build(),
                        )
                        .build(),
                )
                .response(
                    "400",
                    error("after or Last-Event-ID is not valid, or the query holds anything else"),
                )
                .response("404", error("No such app"))
                .response("429", error("Four log streams are open already"))
                .response(
                    "503",
                    error("The log cannot be read now: no runtime, or two reads already running"),
                ),
        )),
        APP_ID,
    );
    stream.parameters.get_or_insert_with(Vec::new).extend([
        after(),
        ParameterBuilder::new()
            .name("Last-Event-ID")
            .parameter_in(ParameterIn::Header)
            .required(Required::False)
            .description(Some(
                "The id of the last event already read, sent again when a stream \
                 reconnects; it wins over after",
            ))
            .schema(Some(ObjectBuilder::new().schema_type(Type::String)))
            .build(),
    ]);
    paths
        .path(
            APP_LOGS_PATH,
            PathItemBuilder::new()
                .operation(HttpMethod::Get, list)
                .build(),
        )
        .path(
            APP_LOG_STREAM_PATH,
            PathItemBuilder::new()
                .operation(HttpMethod::Get, stream)
                .build(),
        )
}

/// The query parameter `after`: a cursor.
fn after() -> utoipa::openapi::path::Parameter {
    query(
        "after",
        "The cursor of the last read; none for the last entries",
        ObjectBuilder::new()
            .schema_type(Type::String)
            .min_length(Some(1))
            .max_length(Some(256))
            .pattern(Some("^[A-Za-z0-9;=]+$")),
    )
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use serde_json::json;

    use super::super::tests::{document, properties, set};
    use super::*;

    #[test]
    fn the_log_limits_are_as_adr_0015_says() {
        assert_eq!(
            (
                DEFAULT_LOG_LINES,
                MAX_LOG_LINES,
                MAX_LOG_STREAMS,
                MAX_LOG_STREAM_SECS
            ),
            (100, 200, 4, 3600)
        );
        assert_eq!(EVENT_STREAM, "text/event-stream");
    }

    #[test]
    fn log_answers_serialize_as_documented() {
        let logs = Logs {
            entries: vec![LogEntryInfo {
                time_unix_us: 7,
                port: 20_000,
                priority: None,
                message: "up".to_owned(),
            }],
            cursor: Some("s=1".to_owned()),
        };

        assert_eq!(
            serde_json::to_value(&logs).unwrap(),
            json!({
                "entries": [{"time_unix_us": 7, "port": 20000, "priority": null, "message": "up"}],
                "cursor": "s=1"
            })
        );
        let empty = Logs {
            entries: Vec::new(),
            cursor: None,
        };
        assert_eq!(
            serde_json::to_value(&empty).unwrap(),
            json!({"entries": [], "cursor": null})
        );
        let both = set(&["entries", "cursor"]);
        assert_eq!(properties("Logs"), (both.clone(), both));
        let all = set(&["time_unix_us", "port", "priority", "message"]);
        assert_eq!(properties("LogEntryInfo"), (all.clone(), all));
    }

    #[test]
    fn a_log_read_takes_lines_and_after_in_the_query() {
        let document = document();
        let operation = &document["paths"][APP_LOGS_PATH]["get"];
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
            [
                ("id", "path", true),
                ("after", "query", false),
                ("lines", "query", false)
            ]
        );
        assert_eq!(parameters[1]["schema"]["maxLength"], 256);
        assert_eq!(parameters[2]["schema"]["minimum"], 1);
        assert_eq!(parameters[2]["schema"]["maximum"], 200);
        assert_eq!(parameters[2]["schema"]["default"], 100);
        let responses: Vec<&String> = operation["responses"].as_object().unwrap().keys().collect();
        assert_eq!(
            responses,
            ["200", "400", "401", "403", "404", "503", "default"]
        );
    }

    #[test]
    fn a_log_stream_is_an_event_stream_that_resumes_from_last_event_id() {
        let document = document();
        let operation = &document["paths"][APP_LOG_STREAM_PATH]["get"];
        let parameters = operation["parameters"].as_array().unwrap();

        let described: Vec<(&str, &str)> = parameters
            .iter()
            .map(|parameter| {
                (
                    parameter["name"].as_str().unwrap(),
                    parameter["in"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            described,
            [
                ("id", "path"),
                ("after", "query"),
                ("Last-Event-ID", "header")
            ]
        );
        let content: Vec<&String> = operation["responses"]["200"]["content"]
            .as_object()
            .unwrap()
            .keys()
            .collect();
        assert_eq!(content, [EVENT_STREAM]);
        let responses: Vec<&String> = operation["responses"].as_object().unwrap().keys().collect();
        assert_eq!(
            responses,
            ["200", "400", "401", "403", "404", "429", "503", "default"]
        );
    }
}
