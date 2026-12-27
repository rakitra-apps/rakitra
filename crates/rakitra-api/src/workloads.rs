//! Projects, environments, apps and servers (step 2.5d): their types and
//! their paths in the document.
//!
//! Names follow the rules of `rakitra_core`: lowercase letters, digits and
//! single hyphens, starting with a letter and not ending with a hyphen, at
//! most 29 characters for an app and 63 for the rest.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa::openapi::path::{HttpMethod, Operation, PathItem, PathItemBuilder};
use utoipa::openapi::schema::{ObjectBuilder, Type};
use utoipa::openapi::{PathsBuilder, ResponseBuilder, Responses, ResponsesBuilder};

use super::audit::query;
use super::{NO_SESSION, SUDO, error, json_response, ok, operation, signed_in, with_body, with_id};

/// `GET`: every project ([`Projects`]); `POST`: create one
/// ([`NewProjectRequest`]).
pub const PROJECTS_PATH: &str = "/v1/projects";

/// `GET`: one project ([`ProjectInfo`]); `DELETE`: delete it, once it has
/// no environment left. Deleting needs sudo mode.
pub const PROJECT_PATH: &str = "/v1/projects/{id}";

/// `GET`: a project's environments ([`Environments`]); `POST`: create one
/// ([`NewEnvironmentRequest`]).
pub const PROJECT_ENVIRONMENTS_PATH: &str = "/v1/projects/{id}/environments";

/// `GET`: one environment ([`EnvironmentInfo`]); `DELETE`: delete it, once
/// it has no app left.
pub const ENVIRONMENT_PATH: &str = "/v1/environments/{id}";

/// `GET`: an environment's apps ([`Apps`]); `POST`: create one
/// ([`NewAppRequest`]).
pub const ENVIRONMENT_APPS_PATH: &str = "/v1/environments/{id}/apps";

/// `GET`: every app with the project and environment it lives in
/// ([`AppListings`]); `?name=<app>` keeps only that app.
pub const APPS_PATH: &str = "/v1/apps";

/// `PUT`: replace what relaxes a container app's defaults
/// ([`ContainerOptionsRequest`], answered with [`AppInfo`]). Needs sudo mode.
pub const APP_CONTAINER_PATH: &str = "/v1/apps/{id}/container";

/// `GET`: one app ([`AppInfo`]); `DELETE`: delete it, once it has no domain
/// and no env var left.
pub const APP_PATH: &str = "/v1/apps/{id}";

/// `GET`: every server ([`Servers`]).
pub const SERVERS_PATH: &str = "/v1/servers";

/// A project: a group of environments.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ProjectInfo {
    /// Its id.
    pub id: String,
    /// Its name, unique in the installation.
    pub name: String,
    /// When it was created, in Unix milliseconds.
    pub created_at_unix_ms: i64,
}

/// The answer of `GET /v1/projects`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Projects {
    /// Every project, by name.
    pub projects: Vec<ProjectInfo>,
}

/// The body of `POST /v1/projects`.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewProjectRequest {
    /// Its name: at most 63 characters.
    pub name: String,
}

/// An environment of a project, such as `production`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct EnvironmentInfo {
    /// Its id.
    pub id: String,
    /// The project it belongs to.
    pub project_id: String,
    /// Its name, unique in its project.
    pub name: String,
    /// When it was created, in Unix milliseconds.
    pub created_at_unix_ms: i64,
}

/// The answer of `GET /v1/projects/{id}/environments`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Environments {
    /// Every environment of the project, by name.
    pub environments: Vec<EnvironmentInfo>,
}

/// The body of `POST /v1/projects/{id}/environments`.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewEnvironmentRequest {
    /// Its name: at most 63 characters.
    pub name: String,
}

/// An app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AppInfo {
    /// Its id.
    pub id: String,
    /// The environment it belongs to.
    pub environment_id: String,
    /// The server it runs on.
    pub server_id: String,
    /// Its name, unique in the installation: it names the app's Linux user
    /// `rk-<name>`.
    pub name: String,
    /// Its memory limit, such as `512M`; `null` for no limit of its own.
    #[schema(required = true)]
    pub memory: Option<String>,
    /// Its CPU limit in percent of one core, such as `50%`; `null` for no
    /// limit of its own.
    #[schema(required = true)]
    pub cpu: Option<String>,
    /// What runs it: `native`, `podman` or `docker`.
    #[serde(default = "native_runtime")]
    #[schema(required = true)]
    pub runtime: String,
    /// Its image and port, when it runs in a container; left out for a
    /// native app.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container: Option<AppContainer>,
    /// When it was created, in Unix milliseconds.
    pub created_at_unix_ms: i64,
}

/// The runtime of an app from a server that names none: it has only native
/// apps.
fn native_runtime() -> String {
    "native".to_owned()
}

/// What a container app runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AppContainer {
    /// Its image, with the registry it comes from. Left out for an app
    /// whose image is built from its source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    /// Whether it runs the services of the Compose file of its source.
    #[serde(default)]
    pub compose: bool,
    /// The port the app listens on inside the container.
    pub port: u16,
    /// Whether its root filesystem may be written to.
    #[serde(default)]
    pub writable_root: bool,
    /// The capabilities it gets on top of none, sorted.
    #[serde(default)]
    pub capabilities: Vec<String>,
}

/// The body of `PUT /v1/apps/{id}/container`: everything that relaxes the
/// defaults of a container app. What is left out goes back to the default.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ContainerOptionsRequest {
    /// Whether its root filesystem may be written to.
    #[serde(default)]
    pub writable_root: bool,
    /// The capabilities it gets: `CHOWN`, `NET_BIND_SERVICE`, `SETGID` and
    /// `SETUID`.
    #[serde(default)]
    pub capabilities: Vec<String>,
}

/// The answer of `GET /v1/environments/{id}/apps`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Apps {
    /// Every app of the environment, by name.
    pub apps: Vec<AppInfo>,
}

/// An app and where it lives, as `GET /v1/apps` lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AppListing {
    /// Its id.
    pub id: String,
    /// Its name, unique in the installation.
    pub name: String,
    /// Its project's id.
    pub project_id: String,
    /// Its project's name.
    pub project_name: String,
    /// Its environment's id.
    pub environment_id: String,
    /// Its environment's name.
    pub environment_name: String,
    /// What runs it: `native`, `podman` or `docker`.
    #[serde(default = "native_runtime")]
    #[schema(required = true)]
    pub runtime: String,
}

/// The answer of `GET /v1/apps`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AppListings {
    /// Every app, by name; only the one asked for with `?name=`, or none
    /// when there is no such app.
    pub apps: Vec<AppListing>,
}

/// The body of `POST /v1/environments/{id}/apps`.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewAppRequest {
    /// Its name: at most 29 characters, unique in the installation.
    pub name: String,
    /// The server to run it on; the main server when left out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_id: Option<String>,
    /// Its memory limit: a whole number followed by `K`, `M` or `G`, from
    /// `16M` to `1024G`. No limit of its own when left out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<String>,
    /// Its CPU limit: a whole number of percent of one core, from `1%` to
    /// `10000%`. No limit of its own when left out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu: Option<String>,
    /// Runs it in a rootless Podman container instead of as a native
    /// program. It cannot be changed later. Such an app is deployed from
    /// its image, or from the image built from its source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container: Option<NewContainer>,
}

/// The container of a new app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewContainer {
    /// The image, with the registry it comes from, such as
    /// `docker.io/library/nginx:1.27`: at most 255 characters. Without
    /// one, the image is built from the app's upload or Git source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    /// Runs the services of the Compose file of the app's upload or Git
    /// source in one pod. It takes no `image`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub compose: bool,
    /// The port the app listens on inside the container, from 1 to 65535.
    #[schema(minimum = 1)]
    pub port: u16,
    /// What runs the container: `podman`, the default, or `docker`, for a
    /// server where Docker is already installed. Docker takes no `compose`.
    /// It cannot be changed later.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine: Option<String>,
}

/// A server apps can run on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ServerInfo {
    /// Its id.
    pub id: String,
    /// Its name, unique in the installation.
    pub name: String,
    /// What it does.
    pub role: ServerRole,
    /// When it was added, in Unix milliseconds.
    pub created_at_unix_ms: i64,
    /// For a worker: when its certificate ends, in Unix milliseconds. Left
    /// out until it has joined.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub certificate_expires_at_unix_ms: Option<i64>,
    /// For a worker: when the token it has yet to join with ends, in Unix
    /// milliseconds. Left out when none waits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_expires_at_unix_ms: Option<i64>,
}

/// What a server does in the installation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ServerRole {
    /// The server that runs the control plane; there is one.
    Main,
    /// A server that only runs apps.
    Worker,
    /// A role this build does not know, sent by a later server.
    /// Never sent: serializing it fails.
    #[serde(other, skip_serializing)]
    Unknown,
}

/// The answer of `GET /v1/servers`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Servers {
    /// Every server, by name.
    pub servers: Vec<ServerInfo>,
}

/// Why a read answers 403.
pub(super) const READ_FORBIDDEN: &str = "forbidden for a role this build does not know";

/// Why a change that needs no sudo mode answers 403.
pub(super) const CHANGE_FORBIDDEN: &str =
    "csrf_failed, or forbidden for a role this build does not know";

/// `paths`, with the paths of this module.
pub(super) fn add_paths(paths: PathsBuilder) -> PathsBuilder {
    paths
        .path(
            PROJECTS_PATH,
            collection(
                ("projects", "Every project, by name", "Projects"),
                ("create_project", "Creates a project", "ProjectInfo"),
                Body::named("NewProjectRequest"),
                None,
            ),
        )
        .path(
            PROJECT_PATH,
            item(
                ("project", "A project", "ProjectInfo", "No such project"),
                delete(
                    "delete_project",
                    "Deletes a project, once it has no environment left",
                    SUDO,
                    "No such project",
                ),
                "The project's id",
            ),
        )
        .path(
            PROJECT_ENVIRONMENTS_PATH,
            collection(
                (
                    "environments",
                    "Every environment of a project, by name",
                    "Environments",
                ),
                (
                    "create_environment",
                    "Creates an environment in a project",
                    "EnvironmentInfo",
                ),
                Body::named("NewEnvironmentRequest"),
                Some(Parent {
                    id: "The project's id",
                    missing: "No such project",
                    missing_on_create: "No such project",
                }),
            ),
        )
        .path(
            ENVIRONMENT_PATH,
            item(
                (
                    "environment",
                    "An environment",
                    "EnvironmentInfo",
                    "No such environment",
                ),
                delete(
                    "delete_environment",
                    "Deletes an environment, once it has no app left",
                    CHANGE_FORBIDDEN,
                    "No such environment",
                ),
                "The environment's id",
            ),
        )
        .path(
            ENVIRONMENT_APPS_PATH,
            collection(
                ("apps", "Every app of an environment, by name", "Apps"),
                (
                    "create_app",
                    "Creates an app in an environment, on the main server unless \
                     server_id names another",
                    "AppInfo",
                ),
                Body {
                    schema: "NewAppRequest",
                    invalid: "name_invalid, memory_invalid, cpu_invalid, \
                              container_image_invalid, container_port_invalid or \
                              container_engine_unsupported",
                    taken: "name_taken, or container_on_worker",
                },
                Some(Parent {
                    id: "The environment's id",
                    missing: "No such environment",
                    missing_on_create: "No such environment, or no such server",
                }),
            ),
        )
        .path(
            APP_PATH,
            item(
                ("app", "An app", "AppInfo", "No such app"),
                delete(
                    "delete_app",
                    "Deletes an app, once it has no domain and no env var left",
                    CHANGE_FORBIDDEN,
                    "No such app",
                ),
                "The app's id",
            ),
        )
        .path(APPS_PATH, app_listings_item())
        .path(APP_CONTAINER_PATH, app_container_item())
}

/// `PUT /v1/apps/{id}/container`.
fn app_container_item() -> PathItem {
    let set = with_body(
        operation(
            "set_container_options",
            "Replaces what relaxes the defaults of a container app: a \
             writable root filesystem and added capabilities. It takes \
             effect at the next deployment",
            read("The app", "AppInfo")
                .response("404", error("No such app"))
                .response("409", error("not_container_app"))
                .response(
                    "422",
                    error("container_capability_invalid or container_engine_unsupported"),
                )
                .response("403", error(SUDO)),
        ),
        "ContainerOptionsRequest",
    );
    PathItemBuilder::new()
        .operation(HttpMethod::Put, with_id(signed_in(set), "The app's id"))
        .build()
}

/// `GET /v1/apps`.
fn app_listings_item() -> PathItem {
    let mut list = signed_in(operation(
        "app_listings",
        "Every app with its project and environment, by name",
        read("The apps", "AppListings").response(
            "400",
            error("name is not an app name, or the query holds anything else"),
        ),
    ));
    list.parameters = Some(vec![query(
        "name",
        "Only the app of this name",
        ObjectBuilder::new()
            .schema_type(Type::String)
            .min_length(Some(1))
            .max_length(Some(29)),
    )]);
    PathItemBuilder::new()
        .operation(HttpMethod::Get, list)
        .build()
}

/// Responses with a `200` of the schema `name`, for a read.
pub(super) fn read(description: &str, name: &str) -> ResponsesBuilder {
    ok(description, name)
        .response("401", error(NO_SESSION))
        .response("403", error(READ_FORBIDDEN))
}

/// The thing a collection lives under: the description of its id, and of
/// the 404 of listing and of creating.
#[derive(Clone, Copy)]
pub(super) struct Parent<'a> {
    pub(super) id: &'a str,
    pub(super) missing: &'a str,
    pub(super) missing_on_create: &'a str,
}

/// The body a collection's create takes: its schema, and the 422 and 409
/// it answers.
#[derive(Clone, Copy)]
pub(super) struct Body<'a> {
    pub(super) schema: &'a str,
    pub(super) invalid: &'a str,
    pub(super) taken: &'a str,
}

impl<'a> Body<'a> {
    /// A body that only holds a name.
    const fn named(schema: &'a str) -> Self {
        Self {
            schema,
            invalid: "name_invalid",
            taken: "name_taken",
        }
    }
}

/// A path that lists things and creates one: `list` and `create` are each
/// an operation id, its summary and the schema it answers; `body` is what
/// `create` takes. `parent` is the thing a path under another
/// thing lives under.
pub(super) fn collection(
    list: (&str, &str, &str),
    create: (&str, &str, &str),
    body: Body<'_>,
    parent: Option<Parent<'_>>,
) -> PathItem {
    let mut listed = read("Found", list.2);
    let mut made = Responses::builder()
        .response("201", json_response("Created", create.2))
        .response("401", error(NO_SESSION))
        .response("403", error(CHANGE_FORBIDDEN));
    if let Some(parent) = parent {
        listed = listed.response("404", error(parent.missing));
        made = made.response("404", error(parent.missing_on_create));
    }
    let made = made
        .response("409", error(body.taken))
        .response("422", error(body.invalid));
    let mut list = signed_in(operation(list.0, list.1, listed));
    let mut create = signed_in(with_body(operation(create.0, create.1, made), body.schema));
    if let Some(parent) = parent {
        list = with_id(list, parent.id);
        create = with_id(create, parent.id);
    }
    PathItemBuilder::new()
        .operation(HttpMethod::Get, list)
        .operation(HttpMethod::Post, create)
        .build()
}

/// A path to one thing, read with `get` (operation id, summary, schema,
/// and the 404) and deleted with `delete`; `id` describes its id.
pub(super) fn item(get: (&str, &str, &str, &str), delete: Operation, id: &str) -> PathItem {
    let read = signed_in(operation(
        get.0,
        get.1,
        read("Found", get.2).response("404", error(get.3)),
    ));
    PathItemBuilder::new()
        .operation(HttpMethod::Get, with_id(read, id))
        .operation(HttpMethod::Delete, with_id(delete, id))
        .build()
}

/// A `DELETE` that answers 403 for `forbidden`, 404 for `missing` and
/// 409 `in_use` while something still belongs to it.
pub(super) fn delete(id: &str, summary: &str, forbidden: &str, missing: &str) -> Operation {
    signed_in(operation(
        id,
        summary,
        Responses::builder()
            .response("204", ResponseBuilder::new().description("Deleted").build())
            .response("401", error(NO_SESSION))
            .response("403", error(forbidden))
            .response("404", error(missing))
            .response("409", error("in_use")),
    ))
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use serde_json::{Value, json};

    use super::super::tests::{document, properties, set};
    use super::*;

    #[test]
    fn app_listings_serialize_as_documented_and_take_a_name() {
        let listings = AppListings {
            apps: vec![AppListing {
                id: "a".to_owned(),
                name: "web".to_owned(),
                project_id: "p".to_owned(),
                project_name: "shop".to_owned(),
                environment_id: "e".to_owned(),
                environment_name: "production".to_owned(),
                runtime: "native".to_owned(),
            }],
        };
        let value = serde_json::to_value(&listings).unwrap();
        assert_eq!(
            value,
            json!({"apps": [{
                "id": "a", "name": "web", "project_id": "p", "project_name": "shop",
                "environment_id": "e", "environment_name": "production", "runtime": "native"
            }]})
        );
        assert_eq!(
            serde_json::from_value::<AppListings>(value).unwrap(),
            listings
        );
        let (names, required) = properties("AppListing");
        let sent: Vec<&str> = [
            "id",
            "name",
            "project_id",
            "project_name",
            "environment_id",
            "environment_name",
            "runtime",
        ]
        .into();
        assert_eq!((names.clone(), required), (set(&sent), names));

        let document = document();
        let operation = &document["paths"][APPS_PATH]["get"];
        let parameters = operation["parameters"].as_array().unwrap();
        assert_eq!(parameters.len(), 1);
        assert_eq!(parameters[0]["name"], "name");
        assert_eq!(parameters[0]["in"], "query");
        assert_eq!(parameters[0]["required"], false);
        assert_eq!(parameters[0]["schema"]["maxLength"], 29);
        let answers: Vec<&String> = operation["responses"].as_object().unwrap().keys().collect();
        assert_eq!(answers, ["200", "400", "401", "403", "default"]);
    }

    #[test]
    fn workload_answers_serialize_as_documented() {
        let projects = Projects {
            projects: vec![ProjectInfo {
                id: "p".to_owned(),
                name: "shop".to_owned(),
                created_at_unix_ms: 1,
            }],
        };
        let environments = Environments {
            environments: vec![EnvironmentInfo {
                id: "e".to_owned(),
                project_id: "p".to_owned(),
                name: "production".to_owned(),
                created_at_unix_ms: 2,
            }],
        };
        let apps = Apps {
            apps: vec![AppInfo {
                id: "a".to_owned(),
                environment_id: "e".to_owned(),
                server_id: "s".to_owned(),
                name: "web".to_owned(),
                memory: Some("512M".to_owned()),
                cpu: None,
                runtime: "native".to_owned(),
                container: None,
                created_at_unix_ms: 3,
            }],
        };
        let servers = Servers {
            servers: vec![ServerInfo {
                id: "s".to_owned(),
                name: "main".to_owned(),
                role: ServerRole::Main,
                created_at_unix_ms: 4,
                certificate_expires_at_unix_ms: None,
                token_expires_at_unix_ms: None,
            }],
        };

        assert_eq!(
            serde_json::to_value(&projects).unwrap(),
            json!({"projects": [{"id": "p", "name": "shop", "created_at_unix_ms": 1}]})
        );
        assert_eq!(
            serde_json::to_value(&environments).unwrap(),
            json!({"environments": [{"id": "e", "project_id": "p", "name": "production", "created_at_unix_ms": 2}]})
        );
        assert_eq!(
            serde_json::to_value(&apps).unwrap(),
            json!({"apps": [{
                "id": "a", "environment_id": "e", "server_id": "s", "name": "web",
                "memory": "512M", "cpu": null, "runtime": "native", "created_at_unix_ms": 3
            }]})
        );
        assert_eq!(
            serde_json::to_value(&servers).unwrap(),
            json!({"servers": [{"id": "s", "name": "main", "role": "main", "created_at_unix_ms": 4}]})
        );
        assert_eq!(
            serde_json::to_value(ServerRole::Worker).unwrap(),
            json!("worker")
        );
        for (name, value) in [
            ("Projects", serde_json::to_value(&projects).unwrap()),
            ("Environments", serde_json::to_value(&environments).unwrap()),
            ("Apps", serde_json::to_value(&apps).unwrap()),
            ("Servers", serde_json::to_value(&servers).unwrap()),
        ] {
            let (names, required) = properties(name);
            let listed = value.as_object().unwrap();
            let (key, items) = listed.iter().next().unwrap();
            assert_eq!((names.clone(), required), (set(&[key]), names), "{name}");
            let item = &items[0];
            let item_name =
                document()["components"]["schemas"][name]["properties"][key]["items"]["$ref"]
                    .as_str()
                    .unwrap()
                    .rsplit('/')
                    .next()
                    .unwrap()
                    .to_owned();
            let (names, required) = properties(&item_name);
            let sent: Vec<&str> = item
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect();
            // Every key sent is documented, and the required ones are
            // exactly those always sent; optional keys may be left out.
            assert!(set(&sent).is_subset(&names), "{item_name}");
            assert_eq!(required, set(&sent), "{item_name}");
        }
    }

    #[test]
    fn a_server_role_a_later_server_adds_reads_as_unknown() {
        let role: ServerRole = serde_json::from_str(r#""edge""#).unwrap();

        assert_eq!(role, ServerRole::Unknown);
        assert!(serde_json::to_string(&ServerRole::Unknown).is_err());
        let documented = document()["components"]["schemas"]["ServerRole"]["enum"].clone();
        assert_eq!(documented, json!(["main", "worker"]));
    }

    #[test]
    fn workload_requests_take_exactly_their_fields() {
        let project: NewProjectRequest = serde_json::from_value(json!({"name": "shop"})).unwrap();
        let environment: NewEnvironmentRequest =
            serde_json::from_value(json!({"name": "production"})).unwrap();
        let bare: NewAppRequest = serde_json::from_value(json!({"name": "web"})).unwrap();
        let full: NewAppRequest = serde_json::from_value(
            json!({"name": "web", "server_id": "s", "memory": "1G", "cpu": "50%"}),
        )
        .unwrap();

        assert_eq!(project.name, "shop");
        assert_eq!(environment.name, "production");
        assert_eq!(
            (bare.name.as_str(), bare.server_id, bare.memory, bare.cpu),
            ("web", None, None, None)
        );
        assert_eq!(
            (
                full.server_id.as_deref(),
                full.memory.as_deref(),
                full.cpu.as_deref()
            ),
            (Some("s"), Some("1G"), Some("50%"))
        );
        assert_eq!(
            serde_json::to_value(&full).unwrap(),
            json!({"name": "web", "server_id": "s", "memory": "1G", "cpu": "50%"})
        );
        assert_eq!(
            serde_json::to_value(NewAppRequest {
                name: "web".to_owned(),
                server_id: None,
                memory: None,
                cpu: None,
                container: None,
            })
            .unwrap(),
            json!({"name": "web"})
        );
        for refused in [json!({}), json!({"name": "shop", "owner": "ops"})] {
            assert!(serde_json::from_value::<NewProjectRequest>(refused.clone()).is_err());
            assert!(serde_json::from_value::<NewEnvironmentRequest>(refused.clone()).is_err());
            assert!(serde_json::from_value::<NewAppRequest>(refused).is_err());
        }
        for (name, fields) in [
            ("NewProjectRequest", set(&["name"])),
            ("NewEnvironmentRequest", set(&["name"])),
        ] {
            let (names, required) = properties(name);
            assert_eq!(
                (names.clone(), required),
                (fields.clone(), fields),
                "{name}"
            );
        }
        let (names, required) = properties("NewAppRequest");
        assert_eq!(
            (names, required),
            (
                set(&["name", "server_id", "memory", "cpu", "container"]),
                set(&["name"])
            )
        );
        let (names, required) = properties("NewContainer");
        assert_eq!(
            (names, required),
            (set(&["compose", "image", "port"]), set(&["port"]))
        );
    }

    #[test]
    fn a_new_app_may_name_a_container_and_nothing_else_in_it() {
        let new: NewAppRequest = serde_json::from_value(
            json!({"name": "web", "container": {"image": "ghcr.io/me/web:1", "port": 65535}}),
        )
        .unwrap();

        let container = new.container.unwrap();
        assert_eq!(
            (container.image.as_deref(), container.port),
            (Some("ghcr.io/me/web:1"), u16::MAX)
        );

        let built: NewAppRequest =
            serde_json::from_value(json!({"name": "web", "container": {"port": 80}})).unwrap();
        assert_eq!(built.container.unwrap().image, None);
        for refused in [
            json!({}),
            json!({"image": "ghcr.io/me/web:1"}),
            json!({"image": "ghcr.io/me/web:1", "port": 65536}),
            json!({"image": "ghcr.io/me/web:1", "port": -1}),
            json!({"image": "ghcr.io/me/web:1", "port": "80"}),
            json!({"image": "ghcr.io/me/web:1", "port": 80, "engine": 1}),
        ] {
            let body = json!({"name": "web", "container": refused});
            assert!(
                serde_json::from_value::<NewAppRequest>(body.clone()).is_err(),
                "{body}"
            );
        }
    }

    #[test]
    fn workload_operations_document_their_answers() {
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
            responses(PROJECTS_PATH, "get"),
            ["200", "401", "403", "default"]
        );
        assert_eq!(
            responses(PROJECTS_PATH, "post"),
            ["201", "400", "401", "403", "409", "422", "default"]
        );
        assert_eq!(
            responses(PROJECT_ENVIRONMENTS_PATH, "post"),
            ["201", "400", "401", "403", "404", "409", "422", "default"]
        );
        assert_eq!(
            responses(PROJECT_ENVIRONMENTS_PATH, "get"),
            ["200", "401", "403", "404", "default"]
        );
        for path in [PROJECT_PATH, ENVIRONMENT_PATH, APP_PATH] {
            assert_eq!(
                responses(path, "get"),
                ["200", "401", "403", "404", "default"]
            );
            assert_eq!(
                responses(path, "delete"),
                ["204", "401", "403", "404", "409", "default"]
            );
            assert_eq!(description(path, "delete", "409"), "in_use");
        }
        assert_eq!(description(PROJECT_PATH, "delete", "403"), SUDO);
        assert_eq!(
            description(ENVIRONMENT_PATH, "delete", "403"),
            CHANGE_FORBIDDEN
        );
        assert_eq!(
            description(ENVIRONMENT_APPS_PATH, "post", "422"),
            "name_invalid, memory_invalid, cpu_invalid, container_image_invalid, container_port_invalid or container_engine_unsupported"
        );
        assert_eq!(
            description(ENVIRONMENT_APPS_PATH, "post", "404"),
            "No such environment, or no such server"
        );
        assert_eq!(
            description(ENVIRONMENT_APPS_PATH, "get", "404"),
            "No such environment"
        );
        for (path, method) in [
            (PROJECTS_PATH, "post"),
            (PROJECT_ENVIRONMENTS_PATH, "post"),
            (ENVIRONMENT_APPS_PATH, "post"),
        ] {
            assert_eq!(
                description(path, method, "400"),
                "The body is not what this endpoint takes",
                "{method} {path}"
            );
        }
        // An operation that says more about its 400 keeps it.
        assert_eq!(
            description(super::super::SESSION_PATH, "post", "400"),
            "The body is not a sign-in"
        );
        assert_eq!(description(PROJECTS_PATH, "post", "422"), "name_invalid");
        assert_eq!(description(SERVERS_PATH, "get", "403"), READ_FORBIDDEN);
        assert_eq!(
            document["paths"][PROJECTS_PATH]["post"]["responses"]["201"]["content"]["application/json"]
                ["schema"]["$ref"],
            "#/components/schemas/ProjectInfo"
        );
    }
}
