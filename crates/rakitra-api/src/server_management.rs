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
use super::{NO_SESSION, Secret, error, json_response, signed_in, with_body};

/// An operation of this module. All of them need a session, so none can be
/// documented without saying so.
fn operation(id: &str, summary: &str, responses: ResponsesBuilder) -> Operation {
    signed_in(super::operation(id, summary, responses))
}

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

/// `GET`: a terminal inside a container, over a WebSocket. Binary messages
/// are what is typed and printed; a text message `{"rows":24,"cols":80}`
/// says the window changed.
pub const SERVER_CONTAINER_TERMINAL_PATH: &str =
    "/v1/servers/{id}/containers/{engine}/{name}/terminal";

/// `DELETE`: remove a pod of Podman.
pub const SERVER_POD_PATH: &str = "/v1/servers/{id}/pods/{name}";

/// `POST`: start, stop or restart a pod ([`ContainerActionRequest`]).
pub const SERVER_POD_ACTIONS_PATH: &str = "/v1/servers/{id}/pods/{name}/actions";

/// `POST`: create a container and start it ([`NewServerContainer`]).
pub const SERVER_CONTAINERS_PATH: &str = "/v1/servers/{id}/containers";

/// `POST`: create the services of a Compose file ([`NewServerStack`]).
pub const SERVER_STACKS_PATH: &str = "/v1/servers/{id}/stacks";

/// `GET`: one page of the native services of a server ([`ServiceList`]).
pub const SERVER_SERVICES_PATH: &str = "/v1/servers/{id}/services";

/// `POST`: act on a native service ([`ServiceActionRequest`]).
pub const SERVER_SERVICE_ACTIONS_PATH: &str = "/v1/servers/{id}/services/{name}/actions";

/// `GET`: the last lines of a native service ([`ContainerLogs`]).
pub const SERVER_SERVICE_LOGS_PATH: &str = "/v1/servers/{id}/services/{name}/logs";

/// `POST`: create a pod of Podman ([`NewServerPod`]).
pub const SERVER_PODS_PATH: &str = "/v1/servers/{id}/pods";

/// `POST`: pull an image from its registry ([`ServerImageRequest`]).
pub const SERVER_IMAGE_PULL_PATH: &str = "/v1/servers/{id}/images/{engine}/pull";

/// `POST`: give an image another name ([`ServerImageTagRequest`]).
pub const SERVER_IMAGE_TAG_PATH: &str = "/v1/servers/{id}/images/{engine}/tag";

/// `POST`: push an image to its registry ([`ServerImageRequest`]).
pub const SERVER_IMAGE_PUSH_PATH: &str = "/v1/servers/{id}/images/{engine}/push";

/// `POST`: remove an image ([`ServerImageRequest`]).
pub const SERVER_IMAGE_REMOVE_PATH: &str = "/v1/servers/{id}/images/{engine}/remove";

/// `POST`: remove the images that have no name and no container.
pub const SERVER_IMAGE_PRUNE_PATH: &str = "/v1/servers/{id}/images/{engine}/prune";

/// `POST`: build an image from a Git or archive URL
/// ([`ServerImageBuildRequest`]).
pub const SERVER_IMAGE_BUILD_PATH: &str = "/v1/servers/{id}/images/{engine}/build";

/// `GET`: the registries the server is logged in to ([`ServerRegistries`]).
pub const SERVER_REGISTRIES_PATH: &str = "/v1/servers/{id}/registries";

/// `PUT`: log in to a registry ([`RegistryLoginRequest`]). `DELETE`: log out.
pub const SERVER_REGISTRY_PATH: &str = "/v1/servers/{id}/registries/{host}";

/// `POST`: create a volume ([`ServerVolumeRequest`]).
pub const SERVER_VOLUME_CREATE_PATH: &str = "/v1/servers/{id}/volumes/{engine}/create";

/// `POST`: remove a volume ([`ServerVolumeRequest`]).
pub const SERVER_VOLUME_REMOVE_PATH: &str = "/v1/servers/{id}/volumes/{engine}/remove";

/// `POST`: remove the volumes that have no name and no container.
pub const SERVER_VOLUME_PRUNE_PATH: &str = "/v1/servers/{id}/volumes/{engine}/prune";

/// `POST`: create a network ([`ServerNetworkRequest`]).
pub const SERVER_NETWORK_CREATE_PATH: &str = "/v1/servers/{id}/networks/{engine}/create";

/// `POST`: remove a network ([`ServerNetworkRemoveRequest`]).
pub const SERVER_NETWORK_REMOVE_PATH: &str = "/v1/servers/{id}/networks/{engine}/remove";

/// `POST`: remove the networks no container uses.
pub const SERVER_NETWORK_PRUNE_PATH: &str = "/v1/servers/{id}/networks/{engine}/prune";

/// The volume to create or remove.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ServerVolumeRequest {
    /// Its name.
    pub name: String,
}

/// The network to create.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ServerNetworkRequest {
    /// Its name.
    pub name: String,
    /// Its containers cannot reach anything outside the server.
    #[serde(default)]
    pub internal: bool,
}

/// The network to remove.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ServerNetworkRemoveRequest {
    /// Its name.
    pub name: String,
}

/// The image an operation is about.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ServerImageRequest {
    /// A full reference such as `docker.io/library/nginx:1.27`. Removing
    /// also takes an ID.
    pub image: String,
}

/// The body of a tag.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ServerImageTagRequest {
    /// The image there is, a full reference or an ID.
    pub source: String,
    /// The new full reference.
    pub target: String,
}

/// The body of a build.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ServerImageBuildRequest {
    /// The `https` URL of a Git repository or of an archive, which the engine
    /// fetches itself.
    pub url: String,
    /// The branch or tag of a Git repository whose URL ends in `.git`.
    #[serde(default)]
    pub branch: Option<String>,
    /// The full reference of the image that is made.
    pub tag: String,
}

/// The body of a registry login.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RegistryLoginRequest {
    /// The user name, without `:`.
    pub username: String,
    /// The password or token. It is kept on the server, readable by root
    /// only, and never answered back.
    pub password: Secret,
}

/// The registries a server is logged in to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ServerRegistries {
    /// Their hosts.
    pub registries: Vec<String>,
}

/// One environment variable of a new container.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewContainerEnv {
    /// Its name.
    pub name: String,
    /// Its value, which may be a secret.
    pub value: Secret,
}

/// A port of the server that leads into a new container or pod.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewContainerPort {
    /// The address it listens on; `127.0.0.1` when absent. Any other takes
    /// the `full` level.
    #[serde(default)]
    pub address: Option<String>,
    /// The port of the server.
    pub host: u16,
    /// The port in the container.
    pub container: u16,
    /// `tcp` (the default) or `udp`.
    #[serde(default)]
    pub protocol: Option<String>,
}

/// Something mounted into a new container.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewContainerVolume {
    /// A volume's name, or an absolute path of the server, which takes the
    /// `full` level.
    pub source: String,
    /// The absolute path in the container.
    pub target: String,
    /// Whether the container may only read it.
    #[serde(default)]
    pub read_only: bool,
}

/// The body of `POST /v1/servers/{id}/containers`.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewServerContainer {
    /// `docker` or `podman`.
    pub engine: String,
    /// Its name.
    pub name: String,
    /// The image with its registry, such as `docker.io/library/nginx:1.27`.
    pub image: String,
    /// The arguments after the image. A secret goes in `env`.
    #[serde(default)]
    pub args: Vec<String>,
    /// Its environment variables.
    #[serde(default)]
    pub env: Vec<NewContainerEnv>,
    /// Its published ports.
    #[serde(default)]
    pub ports: Vec<NewContainerPort>,
    /// What it mounts.
    #[serde(default)]
    pub volumes: Vec<NewContainerVolume>,
    /// Names of Rakitra's secrets of this server, each a read only file
    /// `/run/secrets/<name>`.
    #[serde(default)]
    pub secrets: Vec<String>,
    /// Names of Rakitra's configs of this server, each a read only file
    /// `/run/configs/<name>`.
    #[serde(default)]
    pub configs: Vec<String>,
    /// The network it joins.
    #[serde(default)]
    pub network: Option<String>,
    /// The pod of Podman it is part of.
    #[serde(default)]
    pub pod: Option<String>,
    /// `no` (the default), `on_failure`, `unless_stopped` or `always`.
    #[serde(default)]
    pub restart: Option<String>,
    /// The most memory it may use, in MiB.
    #[serde(default)]
    pub memory_mib: Option<u32>,
    /// Every right of the host. Takes the `full` level.
    #[serde(default)]
    pub privileged: bool,
    /// Added capabilities, such as `NET_ADMIN`. Take the `full` level.
    #[serde(default)]
    pub capabilities: Vec<String>,
    /// The network of the server. Takes the `full` level.
    #[serde(default)]
    pub host_network: bool,
}

/// What is done to a native service.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ServiceActionName {
    /// Start it now.
    Start,
    /// Stop it now.
    Stop,
    /// Stop and start it.
    Restart,
    /// Start it at boot.
    Enable,
    /// Do not start it at boot.
    Disable,
}

/// The body that acts on a native service.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ServiceActionRequest {
    /// The action.
    pub action: ServiceActionName,
}

/// One native service of a server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ServiceEntry {
    /// Its name, without `.service`.
    pub name: String,
    /// Its state, such as `active`, `inactive` or `failed`.
    pub state: String,
    /// Whether it starts at boot, as the init system words it.
    pub boot: String,
    /// Whether Rakitra refuses some or all changes to it.
    pub protected: bool,
}

/// A page of the native services of a server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ServiceList {
    /// The services of this page, by name.
    pub services: Vec<ServiceEntry>,
    /// The `offset` of the next page, when there is one.
    pub next: Option<u32>,
}

/// The services of a Compose file, to create on a server (ADR 0050).
#[derive(Debug, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewServerStack {
    /// `docker` or `podman`.
    pub engine: String,
    /// The stack's name: of its network, and the start of the names of its
    /// containers and volumes.
    pub name: String,
    /// The Compose file, at most 64 KiB.
    pub compose: Secret,
}

/// What a stack was made of.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct CreatedStack {
    /// The network its containers share.
    pub network: String,
    /// The containers, in the order they started.
    pub containers: Vec<String>,
}

/// The body of `POST /v1/servers/{id}/pods`.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewServerPod {
    /// Its name.
    pub name: String,
    /// The published ports of its containers.
    #[serde(default)]
    pub ports: Vec<NewContainerPort>,
    /// The network it joins.
    #[serde(default)]
    pub network: Option<String>,
}

/// A container or pod that was made.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreatedResource {
    /// The ID the engine gave it.
    pub id: String,
}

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

/// `GET`: the names of Rakitra's secrets of a server ([`ServerItemList`]).
pub const SERVER_SECRETS_PATH: &str = "/v1/servers/{id}/secrets";

/// `PUT`: set a secret ([`ServerItemValueRequest`]). `DELETE`: remove it.
/// There is no way to read one.
pub const SERVER_SECRET_PATH: &str = "/v1/servers/{id}/secrets/{name}";

/// `GET`: the names of Rakitra's configs of a server ([`ServerItemList`]).
pub const SERVER_CONFIGS_PATH: &str = "/v1/servers/{id}/configs";

/// `GET`: a config ([`ServerConfigValue`]). `PUT`: set it
/// ([`ServerItemValueRequest`]). `DELETE`: remove it.
pub const SERVER_CONFIG_PATH: &str = "/v1/servers/{id}/configs/{name}";

/// A secret or config, without its value.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct ServerItemSummary {
    /// Its name.
    pub name: String,
    /// When it was last set, in Unix milliseconds.
    pub updated_at_unix_ms: i64,
}

/// The secrets or the configs of a server.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct ServerItemList {
    /// By name.
    pub items: Vec<ServerItemSummary>,
}

/// The body that sets a secret or a config.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ServerItemValueRequest {
    /// Text of 1 to 32768 bytes.
    pub value: Secret,
}

/// A config with its value.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct ServerConfigValue {
    /// Its name.
    pub name: String,
    /// Its value.
    pub value: String,
}

/// The paths of the secrets and configs of a server.
fn add_item_paths(mut paths: PathsBuilder) -> PathsBuilder {
    let name = (
        "name",
        "1 to 63 lowercase letters, digits, `.`, `-` and `_`",
    );
    let set = |id, summary| {
        let responses = changed("The server has 128 of them already")
            .response("400", error("The value is empty or over 32768 bytes"));
        with_body(
            parameters(operation(id, summary, responses), &[name], &[]),
            "ServerItemValueRequest",
        )
    };
    let remove = |id, summary| {
        let responses = Responses::builder()
            .response("204", ResponseBuilder::new().description("Removed"))
            .response("401", error(NO_SESSION))
            .response("403", error(CHANGE_FORBIDDEN))
            .response(
                "404",
                error("No server has this id, or it has no such name"),
            )
            .response("503", error(UNAVAILABLE));
        parameters(operation(id, summary, responses), &[name], &[])
    };
    let list = |id, summary| {
        with_parameters(
            operation(
                id,
                summary,
                read("Their names", "ServerItemList")
                    .response("404", error("No server has this id"))
                    .response("503", error(UNAVAILABLE)),
            ),
            &[],
        )
    };
    let get = parameters(
        operation(
            "server_config",
            "A config with its value",
            read("The config", "ServerConfigValue")
                .response(
                    "404",
                    error("No server has this id, or it has no such config"),
                )
                .response("503", error(UNAVAILABLE)),
        ),
        &[name],
        &[],
    );
    paths = paths
        .path(
            SERVER_SECRETS_PATH,
            PathItemBuilder::new()
                .operation(
                    HttpMethod::Get,
                    list("server_secrets", "The names of the secrets of a server"),
                )
                .build(),
        )
        .path(
            SERVER_SECRET_PATH,
            PathItemBuilder::new()
                .operation(
                    HttpMethod::Put,
                    set("set_server_secret", "Sets a secret. Needs sudo mode"),
                )
                .operation(
                    HttpMethod::Delete,
                    remove("remove_server_secret", "Removes a secret. Needs sudo mode"),
                )
                .build(),
        );
    paths
        .path(
            SERVER_CONFIGS_PATH,
            PathItemBuilder::new()
                .operation(
                    HttpMethod::Get,
                    list("server_configs", "The names of the configs of a server"),
                )
                .build(),
        )
        .path(
            SERVER_CONFIG_PATH,
            PathItemBuilder::new()
                .operation(HttpMethod::Get, get)
                .operation(
                    HttpMethod::Put,
                    set("set_server_config", "Sets a config. Needs sudo mode"),
                )
                .operation(
                    HttpMethod::Delete,
                    remove("remove_server_config", "Removes a config. Needs sudo mode"),
                )
                .build(),
        )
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
    let paths = add_create_paths(add_container_paths(add_terminal_path(paths)));
    let paths = add_service_paths(add_pod_paths(paths));
    let paths = add_registry_paths(add_image_paths(paths));
    add_item_paths(add_resource_paths(paths))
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

/// The paths of the images of a server.
fn add_image_paths(mut paths: PathsBuilder) -> PathsBuilder {
    let engine = ("engine", "`docker` or `podman` (of root)");
    let done = |id, summary, conflict: &str| {
        operation(
            id,
            summary,
            changed(conflict).response("400", error("The body is not what this endpoint takes")),
        )
    };
    let refused = "The level does not allow it, Rakitra made the image for an \
                   app, a container uses it, or the engine refused";
    let images = [
        (
            SERVER_IMAGE_PULL_PATH,
            "pull_server_image",
            "Pulls an image from its registry, from `manage` up",
            Some("ServerImageRequest"),
        ),
        (
            SERVER_IMAGE_TAG_PATH,
            "tag_server_image",
            "Gives an image another name, from `manage` up",
            Some("ServerImageTagRequest"),
        ),
        (
            SERVER_IMAGE_PUSH_PATH,
            "push_server_image",
            "Pushes an image to its registry, from `manage` up. Needs sudo mode",
            Some("ServerImageRequest"),
        ),
        (
            SERVER_IMAGE_REMOVE_PATH,
            "remove_server_image",
            "Removes an image, from `manage` up. Needs sudo mode",
            Some("ServerImageRequest"),
        ),
        (
            SERVER_IMAGE_PRUNE_PATH,
            "prune_server_images",
            "Removes the images without a name or a container, from `manage` \
             up. Needs sudo mode",
            None,
        ),
        (
            SERVER_IMAGE_BUILD_PATH,
            "build_server_image",
            "Builds an image from a Git or archive URL, from `manage` up. \
             Needs sudo mode",
            Some("ServerImageBuildRequest"),
        ),
    ];
    for (path, id, summary, schema) in images {
        let operation = parameters(done(id, summary, refused), &[engine], &[]);
        let operation = match schema {
            Some(schema) => with_body(operation, schema),
            None => operation,
        };
        paths = paths.path(
            path,
            PathItemBuilder::new()
                .operation(HttpMethod::Post, operation)
                .build(),
        );
    }
    paths
}

/// The paths of the registries of a server.
fn add_registry_paths(paths: PathsBuilder) -> PathsBuilder {
    let closed = "The level of the server does not allow it";
    let done = |id, summary, conflict: &str| {
        operation(
            id,
            summary,
            changed(conflict).response("400", error("The body is not what this endpoint takes")),
        )
    };
    let registries = with_parameters(
        operation(
            "server_registries",
            "The registries the server is logged in to, from `view` up",
            server_errors(read("Their hosts", "ServerRegistries"), closed),
        ),
        &[],
    );
    let host = ("host", "The registry, such as `docker.io`");
    let login = with_body(
        parameters(
            done(
                "log_in_server_registry",
                "Keeps the login of a registry for pulls and pushes, from \
                 `manage` up. Needs sudo mode",
                closed,
            ),
            &[host],
            &[],
        ),
        "RegistryLoginRequest",
    );
    let logout = parameters(
        operation(
            "log_out_server_registry",
            "Forgets the login of a registry, from `manage` up. Needs sudo mode",
            changed(closed),
        ),
        &[host],
        &[],
    );
    paths
        .path(
            SERVER_REGISTRIES_PATH,
            PathItemBuilder::new()
                .operation(HttpMethod::Get, registries)
                .build(),
        )
        .path(
            SERVER_REGISTRY_PATH,
            PathItemBuilder::new()
                .operation(HttpMethod::Put, login)
                .operation(HttpMethod::Delete, logout)
                .build(),
        )
}

/// The paths of the volumes and networks of a server.
fn add_resource_paths(mut paths: PathsBuilder) -> PathsBuilder {
    let engine = ("engine", "`docker` or `podman` (of root)");
    let refused = "The level does not allow it, Rakitra or the engine keeps \
                   the name, it is taken, or a container uses it";
    let resources = [
        (
            SERVER_VOLUME_CREATE_PATH,
            "create_server_volume",
            "Creates a volume of the local driver",
            Some("ServerVolumeRequest"),
        ),
        (
            SERVER_VOLUME_REMOVE_PATH,
            "remove_server_volume",
            "Removes a volume and its data",
            Some("ServerVolumeRequest"),
        ),
        (
            SERVER_VOLUME_PRUNE_PATH,
            "prune_server_volumes",
            "Removes the volumes without a name or a container",
            None,
        ),
        (
            SERVER_NETWORK_CREATE_PATH,
            "create_server_network",
            "Creates a bridge network",
            Some("ServerNetworkRequest"),
        ),
        (
            SERVER_NETWORK_REMOVE_PATH,
            "remove_server_network",
            "Removes a network",
            Some("ServerNetworkRemoveRequest"),
        ),
        (
            SERVER_NETWORK_PRUNE_PATH,
            "prune_server_networks",
            "Removes the networks no container uses",
            None,
        ),
    ];
    for (path, id, summary, schema) in resources {
        let summary = format!("{summary}, from `manage` up. Needs sudo mode");
        let responses =
            changed(refused).response("400", error("The body is not what this endpoint takes"));
        let operation = parameters(operation(id, &summary, responses), &[engine], &[]);
        let operation = match schema {
            Some(schema) => with_body(operation, schema),
            None => operation,
        };
        paths = paths.path(
            path,
            PathItemBuilder::new()
                .operation(HttpMethod::Post, operation)
                .build(),
        );
    }
    paths
}

/// The paths that create containers, stacks and pods.
fn add_create_paths(paths: PathsBuilder) -> PathsBuilder {
    let create = |id, summary, schema| {
        with_body(
            parameters(
                operation(
                    id,
                    summary,
                    server_errors(
                        Responses::builder()
                            .response("201", json_response("Made", "CreatedResource"))
                            .response("400", error("The spec is not one that can be made"))
                            .response("401", error(NO_SESSION))
                            .response("403", error(CHANGE_FORBIDDEN)),
                        "The level does not allow it, the name is taken or kept \
                         by Rakitra, or it reaches the host",
                    ),
                ),
                &[],
                &[],
            ),
            schema,
        )
    };
    paths
        .path(
            SERVER_CONTAINERS_PATH,
            PathItemBuilder::new()
                .operation(
                    HttpMethod::Post,
                    create(
                        "create_server_container",
                        "Creates a container and starts it, from `manage` up. \
                         Needs sudo mode",
                        "NewServerContainer",
                    ),
                )
                .build(),
        )
        .path(
            SERVER_STACKS_PATH,
            PathItemBuilder::new()
                .operation(
                    HttpMethod::Post,
                    with_body(
                        parameters(
                            operation(
                                "create_server_stack",
                                "Creates the services of a Compose file, from \
                                 `manage` up. Needs sudo mode",
                                server_errors(
                                    Responses::builder()
                                        .response("201", json_response("Made", "CreatedStack"))
                                        .response(
                                            "400",
                                            error("The file says something not accepted"),
                                        )
                                        .response("401", error(NO_SESSION))
                                        .response("403", error(CHANGE_FORBIDDEN)),
                                    "The level does not allow it, a name is taken \
                                     or kept by Rakitra, or it reaches the host",
                                ),
                            ),
                            &[],
                            &[],
                        ),
                        "NewServerStack",
                    ),
                )
                .build(),
        )
        .path(
            SERVER_PODS_PATH,
            PathItemBuilder::new()
                .operation(
                    HttpMethod::Post,
                    create(
                        "create_server_pod",
                        "Creates a pod of Podman, from `manage` up. Needs sudo \
                         mode",
                        "NewServerPod",
                    ),
                )
                .build(),
        )
}

/// The paths of one container.
fn add_container_paths(paths: PathsBuilder) -> PathsBuilder {
    let engine = ("engine", "`docker` or `podman` (of root)");
    let name = ("name", "Its name or ID");
    let container = |operation| parameters(operation, &[engine, name], &[]);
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
}

/// The path of the terminal of a container.
fn add_terminal_path(paths: PathsBuilder) -> PathsBuilder {
    let engine = ("engine", "`docker` or `podman` (of root)");
    let name = ("name", "Its name or ID");
    let closed = "The level of the server does not allow it, or the engine is \
                  not installed";
    paths.path(
        SERVER_CONTAINER_TERMINAL_PATH,
        PathItemBuilder::new()
            .operation(
                HttpMethod::Get,
                parameters(
                    operation(
                        "server_container_terminal",
                        "Opens a terminal inside a running container over a \
                             WebSocket, from `manage` up. Needs sudo mode",
                        server_errors(
                            ResponsesBuilder::new()
                                .response(
                                    "101",
                                    ResponseBuilder::new()
                                        .description("Switched to the WebSocket")
                                        .build(),
                                )
                                .response(
                                    "400",
                                    error("Not a WebSocket, or a query it does not take"),
                                )
                                .response("401", error(NO_SESSION))
                                .response("403", error(CHANGE_FORBIDDEN)),
                            closed,
                        ),
                    ),
                    &[engine, name],
                    &[
                        ("rows", false, "Lines of the window, 1 to 1000"),
                        ("cols", false, "Columns of the window, 1 to 1000"),
                    ],
                ),
            )
            .build(),
    )
}

/// The paths of one pod.
fn add_pod_paths(paths: PathsBuilder) -> PathsBuilder {
    let name = ("name", "Its name or ID");
    let pod = |operation| parameters(operation, &[name], &[]);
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

/// The paths of the native services of a server.
fn add_service_paths(paths: PathsBuilder) -> PathsBuilder {
    let name = ("name", "Its name or ID");
    let closed = "The level of the server does not allow it, or the engine is \
                  not installed";
    paths
        .path(
            SERVER_SERVICES_PATH,
            PathItemBuilder::new()
                .operation(
                    HttpMethod::Get,
                    parameters(
                        operation(
                            "server_services",
                            "The native services of a server, at `full`",
                            server_errors(
                                read("A page of them", "ServiceList").response(
                                    "400",
                                    error("The query is not what this endpoint takes"),
                                ),
                                closed,
                            ),
                        ),
                        &[],
                        &[("offset", false, "The `next` of the page before")],
                    ),
                )
                .build(),
        )
        .path(
            SERVER_SERVICE_ACTIONS_PATH,
            PathItemBuilder::new()
                .operation(
                    HttpMethod::Post,
                    with_body(
                        parameters(
                            operation(
                                "act_on_server_service",
                                "Starts, stops, restarts, enables or disables a \
                                 native service, at `full`. Needs sudo mode",
                                server_errors(
                                    Responses::builder()
                                        .response(
                                            "204",
                                            ResponseBuilder::new().description("Done").build(),
                                        )
                                        .response("401", error(NO_SESSION))
                                        .response("403", error(CHANGE_FORBIDDEN)),
                                    "The level is not `full`, or the service is \
                                     protected",
                                ),
                            ),
                            &[name],
                            &[],
                        ),
                        "ServiceActionRequest",
                    ),
                )
                .build(),
        )
        .path(
            SERVER_SERVICE_LOGS_PATH,
            PathItemBuilder::new()
                .operation(
                    HttpMethod::Get,
                    parameters(
                        operation(
                            "server_service_logs",
                            "The last journal lines of a native service, at `full`",
                            server_errors(
                                read("The lines", "ContainerLogs").response(
                                    "400",
                                    error("The query is not what this endpoint takes"),
                                ),
                                closed,
                            ),
                        ),
                        &[name],
                        &[("lines", false, "How many, 1 to 500; 100 when absent")],
                    ),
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
