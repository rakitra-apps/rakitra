//! Who may do what in a project or an environment (ADR 0058).

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa::openapi::path::{
    HttpMethod, Operation, ParameterBuilder, ParameterIn, PathItem, PathItemBuilder,
};
use utoipa::openapi::schema::{ObjectBuilder, Type};
use utoipa::openapi::{PathsBuilder, Required, ResponseBuilder, Responses};

use super::workloads::CHANGE_FORBIDDEN;
use super::{
    NO_SESSION, SUDO, error, json_response, operation, signed_in, with_body, with_id, workloads,
};

/// `GET`: the grants on a project and on its environments ([`Grants`]).
/// `PUT`: give a user a role on the project ([`SetGrantRequest`], answered
/// with [`GrantInfo`]), in sudo mode. Both take the `admin` role on the
/// project.
pub const PROJECT_GRANTS_PATH: &str = "/v1/projects/{id}/grants";

/// `DELETE`: take back a user's role on a project, in sudo mode.
pub const PROJECT_GRANT_PATH: &str = "/v1/projects/{id}/grants/{username}";

/// As [`PROJECT_GRANTS_PATH`], for one environment.
pub const ENVIRONMENT_GRANTS_PATH: &str = "/v1/environments/{id}/grants";

/// As [`PROJECT_GRANT_PATH`], for one environment.
pub const ENVIRONMENT_GRANT_PATH: &str = "/v1/environments/{id}/grants/{username}";

/// What a member may do where a grant applies, each role also everything
/// the ones before it may.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum GrantRole {
    /// Read.
    Viewer,
    /// Also create, change and deploy apps.
    Developer,
    /// Also delete, read secrets and manage the members there.
    Admin,
}

/// One user's role in a project or in one of its environments.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct GrantInfo {
    /// Whose it is.
    pub username: String,
    /// What they may do there.
    pub role: GrantRole,
    /// The project.
    pub project_id: String,
    /// The environment, or `null` for the whole project.
    #[schema(required = true)]
    pub environment_id: Option<String>,
}

/// The answer of `GET` on a project's or an environment's grants.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Grants {
    /// The grants, by username.
    pub grants: Vec<GrantInfo>,
}

/// The body of `PUT` on a project's or an environment's grants. It takes the
/// place of the role the user holds on that very scope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SetGrantRequest {
    /// The member's exact username.
    pub username: String,
    /// The role to give.
    pub role: GrantRole,
}

pub(super) fn add_paths(paths: PathsBuilder) -> PathsBuilder {
    let project = "The project's id";
    let environment = "The environment's id";
    paths
        .path(
            PROJECT_GRANTS_PATH,
            grants_item("project_grants", "set_project_grant", project),
        )
        .path(
            PROJECT_GRANT_PATH,
            grant_item("remove_project_grant", project),
        )
        .path(
            ENVIRONMENT_GRANTS_PATH,
            grants_item("environment_grants", "set_environment_grant", environment),
        )
        .path(
            ENVIRONMENT_GRANT_PATH,
            grant_item("remove_environment_grant", environment),
        )
}

const MISSING: &str = "Nothing there, or no grant there";

fn grants_item(list: &str, set: &str, what: &str) -> PathItem {
    let list = operation(
        list,
        "Who holds a role there. Takes the admin role there",
        workloads::read("The grants", "Grants").response("404", error(MISSING)),
    );
    let set = with_body(
        operation(
            set,
            "Gives a member a role there, in sudo mode",
            Responses::builder()
                .response("200", json_response("The grant", "GrantInfo"))
                .response("401", error(NO_SESSION))
                .response("403", error(SUDO))
                .response("404", error("Nothing there, or no such user"))
                .response("409", error("conflict: an owner needs no grant")),
        ),
        "SetGrantRequest",
    );
    PathItemBuilder::new()
        .operation(HttpMethod::Get, with_id(signed_in(list), what))
        .operation(HttpMethod::Put, with_id(signed_in(set), what))
        .build()
}

fn grant_item(remove: &str, what: &str) -> PathItem {
    let remove = operation(
        remove,
        "Takes a member's role there back, in sudo mode",
        Responses::builder()
            .response("204", ResponseBuilder::new().description("Removed").build())
            .response("401", error(NO_SESSION))
            .response("403", error(CHANGE_FORBIDDEN))
            .response("404", error("Nothing there, or no such grant")),
    );
    PathItemBuilder::new()
        .operation(
            HttpMethod::Delete,
            with_username(with_id(signed_in(remove), what)),
        )
        .build()
}

/// `operation`, also taking a `username` in its path.
fn with_username(mut operation: Operation) -> Operation {
    operation.parameters.get_or_insert_with(Vec::new).push(
        ParameterBuilder::new()
            .name("username")
            .parameter_in(ParameterIn::Path)
            .required(Required::True)
            .description(Some("The member's username"))
            .schema(Some(
                ObjectBuilder::new()
                    .schema_type(Type::String)
                    .min_length(Some(1))
                    .max_length(Some(32)),
            ))
            .build(),
    );
    operation
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_grant_request_takes_a_known_role_and_nothing_else() {
        let body: SetGrantRequest =
            serde_json::from_value(json!({"username": "dev", "role": "developer"})).unwrap();
        assert_eq!(body.role, GrantRole::Developer);
        for body in [
            json!({"username": "dev"}),
            json!({"role": "viewer"}),
            json!({"username": "dev", "role": "owner"}),
            json!({"username": "dev", "role": "Viewer"}),
            json!({"username": "dev", "role": "viewer", "x": 1}),
        ] {
            assert!(serde_json::from_value::<SetGrantRequest>(body).is_err());
        }
    }
}
