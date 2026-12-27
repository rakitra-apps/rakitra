//! What the panel watches (ADR 0055): what a server and an app use now, and
//! what a build prints while it runs.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa::openapi::path::{HttpMethod, Operation, PathItemBuilder};
use utoipa::openapi::path::{Parameter, ParameterBuilder, ParameterIn};
use utoipa::openapi::schema::{ObjectBuilder, Type};
use utoipa::openapi::{PathItem, PathsBuilder, Required};

use super::workloads::read;
use super::{error, operation, signed_in, with_id};

/// `GET`: what a server has and uses now ([`ServerUsage`]).
pub const SERVER_USAGE_PATH: &str = "/v1/servers/{id}/usage";

/// `GET`: what the running instances of an app use now ([`AppUsageInfo`]).
pub const APP_USAGE_PATH: &str = "/v1/apps/{id}/usage";

/// `GET`: what the build of a deployment printed ([`BuildLogChunk`]), from
/// the byte `offset`.
pub const DEPLOYMENT_BUILD_LOG_PATH: &str = "/v1/deployments/{id}/build-log";

/// What a server has and uses now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ServerUsage {
    /// How many processors it has.
    pub cpus: u32,
    /// The load average over 1 minute, in thousandths.
    pub load_1m_milli: u32,
    /// The load average over 5 minutes, in thousandths.
    pub load_5m_milli: u32,
    /// The load average over 15 minutes, in thousandths.
    pub load_15m_milli: u32,
    /// Its memory, in bytes.
    pub memory_total_bytes: u64,
    /// The memory programs can still get, in bytes.
    pub memory_available_bytes: u64,
    /// The size of the file system apps are on, in bytes.
    pub disk_total_bytes: u64,
    /// The free space there, in bytes.
    pub disk_free_bytes: u64,
    /// How long it has been up, in seconds.
    pub uptime_secs: u64,
}

/// What the running instances of an app use now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AppUsageInfo {
    /// Whether it can be measured: not for Docker containers. Without it the
    /// numbers below are zero.
    pub measured: bool,
    /// How many instances are running.
    pub instances: u32,
    /// The memory they use, in bytes.
    pub memory_bytes: u64,
    /// The processor time they have used since they started, in
    /// microseconds. The difference of two readings over the time between
    /// them is the share of a processor.
    pub cpu_usec: u64,
    /// When this was read, in Unix milliseconds.
    pub sampled_at_unix_ms: i64,
}

/// A part of what a build printed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct BuildLogChunk {
    /// The output from the offset asked for. Empty when there is nothing
    /// more yet.
    pub text: String,
    /// The offset to ask for next.
    pub next: u64,
    /// Whether the deployment has ended: with an empty `text`, there is
    /// nothing more to read.
    pub finished: bool,
}

fn offset() -> Parameter {
    ParameterBuilder::new()
        .name("offset")
        .parameter_in(ParameterIn::Query)
        .required(Required::False)
        .description(Some("How many bytes of the log the caller has"))
        .schema(Some(
            ObjectBuilder::new()
                .schema_type(Type::Integer)
                .minimum(Some(0)),
        ))
        .build()
}

fn get(
    id: &str,
    description: &str,
    schema: &str,
    missing: &str,
    what: &str,
    query: Option<Parameter>,
) -> PathItem {
    let responses = read("Found", schema)
        .response("404", error(missing))
        .response("503", error("The server could not be asked"));
    let mut asked: Operation = with_id(signed_in(operation(id, description, responses)), what);
    if let Some(parameter) = query {
        asked.parameters.get_or_insert_default().push(parameter);
    }
    PathItemBuilder::new()
        .operation(HttpMethod::Get, asked)
        .build()
}

/// `paths`, with the paths of this module.
pub(super) fn add_paths(paths: PathsBuilder) -> PathsBuilder {
    let build_log = get(
        "build_log",
        "What the build of a deployment printed, from an offset. Ask again from \
         `next` while the deployment runs",
        "BuildLogChunk",
        "No such deployment",
        "The deployment's id",
        Some(offset()),
    );
    paths
        .path(
            SERVER_USAGE_PATH,
            get(
                "server_usage",
                "What a server has and uses now",
                "ServerUsage",
                "No such server",
                "The server's id",
                None,
            ),
        )
        .path(
            APP_USAGE_PATH,
            get(
                "app_usage",
                "What the running instances of an app use now",
                "AppUsageInfo",
                "No such app",
                "The app's id",
                None,
            ),
        )
        .path(DEPLOYMENT_BUILD_LOG_PATH, build_log)
}
