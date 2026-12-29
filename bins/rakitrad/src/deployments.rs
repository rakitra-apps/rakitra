//! Deployments and releases (step 3.3, ADR 0011): what the API reads of
//! them, and asking for a rollback, an upload or a deployment from Git.
//! The deploy engine does the rest.
//!
//! Input arrives as text and is parsed here, once, into the `rakitra_core`
//! types.

use rakitra_core::{AppId, DeploymentId, ImageRef, ReleaseId};
use rakitra_db::{Database, DbError, Deployment, DeploymentKind, Release};

use crate::access::{Authorized, ops};

/// Why a deployment operation did not go through.
#[derive(Debug)]
pub enum DeployError {
    /// The app or deployment does not exist.
    NotFound,
    /// The app keeps no release with that id.
    ReleaseNotFound,
    /// The release was never live, so it cannot be rolled back to.
    NeverLive,
    /// The app already has as many deployments waiting as it may.
    QueueFull,
    /// A deployment from Git, for an app with no Git source.
    NoGitSource,
    /// The app runs in a container, which takes no upload or Git source.
    ContainerApp,
    /// A deployment of an image, for an app that does not run in a
    /// container.
    NotContainerApp,
    /// The app is built from its source, so it takes no image.
    BuiltFromSource,
    /// The image is no reference that names its registry.
    ImageInvalid,
    /// The database failed.
    Internal(anyhow::Error),
}

impl std::fmt::Display for DeployError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NotFound => "there is no such app or deployment",
            Self::ReleaseNotFound => "the app keeps no release with that id",
            Self::NeverLive => "the release was never live",
            Self::QueueFull => "the app's deployment queue is full",
            Self::NoGitSource => "the app has no Git source",
            Self::ContainerApp => "a container app is deployed from its image",
            Self::NotContainerApp => "the app does not run in a container",
            Self::BuiltFromSource => "the app is built from its source",
            Self::ImageInvalid => "the image does not name its registry",
            Self::Internal(_) => "the database failed",
        })
    }
}

impl std::error::Error for DeployError {}

impl From<DbError> for DeployError {
    fn from(error: DbError) -> Self {
        match error {
            DbError::NotFound { what: "release" } => Self::ReleaseNotFound,
            DbError::NotFound { what: "git source" } => Self::NoGitSource,
            DbError::NotFound { .. } => Self::NotFound,
            DbError::Invalid {
                what: "deployment", ..
            } => Self::NeverLive,
            DbError::Full { .. } => Self::QueueFull,
            DbError::ContainerApp => Self::ContainerApp,
            DbError::BuiltFromSource => Self::BuiltFromSource,
            other => Self::Internal(other.into()),
        }
    }
}

/// An app's deployments, newest first: at most `limit` older than
/// `before`, or the newest.
///
/// # Errors
///
/// [`DeployError::NotFound`] for an unknown app, and
/// [`DeployError::Internal`] when the database fails.
pub async fn deployments(
    database: &Database,
    _permit: Authorized<'_, ops::Read>,
    app: AppId,
    before: Option<DeploymentId>,
    limit: u16,
) -> Result<Vec<Deployment>, DeployError> {
    Ok(database.deployments(app, before, limit).await?)
}

/// One deployment.
///
/// # Errors
///
/// [`DeployError::NotFound`] when there is none, and
/// [`DeployError::Internal`] when the database fails.
pub async fn deployment(
    database: &Database,
    _permit: Authorized<'_, ops::Read>,
    id: DeploymentId,
) -> Result<Deployment, DeployError> {
    database.deployment(id).await?.ok_or(DeployError::NotFound)
}

/// The releases an app keeps, newest first, each with whether it is live.
///
/// # Errors
///
/// [`DeployError::NotFound`] for an unknown app, and
/// [`DeployError::Internal`] when the database fails.
pub async fn releases(
    database: &Database,
    _permit: Authorized<'_, ops::Read>,
    app: AppId,
) -> Result<Vec<(Release, bool)>, DeployError> {
    let (releases, live) = database.releases_and_live(app).await?;
    Ok(releases
        .into_iter()
        .map(|release| {
            let is_live = Some(release.id) == live;
            (release, is_live)
        })
        .collect())
}

/// Queues a rollback of `app` to the release with id `release`.
///
/// # Errors
///
/// [`DeployError::NotFound`] for an unknown app,
/// [`DeployError::ReleaseNotFound`] for a release the app does not keep
/// (or text that is no release id), [`DeployError::NeverLive`] for one
/// that never went live, [`DeployError::QueueFull`] when 10 deployments
/// already wait, and [`DeployError::Internal`] when the database fails.
pub async fn rollback(
    database: &Database,
    permit: Authorized<'_, ops::Change>,
    app: AppId,
    release: &str,
) -> Result<Deployment, DeployError> {
    let release: ReleaseId = release.parse().map_err(|_| DeployError::ReleaseNotFound)?;
    Ok(database
        .queue_deployment(permit.actor(), app, DeploymentKind::Rollback, Some(release))
        .await?)
}

/// Queues an upload to `app`, marked as still being received: the engine
/// builds it only once its source is whole.
///
/// # Errors
///
/// [`DeployError::NotFound`] for an unknown app,
/// [`DeployError::QueueFull`] when 10 deployments already wait, and
/// [`DeployError::Internal`] when the database fails.
pub async fn queue_upload(
    database: &Database,
    permit: Authorized<'_, ops::Change>,
    app: AppId,
) -> Result<Deployment, DeployError> {
    Ok(database.queue_upload(permit.actor(), app).await?)
}

/// Queues a deployment of `app` from its Git source, which is fetched
/// when the deployment's turn comes.
///
/// # Errors
///
/// [`DeployError::NotFound`] for an unknown app,
/// [`DeployError::NoGitSource`] for an app with none,
/// [`DeployError::QueueFull`] when 10 deployments already wait, and
/// [`DeployError::Internal`] when the database fails.
pub async fn queue_git(
    database: &Database,
    permit: Authorized<'_, ops::Change>,
    app: AppId,
) -> Result<Deployment, DeployError> {
    Ok(database
        .queue_deployment(permit.actor(), app, DeploymentKind::Git, None)
        .await?)
}

/// Queues a deployment of a container app's image: `image` if one is
/// given, which the app then keeps, else the one the app already names.
///
/// # Errors
///
/// [`DeployError::ImageInvalid`] for text that is no image reference,
/// [`DeployError::NotFound`] for an unknown app,
/// [`DeployError::NotContainerApp`] for an app that runs no container,
/// [`DeployError::QueueFull`] when 10 deployments already wait, and
/// [`DeployError::Internal`] when the database fails.
pub async fn queue_image(
    database: &Database,
    permit: Authorized<'_, ops::Change>,
    app: AppId,
    image: Option<&str>,
) -> Result<Deployment, DeployError> {
    let image = image
        .map(str::parse::<ImageRef>)
        .transpose()
        .map_err(|_| DeployError::ImageInvalid)?;
    database
        .queue_image_deployment(permit.actor(), app, image)
        .await
        .map_err(|error| match error {
            // Not a rollback here: the app has no image to deploy.
            DbError::Invalid {
                what: "deployment", ..
            } => DeployError::NotContainerApp,
            other => other.into(),
        })
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn errors_say_what_went_wrong_and_come_from_the_database() {
        rakitra_testkit::log::init();
        let cases = [
            (
                DbError::NotFound { what: "app" },
                "there is no such app or deployment",
            ),
            (
                DbError::NotFound { what: "release" },
                "the app keeps no release with that id",
            ),
            (
                DbError::NotFound { what: "git source" },
                "the app has no Git source",
            ),
            (
                DbError::Invalid {
                    what: "deployment",
                    rule: "x",
                },
                "the release was never live",
            ),
            (
                DbError::Full {
                    what: "app",
                    of: "queued deployments",
                    max: 10,
                },
                "the app's deployment queue is full",
            ),
            (
                DbError::ContainerApp,
                "a container app is deployed from its image",
            ),
            (DbError::BuiltFromSource, "the app is built from its source"),
            (DbError::Closed, "the database failed"),
        ];
        for (from, text) in cases {
            assert_eq!(DeployError::from(from).to_string(), text);
        }
    }
}
