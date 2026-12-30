//! Requests on behalf of a resource command ([ADR 0016]).
//!
//! - A request goes to the remote of `--remote` (else the default one)
//!   with the session token kept for it. Without one it goes anyway, and
//!   rakitrad's `401` comes back with how to sign in.
//! - `403 reauth_required` asks for the password again at the terminal,
//!   then sends the request once more ([`session::reauth`]).
//! - The API knows ids only; a command names things. Names are checked
//!   with the types of `rakitra-core` before anything is sent, then looked
//!   up with requests of their own before the request that uses them.
//! - Ids from the server are checked as ids before they go into a path.
//!
//! [ADR 0016]: https://github.com/rakitra-apps/rakitra/blob/develop/docs/adr/0016-cli.md

use std::str::FromStr;

use rakitra_api::{
    APPS_PATH, AppListing, AppListings, EnvironmentInfo, Environments, ErrorCode, ErrorDetail,
    PROJECT_ENVIRONMENTS_PATH, PROJECTS_PATH, ProjectInfo, Projects,
};
use rakitra_client::{Client, Error, SessionToken};
use rakitra_core::{AppName, EnvironmentName, ProjectName};

use crate::config::{self, Config};
use crate::session::{self, Input};
use crate::{
    Context, EXIT_UNAUTHENTICATED, Failure, Options, Target, config_failure, request, target, usage,
};

/// The remote a command speaks to, with its session as kept in the
/// config.
pub(crate) fn remote(context: &Context, options: &Options) -> Result<Target, Failure> {
    let config = match &context.config {
        Some(path) => config::load(path).map_err(|error| config_failure(&error))?,
        // No place for a config: only `local`, signed out, is known.
        None => Config::default(),
    };
    let mut target = target(&config, options.remote.as_deref())?;
    // A token that does not parse is refused, not skipped: the stored
    // session may do far more than the script was meant to.
    if let Some(text) = &context.api_token {
        let token = SessionToken::api(text.clone()).map_err(|_| {
            usage("RAKITRA_TOKEN: not an API token (rkt1_ and 64 hex digits)".to_owned())
        })?;
        target.remote.token = Some(token);
    }
    Ok(target)
}

/// Runs `send` against `target` with its session. After `reauth_required`,
/// the password is asked again and `send` is run once more with the new
/// token, which `target` keeps.
pub(crate) fn call<T>(
    context: &Context,
    target: &mut Target,
    input: &mut Input<'_, '_>,
    send: &impl AsyncFn(&mut Client) -> Result<T, Error>,
) -> Result<T, Failure> {
    let first = request(
        context,
        &target.remote.address,
        target.remote.token.clone(),
        async |client| send(client).await,
    );
    let outcome = match first {
        Err(failure) if failure.code == "reauth_required" => {
            let token = session::reauth(context, target, input)?;
            target.remote.token = Some(token.clone());
            request(
                context,
                &target.remote.address,
                Some(token),
                async |client| send(client).await,
            )
        }
        other => other,
    };
    outcome.map_err(|failure| signed_out(failure, target))
}

/// `failure`, with how to sign in to `target` when it says the request
/// was not signed in.
pub(crate) fn signed_out(failure: Failure, target: &Target) -> Failure {
    if failure.exit == EXIT_UNAUTHENTICATED {
        Failure {
            message: format!(
                "{}; sign in with: rakitra login --remote {}",
                failure.message, target.name
            ),
            ..failure
        }
    } else {
        failure
    }
}

/// `text`, checked as a `T` (a name); a failure starts with `what`.
pub(crate) fn parse<T>(text: &str, what: &str) -> Result<T, Failure>
where
    T: FromStr,
    T::Err: std::fmt::Display,
{
    text.parse::<T>()
        .map_err(|error| usage(format!("{what}: {error}")))
}

/// `template` with its `{id}` replaced by `id`, after checking that `id`
/// is an id: text from the server never steers a path.
pub(crate) fn path(template: &str, id: &str) -> Result<String, Error> {
    // Every id is a UUID version 7; the kind does not matter here.
    id.parse::<rakitra_core::ProjectId>()
        .map_err(|_| decode("an id that is not an id"))?;
    Ok(template.replacen("{id}", id, 1))
}

/// The project called `name`.
pub(crate) async fn project(client: &mut Client, name: &ProjectName) -> Result<ProjectInfo, Error> {
    let projects: Projects = client.get(PROJECTS_PATH).await?;
    projects
        .projects
        .into_iter()
        .find(|project| project.name == name.as_str())
        .ok_or_else(|| {
            missing(format!(
                "there is no project `{name}`; see them with: rakitra project list"
            ))
        })
}

/// The environment called `name` in `project`.
pub(crate) async fn environment(
    client: &mut Client,
    project: &ProjectInfo,
    name: &EnvironmentName,
) -> Result<EnvironmentInfo, Error> {
    let environments: Environments = client
        .get(&path(PROJECT_ENVIRONMENTS_PATH, &project.id)?)
        .await?;
    environments
        .environments
        .into_iter()
        .find(|environment| environment.name == name.as_str())
        .ok_or_else(|| {
            missing(format!(
                "there is no environment `{name}` in project `{}`; see them with: \
                 rakitra environment list {}",
                project.name, project.name
            ))
        })
}

/// The app called `name`.
pub(crate) async fn app(client: &mut Client, name: &AppName) -> Result<AppListing, Error> {
    // A name is lowercase letters, digits and `-`: nothing to escape.
    let listings: AppListings = client.get(&format!("{APPS_PATH}?name={name}")).await?;
    listings
        .apps
        .into_iter()
        .find(|app| app.name == name.as_str())
        .ok_or_else(|| {
            missing(format!(
                "there is no app `{name}`; see them with: rakitra app list"
            ))
        })
}

/// A `404` of the CLI's own: what a command names does not exist.
pub(crate) fn missing(message: String) -> Error {
    Error::Api {
        status: 404,
        detail: ErrorDetail {
            code: ErrorCode::NotFound,
            message,
        },
    }
}

/// An answer this client cannot use.
fn decode(what: &str) -> Error {
    Error::Decode(serde::de::Error::custom(format!("rakitrad sent {what}")))
}

/// Asks before something is deleted: `--yes` answers for scripts; at a
/// terminal, the person types `y` or `yes`. A failure says what was kept.
pub(crate) fn confirm(input: &mut Input<'_, '_>, yes: bool, question: &str) -> Result<(), Failure> {
    if yes {
        return Ok(());
    }
    let answer = match input.visible(&format!("{question} [y/N] "), "--yes") {
        Ok(answer) => answer,
        // No terminal to ask at, or Ctrl-C: as for any other prompt.
        Err(failure) if !input.can_ask() || failure.exit == crate::EXIT_INTERRUPTED => {
            return Err(failure);
        }
        // The input ended or could not be read: nothing is deleted, and
        // the message says why.
        Err(failure) => return Err(cancelled(&format!("; {}", failure.message))),
    };
    if matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
        Ok(())
    } else {
        Err(cancelled(""))
    }
}

/// A delete that was not confirmed; `why` follows the message.
fn cancelled(why: &str) -> Failure {
    Failure {
        exit: crate::EXIT_FAILURE,
        code: "cancelled".to_owned(),
        message: format!("nothing was deleted{why}"),
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
