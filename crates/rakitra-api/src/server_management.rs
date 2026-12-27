//! Server management (ADR 0048, ADR 0050): the level of a server and what is
//! listed of its engines.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa::openapi::path::{
    HttpMethod, Operation, Parameter, ParameterBuilder, ParameterIn, PathItemBuilder,
};
use utoipa::openapi::response::{Responses, ResponsesBuilder};
use utoipa::openapi::schema::{ObjectBuilder, Type};
use utoipa::openapi::{PathsBuilder, Required};

use super::workloads::{CHANGE_FORBIDDEN, read};
use super::{NO_SESSION, error, json_response, operation, with_body};

/// `GET`: the level of a server ([`ManagementInfo`]). `PUT`: lower it
/// ([`ManagementRequest`]).
pub const SERVER_MANAGEMENT_PATH: &str = "/v1/servers/{id}/management";

/// `GET`: one page of a list of an engine ([`InventoryList`]).
pub const SERVER_INVENTORY_PATH: &str = "/v1/servers/{id}/inventory";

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
fn with_parameters(mut operation: Operation, query: &[(&str, bool, &str)]) -> Operation {
    let id = ("id", ParameterIn::Path, true, "The server's id");
    let query = query
        .iter()
        .map(|&(name, required, what)| (name, ParameterIn::Query, required, what));
    let parameters: Vec<Parameter> = std::iter::once(id)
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
    paths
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
