//! Deployments and releases (step 3.3, ADR 0011): their types and their
//! paths in the document.
//!
//! A deployment is asked for with `POST /v1/apps/{id}/deployments`, which
//! answers `202` at once: the deployment waits in the app's queue and
//! `rakitrad` works on it in the background. Its state is read back with
//! `GET /v1/deployments/{id}`.
//!
//! The same `POST` takes an artifact too (step 3.5): a `.tar.gz` sent as
//! the body with `Content-Type: application/gzip`, at most
//! [`MAX_UPLOAD_BYTES`]. The answer comes once the whole archive is
//! received and extracted: `202` when it is queued for building, or why
//! it was not.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa::openapi::path::Operation;
use utoipa::openapi::path::{HttpMethod, PathItemBuilder};
use utoipa::openapi::schema::{KnownFormat, ObjectBuilder, SchemaFormat, Type};
use utoipa::openapi::{ContentBuilder, PathsBuilder, Responses};

use super::audit::query;
use super::workloads::{CHANGE_FORBIDDEN, read};
use super::{NO_SESSION, error, json_response, operation, signed_in, with_body, with_id};

/// `GET`: an app's deployments, newest first ([`Deployments`]); `POST`: ask
/// for one ([`NewDeploymentRequest`]).
pub const APP_DEPLOYMENTS_PATH: &str = "/v1/apps/{id}/deployments";

/// `GET`: one deployment ([`DeploymentInfo`]).
pub const DEPLOYMENT_PATH: &str = "/v1/deployments/{id}";

/// `GET`: the releases an app keeps ([`Releases`]).
pub const APP_RELEASES_PATH: &str = "/v1/apps/{id}/releases";

/// The media type of an uploaded artifact, a `.tar.gz`.
pub const GZIP: &str = "application/gzip";

/// The most bytes an uploaded artifact may have, compressed: 512 MiB.
pub const MAX_UPLOAD_BYTES: u64 = 512 * 1024 * 1024;

/// The most deployments one page lists.
pub const MAX_DEPLOYMENT_LIMIT: u16 = 100;

/// How many deployments a page lists unless `limit` says otherwise.
pub const DEFAULT_DEPLOYMENT_LIMIT: u16 = 20;

/// How a deployment gets its release.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum DeploymentKind {
    /// An existing release goes live again.
    Rollback,
    /// An uploaded artifact is built.
    Upload,
    /// A Git checkout is built.
    Git,
    /// A container image is pulled from its registry.
    Image,
    /// A kind this build does not know, sent by a later server.
    /// Never sent: serializing it fails.
    #[serde(other, skip_serializing)]
    Unknown,
}

/// Where a deployment is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum DeploymentState {
    /// Waiting for the app's other deployments.
    Queued,
    /// Building its release.
    Building,
    /// Starting its instance.
    Starting,
    /// Moving traffic to its instance.
    Switching,
    /// Done: its release is live.
    Live,
    /// Done: it failed.
    Failed,
    /// A state this build does not know, sent by a later server.
    /// Never sent: serializing it fails.
    #[serde(other, skip_serializing)]
    Unknown,
}

/// Why a deployment failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum DeploymentFailure {
    /// `rakitrad` stopped while it ran.
    Interrupted,
    /// The build failed.
    BuildFailed,
    /// The new instance did not start, or did not stay up.
    StartFailed,
    /// `rakitra-helper` refused or could not be reached.
    HelperFailed,
    /// A reason this build does not know, sent by a later server.
    /// Never sent: serializing it fails.
    #[serde(other, skip_serializing)]
    Unknown,
}

/// One attempt to make a release live.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct DeploymentInfo {
    /// Its id; ids grow with time.
    pub id: String,
    /// The app.
    pub app_id: String,
    /// Its release, once there is one; none after the release was pruned.
    pub release_id: Option<String>,
    /// How it gets its release.
    pub kind: DeploymentKind,
    /// Where it is.
    pub state: DeploymentState,
    /// Why it failed, when it did.
    pub failure: Option<DeploymentFailure>,
    /// Who asked for it.
    pub actor: String,
    /// When it was asked for, in Unix milliseconds.
    pub created_at_unix_ms: i64,
    /// When it ended, in Unix milliseconds, if it did.
    pub finished_at_unix_ms: Option<i64>,
}

/// The answer of `GET /v1/apps/{id}/deployments`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Deployments {
    /// The app's deployments, newest first.
    pub deployments: Vec<DeploymentInfo>,
}

/// Where the program a release starts lives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ProgramPlace {
    /// Inside the release.
    Release,
    /// Inside the toolchains directory.
    Toolchain,
    /// Not a file: the program is a container image by digest.
    Image,
    /// A place this build does not know, sent by a later server.
    /// Never sent: serializing it fails.
    #[serde(other, skip_serializing)]
    Unknown,
}

/// One build of an app, kept in its own directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ReleaseInfo {
    /// Its id.
    pub id: String,
    /// The app.
    pub app_id: String,
    /// Where its program lives.
    pub program_place: ProgramPlace,
    /// Its program, relative to that place, such as `bin/server`.
    pub program: String,
    /// The program's arguments, passed as they are, without a shell.
    pub args: Vec<String>,
    /// Whether it runs the app now.
    pub live: bool,
    /// When it was added, in Unix milliseconds.
    pub created_at_unix_ms: i64,
    /// When it last went live, in Unix milliseconds, if it ever did.
    pub live_at_unix_ms: Option<i64>,
}

/// The answer of `GET /v1/apps/{id}/releases`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Releases {
    /// The releases the app keeps, newest first: the live one and up to 5
    /// that went live before it.
    pub releases: Vec<ReleaseInfo>,
}

/// The JSON body of `POST /v1/apps/{id}/deployments`. An upload is no JSON
/// body: it is the archive itself, sent as [`GZIP`].
#[derive(Debug, Serialize, Deserialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum NewDeploymentRequest {
    /// Makes a release the app kept, one that was live before, live again.
    Rollback {
        /// The release's id.
        release_id: String,
    },
    /// Fetches the app's Git source when the deployment's turn comes, and
    /// builds it (step 3.5c).
    Git {},
    /// Pulls a container app's image when the deployment's turn comes, and
    /// runs exactly what was pulled (ADR 0045).
    Image {
        /// The image to run from now on, such as
        /// `docker.io/library/nginx:1.27`; the one the app names when
        /// absent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        image: Option<String>,
    },
}

/// The description of an app's id in a path.
const APP_ID: &str = "The app's id";

/// `POST` on an app's deployments: a JSON body asks for a rollback or a
/// deployment from Git or of an image, a gzip body is an upload.
fn create_operation() -> Operation {
    let mut create = with_id(
        with_body(
            signed_in(operation(
                "create_deployment",
                "Asks for a deployment, which waits in the app's queue and runs \
                 in the background",
                Responses::builder()
                    .response("202", json_response("Queued", "DeploymentInfo"))
                    .response(
                        "400",
                        error(
                            "The JSON body is not what this endpoint takes, or \
                             archive_invalid for an upload",
                        ),
                    )
                    .response("401", error(NO_SESSION))
                    .response("403", error(CHANGE_FORBIDDEN))
                    .response("404", error("No such app, or release_not_found"))
                    .response(
                        "409",
                        error(
                            "deploy_queue_full, no_git_source, container_app, or conflict \
                             for a release that was never live",
                        ),
                    )
                    .response(
                        "413",
                        error("The upload holds more than rakitrad takes, packed or unpacked"),
                    )
                    .response(
                        "415",
                        error("The body is neither application/json nor application/gzip"),
                    )
                    .response(
                        "503",
                        error(
                            "Too many uploads at once, the upload stalled or took too long, \
                             or the app could not be prepared",
                        ),
                    ),
            )),
            "NewDeploymentRequest",
        ),
        APP_ID,
    );
    // Always set by `operation`; a default keeps this free of a branch
    // that never runs.
    {
        let body = create.request_body.get_or_insert_default();
        body.content.insert(
            GZIP.to_owned(),
            ContentBuilder::new()
                .schema(Some(
                    ObjectBuilder::new()
                        .schema_type(Type::String)
                        .format(Some(SchemaFormat::KnownFormat(KnownFormat::Binary))),
                ))
                .build(),
        );
    }
    create
}

/// `paths`, with the paths of this module.
pub(super) fn add_paths(paths: PathsBuilder) -> PathsBuilder {
    let mut list = with_id(
        signed_in(operation(
            "deployments",
            "An app's deployments, newest first",
            read("Found", "Deployments")
                .response(
                    "400",
                    error("before or limit is not valid, or the query holds anything else"),
                )
                .response("404", error("No such app")),
        )),
        APP_ID,
    );
    list.parameters.get_or_insert_with(Vec::new).extend([
        query(
            "before",
            "The id of the last deployment already read; none for the newest",
            ObjectBuilder::new().schema_type(Type::String),
        ),
        query(
            "limit",
            "The most deployments to answer",
            ObjectBuilder::new()
                .schema_type(Type::Integer)
                .minimum(Some(1))
                .maximum(Some(MAX_DEPLOYMENT_LIMIT))
                .default(Some(DEFAULT_DEPLOYMENT_LIMIT.into())),
        ),
    ]);
    let create = create_operation();
    let one = with_id(
        signed_in(operation(
            "deployment",
            "A deployment",
            read("Found", "DeploymentInfo").response("404", error("No such deployment")),
        )),
        "The deployment's id",
    );
    let releases = with_id(
        signed_in(operation(
            "releases",
            "The releases an app keeps, newest first",
            read("Found", "Releases").response("404", error("No such app")),
        )),
        APP_ID,
    );
    paths
        .path(
            APP_DEPLOYMENTS_PATH,
            PathItemBuilder::new()
                .operation(HttpMethod::Get, list)
                .operation(HttpMethod::Post, create)
                .build(),
        )
        .path(
            DEPLOYMENT_PATH,
            PathItemBuilder::new()
                .operation(HttpMethod::Get, one)
                .build(),
        )
        .path(
            APP_RELEASES_PATH,
            PathItemBuilder::new()
                .operation(HttpMethod::Get, releases)
                .build(),
        )
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use serde_json::json;

    use super::super::tests::{document, properties, set};
    use super::*;

    #[test]
    fn an_upload_is_at_most_512_mib() {
        assert_eq!(MAX_UPLOAD_BYTES, 536_870_912);
    }

    fn deployment() -> DeploymentInfo {
        DeploymentInfo {
            id: "d".to_owned(),
            app_id: "a".to_owned(),
            release_id: None,
            kind: DeploymentKind::Rollback,
            state: DeploymentState::Failed,
            failure: Some(DeploymentFailure::StartFailed),
            actor: "ops".to_owned(),
            created_at_unix_ms: 1,
            finished_at_unix_ms: Some(2),
        }
    }

    #[test]
    fn deployments_serialize_as_documented() {
        assert_eq!(
            serde_json::to_value(Deployments {
                deployments: vec![deployment()]
            })
            .unwrap(),
            json!({"deployments": [{
                "id": "d", "app_id": "a", "release_id": null, "kind": "rollback",
                "state": "failed", "failure": "start_failed", "actor": "ops",
                "created_at_unix_ms": 1, "finished_at_unix_ms": 2
            }]})
        );
        let all = set(&[
            "id",
            "app_id",
            "release_id",
            "kind",
            "state",
            "failure",
            "actor",
            "created_at_unix_ms",
            "finished_at_unix_ms",
        ]);
        let (names, required) = properties("DeploymentInfo");
        assert_eq!(names, all);
        assert_eq!(
            required,
            set(&[
                "id",
                "app_id",
                "kind",
                "state",
                "actor",
                "created_at_unix_ms"
            ])
        );
    }

    #[test]
    fn releases_serialize_as_documented() {
        let release = ReleaseInfo {
            id: "r".to_owned(),
            app_id: "a".to_owned(),
            program_place: ProgramPlace::Toolchain,
            program: "node@22/bin/node".to_owned(),
            args: vec!["server.js".to_owned()],
            live: true,
            created_at_unix_ms: 1,
            live_at_unix_ms: None,
        };

        assert_eq!(
            serde_json::to_value(Releases {
                releases: vec![release]
            })
            .unwrap(),
            json!({"releases": [{
                "id": "r", "app_id": "a", "program_place": "toolchain",
                "program": "node@22/bin/node", "args": ["server.js"], "live": true,
                "created_at_unix_ms": 1, "live_at_unix_ms": null
            }]})
        );
        let (names, _) = properties("ReleaseInfo");
        assert_eq!(names.len(), 8);
    }

    #[test]
    fn a_rollback_or_a_git_deployment_is_asked_for_in_json() {
        let asked: NewDeploymentRequest =
            serde_json::from_value(json!({"kind": "rollback", "release_id": "r"})).unwrap();
        assert!(
            matches!(asked, NewDeploymentRequest::Rollback { release_id } if release_id == "r")
        );
        let asked: NewDeploymentRequest = serde_json::from_value(json!({"kind": "git"})).unwrap();
        assert!(matches!(asked, NewDeploymentRequest::Git {}));
        for refused in [
            json!({"kind": "upload"}),
            json!({"kind": "rollback"}),
            json!({"kind": "rollback", "release_id": "r", "force": true}),
            json!({"kind": "git", "branch": "main"}),
            json!({"kind": "git", "release_id": "r"}),
            json!({"release_id": "r"}),
        ] {
            assert!(serde_json::from_value::<NewDeploymentRequest>(refused).is_err());
        }
    }

    fn read<T: serde::de::DeserializeOwned>(name: &str) -> T {
        serde_json::from_value(json!(name)).unwrap()
    }

    #[test]
    fn names_a_later_server_sends_read_as_unknown() {
        assert_eq!(read::<DeploymentKind>("bundle"), DeploymentKind::Unknown);
        assert_eq!(read::<DeploymentState>("paused"), DeploymentState::Unknown);
        assert_eq!(read::<DeploymentFailure>("oom"), DeploymentFailure::Unknown);
        assert_eq!(read::<ProgramPlace>("oci"), ProgramPlace::Unknown);
        assert!(serde_json::to_value(DeploymentKind::Unknown).is_err());
    }

    #[test]
    fn the_deployment_page_is_chosen_in_the_query() {
        let document = document();
        let parameters = document["paths"][APP_DEPLOYMENTS_PATH]["get"]["parameters"]
            .as_array()
            .unwrap()
            .clone();
        let names: Vec<&str> = parameters
            .iter()
            .map(|parameter| parameter["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["id", "before", "limit"]);
        assert_eq!(parameters[2]["schema"]["maximum"], 100);
        assert_eq!(parameters[2]["schema"]["default"], 20);
        let created = &document["paths"][APP_DEPLOYMENTS_PATH]["post"]["responses"];
        assert!(created["202"].is_object());
    }
}
