//! Server management (ADR 0048, ADR 0050): the level of a server, what is
//! listed of its engines, and its containers and pods.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa::openapi::path::{
    HttpMethod, Operation, Parameter, ParameterBuilder, ParameterIn, PathItemBuilder,
};
use utoipa::openapi::response::{ResponseBuilder, Responses, ResponsesBuilder};
use utoipa::openapi::schema::{ObjectBuilder, Type};
use utoipa::openapi::{PathsBuilder, Required};

use super::workloads::{CHANGE_FORBIDDEN, read};
use super::{NO_SESSION, error, json_response, operation, with_body};

/// `GET`: the level of a server ([`ManagementInfo`]). `PUT`: lower it
/// ([`ManagementRequest`]).
pub const SERVER_MANAGEMENT_PATH: &str = "/v1/servers/{id}/management";

/// `GET`: one page of a list of an engine ([`InventoryList`]).
pub const SERVER_INVENTORY_PATH: &str = "/v1/servers/{id}/inventory";

/// `GET`: the chosen fields of a container ([`ContainerInfo`]). `DELETE`:
/// remove it.
pub const SERVER_CONTAINER_PATH: &str = "/v1/servers/{id}/containers/{engine}/{name}";

/// `POST`: start, stop or restart a container ([`ContainerActionRequest`]).
pub const SERVER_CONTAINER_ACTIONS_PATH: &str =
    "/v1/servers/{id}/containers/{engine}/{name}/actions";

/// `GET`: what a container uses now ([`ContainerUsageInfo`]).
pub const SERVER_CONTAINER_USAGE_PATH: &str = "/v1/servers/{id}/containers/{engine}/{name}/usage";

/// `GET`: the last lines a container printed ([`ContainerLogs`]).
pub const SERVER_CONTAINER_LOGS_PATH: &str = "/v1/servers/{id}/containers/{engine}/{name}/logs";

/// `DELETE`: remove a pod of Podman.
pub const SERVER_POD_PATH: &str = "/v1/servers/{id}/pods/{name}";

/// `POST`: start, stop or restart a pod ([`ContainerActionRequest`]).
pub const SERVER_POD_ACTIONS_PATH: &str = "/v1/servers/{id}/pods/{name}/actions";

/// What to do with a container or a pod.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ContainerActionName {
    /// Start it.
    Start,
    /// Stop it.
    Stop,
    /// Stop and start it.
    Restart,
}

/// The body of an action.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ContainerActionRequest {
    /// The action.
    pub action: ContainerActionName,
}

/// The chosen fields of a container. It never holds the value of an
/// environment variable, a command line or a label.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ContainerInfo {
    /// Its ID.
    pub id: String,
    /// Its name.
    pub name: String,
    /// The image it runs.
    pub image: String,
    /// Its state, such as `running`.
    pub state: String,
    /// When it was made.
    pub created: String,
    /// Its restart policy.
    pub restart_policy: String,
    /// Its published ports.
    pub ports: Vec<String>,
    /// What it mounts.
    pub mounts: Vec<String>,
    /// The networks it is in.
    pub networks: Vec<String>,
    /// The names of its environment variables, never their values.
    pub env_names: Vec<String>,
    /// How it reaches the host; such a container starts only at `full`.
    pub host_access: Vec<String>,
    /// Whether Rakitra made it for an app, which makes it read only.
    pub rakitra: bool,
}

/// What a container uses now, as the engine writes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ContainerUsageInfo {
    /// Processor time.
    pub cpu: String,
    /// Memory used and allowed.
    pub memory: String,
    /// Memory used of what is allowed.
    pub memory_percent: String,
    /// Bytes received and sent.
    pub network: String,
    /// Bytes read and written.
    pub disk: String,
    /// How many processes it has.
    pub processes: String,
}

/// One line a container printed, in the form of an app's log entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ContainerLogEntry {
    /// When, in Unix microseconds.
    pub time_unix_us: u64,
    /// The message.
    pub message: String,
}

/// The answer of `GET .../logs` of a container.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ContainerLogs {
    /// The newest lines, oldest first.
    pub entries: Vec<ContainerLogEntry>,
}

/// How far a server may be managed. Each level holds the ones before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ManagementLevelName {
    /// Nothing is shown.
    Off,
    /// Resources are listed.
    View,
    /// Resources are created, changed and removed, within Rakitra's rules.
    Manage,
    /// Nothing is held back, for a limited time.
    Full,
}

/// The answer of `GET` and `PUT` on the level of a server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ManagementInfo {
    /// The level now.
    pub level: ManagementLevelName,
    /// When `full` ends, in Unix milliseconds.
    pub full_until_unix_ms: Option<i64>,
}

/// The body of `PUT /v1/servers/{id}/management`.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ManagementRequest {
    /// The new level. It may not be above the current one: only root on the
    /// server raises it, with `rakitra server-management`.
    pub level: ManagementLevelName,
}

/// The answer of `GET /v1/servers/{id}/inventory`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct InventoryList {
    /// The entries of this page.
    pub items: Vec<InventoryEntry>,
    /// The `offset` of the next page, when there is one.
    pub next: Option<u32>,
}

/// One entry of a list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum InventoryEntry {
    /// A container.
    Container {
        /// Its ID.
        id: String,
        /// Its name.
        name: String,
        /// The image it runs.
        image: String,
        /// Its state, such as `running`.
        state: String,
        /// The engine's words about it.
        status: String,
        /// Its published ports.
        ports: String,
        /// Whether Rakitra made it for an app, which makes it read only.
        rakitra: bool,
    },
    /// A pod.
    Pod {
        /// Its ID.
        id: String,
        /// Its name.
        name: String,
        /// Its state.
        status: String,
        /// How many containers it has.
        containers: u32,
    },
    /// An image, once for each of its names.
    Image {
        /// Its ID.
        id: String,
        /// Its name with tag, or `<none>`.
        name: String,
        /// Its size, as text.
        size: String,
    },
    /// A volume.
    Volume {
        /// Its name.
        name: String,
        /// Its driver.
        driver: String,
        /// Whether Rakitra made it for an app.
        rakitra: bool,
    },
    /// A network.
    Network {
        /// Its ID, when the engine gives one.
        id: String,
        /// Its name.
        name: String,
        /// Its driver.
        driver: String,
        /// Whether Rakitra made it for an app.
        rakitra: bool,
    },
    /// The disk one kind of resource uses.
    DiskUse {
        /// The kind, such as `Images`.
        kind: String,
        /// How many there are.
        total: u64,
        /// How many are in use.
        active: u64,
        /// Their size, as text.
        size: String,
        /// What pruning would free, as text.
        reclaimable: String,
    },
}

/// Why the server could not be asked.
const UNAVAILABLE: &str = "The server's helper could not be asked, or its worker is away";

/// The path parameter and the query parameters of an operation on a server.
fn with_parameters(operation: Operation, query: &[(&str, bool, &str)]) -> Operation {
    parameters(operation, &[], query)
}

/// The same, with more parameters of the path after the server's id.
fn parameters(
    mut operation: Operation,
    path: &[(&str, &str)],
    query: &[(&str, bool, &str)],
) -> Operation {
    let id = ("id", ParameterIn::Path, true, "The server's id");
    let path = path
        .iter()
        .map(|&(name, what)| (name, ParameterIn::Path, true, what));
    let query = query
        .iter()
        .map(|&(name, required, what)| (name, ParameterIn::Query, required, what));
    let parameters: Vec<Parameter> = std::iter::once(id)
        .chain(path)
        .chain(query)
        .map(|(name, place, required, what)| {
            ParameterBuilder::new()
                .name(name)
                .parameter_in(place)
                .required(if required {
                    Required::True
                } else {
                    Required::False
                })
                .description(Some(what))
                .schema(Some(ObjectBuilder::new().schema_type(Type::String)))
                .build()
        })
        .collect();
    operation.parameters = Some(parameters);
    operation
}

/// The errors every operation on a server's helper may give.
fn server_errors(responses: ResponsesBuilder, conflict: &str) -> ResponsesBuilder {
    responses
        .response("404", error("No server has this id"))
        .response("409", error(conflict))
        .response("503", error(UNAVAILABLE))
}

/// `paths`, with the paths of this module.
pub(super) fn add_paths(paths: PathsBuilder) -> PathsBuilder {
    let level = with_parameters(
        operation(
            "server_management",
            "How far the server may be managed",
            server_errors(
                read("The level", "ManagementInfo"),
                "The helper of the server is not installed",
            ),
        ),
        &[],
    );
    let lower = with_body(
        with_parameters(
            operation(
                "lower_server_management",
                "Lowers the level of the server. Raising it takes root on \
                 the server",
                server_errors(
                    Responses::builder()
                        .response("200", json_response("The level", "ManagementInfo"))
                        .response("401", error(NO_SESSION))
                        .response("403", error(CHANGE_FORBIDDEN)),
                    "The level asked for is above the current one",
                ),
            ),
            &[],
        ),
        "ManagementRequest",
    );
    let inventory = with_parameters(
        operation(
            "server_inventory",
            "One page of what an engine of the server holds, from the level \
             `view` up",
            server_errors(
                read("The entries", "InventoryList")
                    .response("400", error("The query is not what this endpoint takes")),
                "The level of the server is `off`, or the engine is not installed",
            ),
        ),
        &[
            ("source", true, "`docker`, `podman` (of root) or `app`"),
            ("app", false, "The app, with `source=app` only"),
            (
                "kind",
                true,
                "`containers`, `pods`, `images`, `volumes`, `networks` or `disk_use`",
            ),
            ("offset", false, "Where the page starts, from a `next`"),
        ],
    );
    add_container_paths(paths)
        .path(
            SERVER_MANAGEMENT_PATH,
            PathItemBuilder::new()
                .operation(HttpMethod::Get, level)
                .operation(HttpMethod::Put, lower)
                .build(),
        )
        .path(
            SERVER_INVENTORY_PATH,
            PathItemBuilder::new()
                .operation(HttpMethod::Get, inventory)
                .build(),
        )
}

/// The answer of an operation that changes a container or a pod.
fn changed(conflict: &str) -> ResponsesBuilder {
    server_errors(
        Responses::builder()
            .response("204", ResponseBuilder::new().description("Done"))
            .response("401", error(NO_SESSION))
            .response("403", error(CHANGE_FORBIDDEN)),
        conflict,
    )
}

/// The paths of the containers and pods of a server.
fn add_container_paths(paths: PathsBuilder) -> PathsBuilder {
    let engine = ("engine", "`docker` or `podman` (of root)");
    let name = ("name", "Its name or ID");
    let container = |operation| parameters(operation, &[engine, name], &[]);
    let pod = |operation| parameters(operation, &[name], &[]);
    let read_one = |id, summary, description, schema, conflict: &str| {
        container(operation(
            id,
            summary,
            server_errors(read(description, schema), conflict),
        ))
    };
    let closed = "The level of the server does not allow it, or the engine is \
                  not installed";
    let refused = "The level does not allow it, Rakitra made it for an app, \
                   it reaches the host, or it is still running";
    let action = |id, summary| {
        with_body(
            operation(id, summary, changed(refused)),
            "ContainerActionRequest",
        )
    };
    paths
        .path(
            SERVER_CONTAINER_PATH,
            PathItemBuilder::new()
                .operation(
                    HttpMethod::Get,
                    read_one(
                        "server_container",
                        "The chosen fields of a container, from `view` up",
                        "The container",
                        "ContainerInfo",
                        closed,
                    ),
                )
                .operation(
                    HttpMethod::Delete,
                    container(operation(
                        "remove_server_container",
                        "Removes a stopped container, from `manage` up. Needs \
                         sudo mode",
                        changed(refused),
                    )),
                )
                .build(),
        )
        .path(
            SERVER_CONTAINER_ACTIONS_PATH,
            PathItemBuilder::new()
                .operation(
                    HttpMethod::Post,
                    container(action(
                        "act_on_server_container",
                        "Starts, stops or restarts a container, from `manage` up",
                    )),
                )
                .build(),
        )
        .path(
            SERVER_CONTAINER_USAGE_PATH,
            PathItemBuilder::new()
                .operation(
                    HttpMethod::Get,
                    read_one(
                        "server_container_usage",
                        "What a container uses now, from `view` up",
                        "What it uses",
                        "ContainerUsageInfo",
                        closed,
                    ),
                )
                .build(),
        )
        .path(
            SERVER_CONTAINER_LOGS_PATH,
            PathItemBuilder::new()
                .operation(
                    HttpMethod::Get,
                    parameters(
                        operation(
                            "server_container_logs",
                            "The last lines a container printed, from `manage` up",
                            server_errors(
                                read("The lines", "ContainerLogs").response(
                                    "400",
                                    error("The query is not what this endpoint takes"),
                                ),
                                closed,
                            ),
                        ),
                        &[engine, name],
                        &[("lines", false, "How many, 1 to 500; 100 when absent")],
                    ),
                )
                .build(),
        )
        .path(
            SERVER_POD_PATH,
            PathItemBuilder::new()
                .operation(
                    HttpMethod::Delete,
                    pod(operation(
                        "remove_server_pod",
                        "Removes a stopped pod of Podman, from `manage` up. \
                         Needs sudo mode",
                        changed(refused),
                    )),
                )
                .build(),
        )
        .path(
            SERVER_POD_ACTIONS_PATH,
            PathItemBuilder::new()
                .operation(
                    HttpMethod::Post,
                    pod(action(
                        "act_on_server_pod",
                        "Starts, stops or restarts a pod of Podman, from \
                         `manage` up",
                    )),
                )
                .build(),
        )
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn the_request_takes_only_a_known_level() {
        let request: ManagementRequest = serde_json::from_str(r#"{"level": "view"}"#).unwrap();
        assert_eq!(request.level, ManagementLevelName::View);
        for bad in [
            "{}",
            r#"{"level": "View"}"#,
            r#"{"level": "root"}"#,
            r#"{"level": "off", "x": 1}"#,
        ] {
            assert!(
                serde_json::from_str::<ManagementRequest>(bad).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn an_entry_names_its_type() {
        let entry = InventoryEntry::Volume {
            name: "data".to_owned(),
            driver: "local".to_owned(),
            rakitra: false,
        };
        assert_eq!(
            serde_json::to_value(entry).unwrap(),
            json!({"type": "volume", "name": "data", "driver": "local", "rakitra": false})
        );
    }
}
