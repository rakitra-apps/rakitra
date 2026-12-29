//! Releases, deployments and instances (migration 0007, ADR 0011).
//!
//! A deployment waits in its app's queue (`queued`), is worked on
//! (`building`, `starting`), and ends `live` or `failed`. Going live is one
//! transaction: the next instance becomes the live one, the old live
//! instance leaves the table, and old releases are pruned. What follows on
//! disk and in systemd (the `current` link, stopping the old instance,
//! removing pruned directories) is done afterwards and again at start,
//! from what this records.
//!
//! The changes that matter to people (a deployment asked for, gone live or
//! failed, a release added or pruned) are audited; the steps in between
//! are not.

use rakitra_core::{
    AppId, AppPort, CommandArg, DeploymentId, HealthPath, ImageRef, PinnedImage, ReleaseId,
    ReleasePath, ServerId, Services,
};
use rusqlite::{Connection, OptionalExtension as _, params};

use crate::database::now_unix_ms;
use crate::git::find_git_source;
use crate::model::Actor;
use crate::repository::{change, find, one, rows};
use crate::workload::{self, parse, target};
use crate::{Database, DbError, Domain, sql};

/// The most deployments that may wait in one app's queue.
pub const MAX_QUEUED_DEPLOYMENTS: usize = 10;

/// How many releases that went live are kept besides the one live now.
pub const KEPT_RELEASES: usize = 5;

/// The most deployments one page lists.
pub const MAX_DEPLOYMENT_PAGE: u16 = 100;

/// The most arguments a start command has, as in the helper's unit spec.
const MAX_ARGS: usize = 64;

/// Where the program an app starts lives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartProgram {
    /// A file inside the release.
    Release(ReleasePath),
    /// A file inside the toolchains directory.
    Toolchain(ReleasePath),
}

/// What a release runs: a program and its arguments, without a shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartCommand {
    /// The program.
    pub program: StartProgram,
    /// Its arguments, at most 64.
    pub args: Vec<CommandArg>,
}

/// What a release is made of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReleaseRun {
    /// Files on disk and the command that starts them; a static site has
    /// its `index.html` here.
    Program(StartCommand),
    /// A container image by digest (ADR 0045), so that a rollback runs
    /// exactly what ran before.
    Image(PinnedImage),
    /// The services of a Compose app (ADR 0046), every image by digest.
    Services(Services<PinnedImage>),
}

/// A deleted app that still has something on the server it ran on.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct AppCleanup {
    /// Its name, which no new app gets before the cleanup is done.
    pub name: rakitra_core::AppName,
    /// Where it ran; `None` for a deletion older than migration 0024.
    pub server_id: Option<ServerId>,
}

/// One build of an app, kept in its own directory.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Release {
    /// Its id, which also names its directory.
    pub id: ReleaseId,
    /// The app it belongs to.
    pub app_id: AppId,
    /// What it runs.
    pub run: ReleaseRun,
    /// When it was added, in Unix milliseconds.
    pub created_at_unix_ms: i64,
    /// When it last went live, if it ever did.
    pub live_at_unix_ms: Option<i64>,
}

/// How a deployment gets its release.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeploymentKind {
    /// An existing release goes live again.
    Rollback,
    /// An uploaded artifact is built (step 3.5).
    Upload,
    /// A Git checkout is built (step 3.5).
    Git,
    /// A container image is pulled from its registry (ADR 0045).
    Image,
}

/// Where a deployment is (ADR 0011).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeploymentState {
    /// Waiting for the app's other deployments.
    Queued,
    /// Building its release.
    Building,
    /// Starting the next instance.
    Starting,
    /// Moving traffic to the next instance (zero-downtime, step 5.6).
    Switching,
    /// Done: its release is live.
    Live,
    /// Done: it failed.
    Failed,
}

/// Why a deployment failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeploymentFailure {
    /// `rakitrad` stopped while it was at work.
    Interrupted,
    /// The build failed.
    BuildFailed,
    /// The next instance did not come up.
    StartFailed,
    /// `rakitra-helper` refused or could not be reached.
    HelperFailed,
}

/// One attempt to make a release live.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Deployment {
    /// Its id; ids grow with time.
    pub id: DeploymentId,
    /// The app.
    pub app_id: AppId,
    /// Its release, once there is one; none after retention pruned it.
    pub release_id: Option<ReleaseId>,
    /// How it gets its release.
    pub kind: DeploymentKind,
    /// The image it asked for, for an image deployment only.
    pub image: Option<ImageRef>,
    /// Where it is.
    pub state: DeploymentState,
    /// Why it failed, when it did.
    pub failure: Option<DeploymentFailure>,
    /// Who asked for it, as the audit log names them.
    pub actor: String,
    /// When it was asked for, in Unix milliseconds.
    pub created_at_unix_ms: i64,
    /// When it ended, if it did.
    pub finished_at_unix_ms: Option<i64>,
}

/// What an instance of an app is to its app.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum InstanceRole {
    /// The one serving the app.
    Live,
    /// The one a deployment is starting.
    Next,
}

/// One running copy of a release, on its own port.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Instance {
    /// Its port, which also names its unit.
    pub port: AppPort,
    /// The app.
    pub app_id: AppId,
    /// The release it runs.
    pub release_id: ReleaseId,
    /// Live or next.
    pub role: InstanceRole,
    /// When it was made, in Unix milliseconds.
    pub created_at_unix_ms: i64,
}

/// What going live changed, for the work that follows on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct WentLive {
    /// The deployment, now live.
    pub deployment: Deployment,
    /// The instance now live.
    pub live: Instance,
    /// The instance that was live before, now out of the table: its unit
    /// is to be removed.
    pub replaced: Option<Instance>,
    /// Releases retention removed from the table: their directories are
    /// to be removed.
    pub pruned: Vec<ReleaseId>,
}

/// What switching an app to a static site changed.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct SiteLive {
    /// The deployment, now live.
    pub deployment: Deployment,
    /// The instance that was live before, now out of the table: its unit
    /// is to be removed.
    pub replaced: Option<Instance>,
    /// Releases retention removed from the table: their directories are
    /// to be removed, by the helper for the static ones.
    pub pruned: Vec<ReleaseId>,
}

/// What failing a deployment left to clean up.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Failed {
    /// The deployment, now failed.
    pub deployment: Deployment,
    /// Its next instance, now out of the table: its unit is to be removed.
    pub next: Option<Instance>,
    /// Its release, when it never went live and is gone from the table:
    /// its directory is to be removed.
    pub pruned: Option<ReleaseId>,
}

impl DeploymentKind {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Rollback => "rollback",
            Self::Upload => "upload",
            Self::Git => "git",
            Self::Image => "image",
        }
    }
}

impl DeploymentState {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Building => "building",
            Self::Starting => "starting",
            Self::Switching => "switching",
            Self::Live => "live",
            Self::Failed => "failed",
        }
    }
}

impl DeploymentFailure {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Interrupted => "interrupted",
            Self::BuildFailed => "build_failed",
            Self::StartFailed => "start_failed",
            Self::HelperFailed => "helper_failed",
        }
    }
}

impl InstanceRole {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::Next => "next",
        }
    }
}

/// What a static release says it runs: the one file every site has.
const SITE_PROGRAM: &str = "index.html";

type ReleaseRow = (String, String, String, String, i64, Option<i64>);

type DeploymentRow = (
    String,
    String,
    Option<String>,
    String,
    String,
    Option<String>,
    String,
    i64,
    Option<i64>,
    Option<String>,
);

type InstanceRow = (i64, String, String, String, i64);

/// The columns of a domain, then the port of its app's live instance.
type ServedRow = (
    String,
    Option<String>,
    String,
    i64,
    Option<String>,
    i64,
    Option<i64>,
    Option<String>,
    Option<String>,
);

/// A domain, and where its app's live instance listens: what the proxy
/// needs for one route (ADR 0017).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ServedDomain {
    /// The domain.
    pub domain: Domain,
    /// The port of the app's live instance, if it has one.
    pub live: Option<AppPort>,
    /// The release of the app's static site, if it serves one.
    pub site: Option<ReleaseId>,
    /// The worker the app runs on; `None` for an app on the main server and
    /// for the panel's own domain. Its route is the worker proxy's, not the
    /// main server's (ADR 0034).
    pub worker: Option<ServerId>,
}

fn served(
    (id, app_id, host, wildcard, target, created, port, site, worker): ServedRow,
) -> Result<ServedDomain, DbError> {
    Ok(ServedDomain {
        domain: workload::domain((id, app_id, host, wildcard, target, created))?,
        live: port.map(instance_port).transpose()?,
        site: site.map(|id| parse(&id, "site release id")).transpose()?,
        worker: worker
            .map(|id| parse(&id, "worker server id"))
            .transpose()?,
    })
}

fn corrupt(what: &'static str) -> DbError {
    DbError::Corrupt { what }
}

/// Reads a release with its arguments.
fn release(conn: &Connection, row: ReleaseRow) -> Result<Release, DbError> {
    let (id, app_id, kind, program, created, live) = row;
    let image = one(conn, sql::IMAGE_RELEASE, [&id], |(image,): (String,)| {
        parse::<PinnedImage>(&image, "release image")
    })?;
    let services = one(
        conn,
        sql::COMPOSE_RELEASE,
        [&id],
        |(services,): (String,)| {
            serde_json::from_str::<Services<PinnedImage>>(&services)
                .map_err(|_| corrupt("release services"))
        },
    )?;
    let path: ReleasePath = parse(&program, "release program")?;
    let program = match kind.as_str() {
        "release" => StartProgram::Release(path),
        "toolchain" => StartProgram::Toolchain(path),
        _ => return Err(corrupt("release program kind")),
    };
    let stored = rows(
        conn,
        sql::RELEASE_ARGS,
        [&id],
        |(position, arg): (i64, String)| Ok((position, arg)),
    )?;
    let mut args = Vec::with_capacity(stored.len());
    for (expected, (position, arg)) in stored.into_iter().enumerate() {
        if usize::try_from(position).ok() != Some(expected) {
            return Err(corrupt("release arguments"));
        }
        args.push(parse(&arg, "release argument")?);
    }
    Ok(Release {
        id: parse(&id, "release id")?,
        app_id: parse(&app_id, "release app id")?,
        run: match (image, services) {
            (None, None) => ReleaseRun::Program(StartCommand { program, args }),
            (Some(image), None) => ReleaseRun::Image(image),
            (None, Some(services)) => ReleaseRun::Services(services),
            (Some(_), Some(_)) => return Err(corrupt("release kind")),
        },
        created_at_unix_ms: created,
        live_at_unix_ms: live,
    })
}

pub(crate) fn deployment(row: DeploymentRow) -> Result<Deployment, DbError> {
    let (id, app_id, release_id, kind, state, failure, actor, created, finished, image) = row;
    let kind = match kind.as_str() {
        "rollback" => DeploymentKind::Rollback,
        "upload" => DeploymentKind::Upload,
        "git" => DeploymentKind::Git,
        "image" => DeploymentKind::Image,
        _ => return Err(corrupt("deployment kind")),
    };
    let state = match state.as_str() {
        "queued" => DeploymentState::Queued,
        "building" => DeploymentState::Building,
        "starting" => DeploymentState::Starting,
        "switching" => DeploymentState::Switching,
        "live" => DeploymentState::Live,
        "failed" => DeploymentState::Failed,
        _ => return Err(corrupt("deployment state")),
    };
    let failure = match failure.as_deref() {
        None => None,
        Some("interrupted") => Some(DeploymentFailure::Interrupted),
        Some("build_failed") => Some(DeploymentFailure::BuildFailed),
        Some("start_failed") => Some(DeploymentFailure::StartFailed),
        Some("helper_failed") => Some(DeploymentFailure::HelperFailed),
        Some(_) => return Err(corrupt("deployment failure")),
    };
    Ok(Deployment {
        id: parse(&id, "deployment id")?,
        app_id: parse(&app_id, "deployment app id")?,
        release_id: release_id
            .map(|id| parse(&id, "deployment release id"))
            .transpose()?,
        kind,
        image: image
            .map(|image| parse(&image, "deployment image"))
            .transpose()?,
        state,
        failure,
        actor,
        created_at_unix_ms: created,
        finished_at_unix_ms: finished,
    })
}

/// An instance's port as stored.
fn instance_port(port: i64) -> Result<AppPort, DbError> {
    u16::try_from(port)
        .ok()
        .and_then(|port| AppPort::try_from(port).ok())
        .ok_or(corrupt("instance port"))
}

pub(crate) fn instance(
    (port, app_id, release_id, role, created): InstanceRow,
) -> Result<Instance, DbError> {
    let port = instance_port(port)?;
    let role = match role.as_str() {
        "live" => InstanceRole::Live,
        "next" => InstanceRole::Next,
        _ => return Err(corrupt("instance role")),
    };
    Ok(Instance {
        port,
        app_id: parse(&app_id, "instance app id")?,
        release_id: parse(&release_id, "instance release id")?,
        role,
        created_at_unix_ms: created,
    })
}

fn find_release(conn: &Connection, id: ReleaseId) -> Result<Release, DbError> {
    let row: Option<ReleaseRow> = conn
        .query_row(sql::RELEASE, [id.to_string()], |row| row.try_into())
        .optional()?;
    let row = row.ok_or(DbError::NotFound { what: "release" })?;
    release(conn, row)
}

pub(crate) fn find_deployment(conn: &Connection, id: DeploymentId) -> Result<Deployment, DbError> {
    find(
        conn,
        sql::DEPLOYMENT,
        [id.to_string()],
        deployment,
        "deployment",
    )
}

fn app_instance(
    conn: &Connection,
    app_id: AppId,
    role: InstanceRole,
) -> Result<Option<Instance>, DbError> {
    one(
        conn,
        sql::APP_INSTANCE,
        params![app_id.to_string(), role.as_str()],
        instance,
    )
}

/// The audit target of a deployment: its app's name and its id.
pub(crate) fn deployment_target(
    conn: &Connection,
    deployment: &Deployment,
) -> Result<String, DbError> {
    let app = find(
        conn,
        sql::APP,
        [deployment.app_id.to_string()],
        workload::app,
        "app",
    )?;
    Ok(target(app.name.as_str(), &deployment.id))
}

/// Refuses a start command with more arguments than a unit takes.
fn check_args(start: &StartCommand) -> Result<(), DbError> {
    if start.args.len() > MAX_ARGS {
        return Err(DbError::Invalid {
            what: "release arguments",
            rule: "at most 64",
        });
    }
    Ok(())
}

/// Stores a release with its arguments.
fn insert_release(
    conn: &Connection,
    id: ReleaseId,
    app_id: AppId,
    start: StartCommand,
    now: i64,
) -> Result<Release, DbError> {
    let key = id.to_string();
    if one(conn, sql::RELEASE, [&key], |row: ReleaseRow| Ok(row.0))?.is_some() {
        return Err(DbError::Duplicate { what: "release" });
    }
    let (kind, path) = match &start.program {
        StartProgram::Release(path) => ("release", path),
        StartProgram::Toolchain(path) => ("toolchain", path),
    };
    let app = app_id.to_string();
    conn.execute(
        sql::INSERT_RELEASE,
        params![key, app, kind, path.as_str(), now],
    )?;
    for (position, arg) in start.args.iter().enumerate() {
        let position = i64::try_from(position).unwrap_or(i64::MAX);
        conn.execute(
            sql::INSERT_RELEASE_ARG,
            params![key, position, arg.as_str()],
        )?;
    }
    Ok(Release {
        id,
        app_id,
        run: ReleaseRun::Program(start),
        created_at_unix_ms: now,
        live_at_unix_ms: None,
    })
}

/// The program an image release has in `releases`, which needs one: there
/// is no such file, and `image_releases` says what really runs.
const IMAGE_PROGRAM: &str = "image";

/// Removes the releases of an app that retention lets go, and names them.
fn prune_releases(conn: &Connection, app_id: AppId) -> Result<Vec<ReleaseId>, DbError> {
    let app = app_id.to_string();
    let keep = i64::try_from(KEPT_RELEASES).unwrap_or(i64::MAX);
    let pruned: Vec<String> = rows(
        conn,
        sql::RELEASES_TO_PRUNE,
        params![app, keep],
        |(id,): (String,)| Ok(id),
    )?;
    let mut gone = Vec::with_capacity(pruned.len());
    for release in &pruned {
        delete_release(conn, release)?;
        gone.push(parse(release, "release id")?);
    }
    Ok(gone)
}

/// Removes a release's rows, arguments first.
fn delete_release(conn: &Connection, id: &str) -> Result<(), DbError> {
    conn.execute(sql::DELETE_RELEASE_ARGS, [id])?;
    conn.execute(sql::DELETE_RELEASE, [id])?;
    Ok(())
}

impl Database {
    /// Adds a release outside any deployment. Only tests do this: a real
    /// release comes with the build that made it ([`Self::release_built`]).
    #[cfg(test)]
    pub(crate) async fn add_release(
        &self,
        actor: &Actor,
        id: ReleaseId,
        app_id: AppId,
        start: &StartCommand,
    ) -> Result<Release, DbError> {
        check_args(start)?;
        let (actor, start, now) = (actor.clone(), start.clone(), now_unix_ms());
        self.write(move |conn| {
            change(conn, &actor, "release.add", now, |tx| {
                let app = app_id.to_string();
                let owner = find(tx, sql::APP, [&app], workload::app, "app")?;
                let added = insert_release(tx, id, app_id, start, now)?;
                Ok((added, target(owner.name.as_str(), &id)))
            })
        })
        .await
    }

    /// The release with `id`, if there is one.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] for a row that does not decode, and the errors
    /// of reading.
    pub async fn release(&self, id: ReleaseId) -> Result<Option<Release>, DbError> {
        self.read(move |conn| match find_release(conn, id) {
            Ok(found) => Ok(Some(found)),
            Err(DbError::NotFound { .. }) => Ok(None),
            Err(error) => Err(error),
        })
        .await
    }

    /// The releases an app keeps, newest first, and the one live now, read
    /// together.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown app, [`DbError::Corrupt`] for a
    /// row that does not decode, and the errors of reading.
    pub async fn releases_and_live(
        &self,
        app_id: AppId,
    ) -> Result<(Vec<Release>, Option<ReleaseId>), DbError> {
        self.read(move |conn| {
            let snapshot = conn.unchecked_transaction()?;
            let app = app_id.to_string();
            find(&snapshot, sql::APP, [&app], workload::app, "app")?;
            let found = rows(&snapshot, sql::RELEASES, [&app], Ok::<ReleaseRow, DbError>)?;
            let releases = found
                .into_iter()
                .map(|row| release(&snapshot, row))
                .collect::<Result<Vec<_>, _>>()?;
            let live = one(
                &snapshot,
                sql::LIVE_RELEASE_OF,
                [&app],
                |(id,): (String,)| parse(&id, "instance release id"),
            )?;
            Ok((releases, live))
        })
        .await
    }

    /// The deleted apps whose units, data, user and directories are still
    /// to be removed, oldest first.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] for a row that does not decode, and the errors
    /// of reading.
    pub async fn app_cleanups(&self) -> Result<Vec<AppCleanup>, DbError> {
        self.read(|conn| {
            rows(
                conn,
                sql::APP_CLEANUPS,
                [],
                |(name, server): (String, Option<String>)| {
                    Ok(AppCleanup {
                        name: parse(&name, "app cleanup name")?,
                        server_id: server
                            .map(|id| parse(&id, "app cleanup server"))
                            .transpose()?,
                    })
                },
            )
        })
        .await
    }

    /// Records that everything of the deleted app `name` is gone, so the
    /// name may be taken again.
    ///
    /// # Errors
    ///
    /// The errors of writing.
    pub async fn finish_app_cleanup(
        &self,
        actor: &Actor,
        name: &rakitra_core::AppName,
    ) -> Result<(), DbError> {
        let (actor, name, now) = (actor.clone(), name.clone(), now_unix_ms());
        self.write(move |conn| {
            change(conn, &actor, "app.cleanup", now, |tx| {
                tx.execute(sql::DELETE_CLEANUP_PORTS, [name.as_str()])?;
                tx.execute(sql::DELETE_APP_CLEANUP, [name.as_str()])?;
                Ok(((), name.to_string()))
            })
        })
        .await
    }

    /// The releases an app keeps, newest first.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown app, [`DbError::Corrupt`] for a
    /// row that does not decode, and the errors of reading.
    pub async fn releases(&self, app_id: AppId) -> Result<Vec<Release>, DbError> {
        self.read(move |conn| {
            let snapshot = conn.unchecked_transaction()?;
            let app = app_id.to_string();
            find(&snapshot, sql::APP, [&app], workload::app, "app")?;
            let found = rows(&snapshot, sql::RELEASES, [&app], Ok::<ReleaseRow, DbError>)?;
            found
                .into_iter()
                .map(|row| release(&snapshot, row))
                .collect()
        })
        .await
    }

    /// Asks for a deployment, which waits in the app's queue.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown app, a release that is not the
    /// app's, or a `git` deployment of an app without a Git source
    /// (`what` is `"git source"`), [`DbError::Invalid`] for a rollback
    /// without a release or to one that was never live, or another kind
    /// with a release, [`DbError::Full`] when 10 deployments already wait,
    /// and the errors of writing.
    pub async fn queue_deployment(
        &self,
        actor: &Actor,
        app_id: AppId,
        kind: DeploymentKind,
        release_id: Option<ReleaseId>,
    ) -> Result<Deployment, DbError> {
        self.queue(actor, app_id, kind, release_id, None, false)
            .await
    }

    /// Asks for a deployment of a container app from its registry: of
    /// `image`, which the app keeps from now on, or of the image it has.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown app, [`DbError::Invalid`] for an
    /// app that is not a container app, [`DbError::Full`] when 10
    /// deployments already wait, and the errors of writing.
    pub async fn queue_image_deployment(
        &self,
        actor: &Actor,
        app_id: AppId,
        image: Option<ImageRef>,
    ) -> Result<Deployment, DbError> {
        self.queue(actor, app_id, DeploymentKind::Image, None, image, false)
            .await
    }

    /// [`Database::queue_deployment`], and, when `receiving`, the
    /// deployment's upload marked as still being received, in the same
    /// transaction.
    pub(crate) async fn queue(
        &self,
        actor: &Actor,
        app_id: AppId,
        kind: DeploymentKind,
        release_id: Option<ReleaseId>,
        image: Option<ImageRef>,
        receiving: bool,
    ) -> Result<Deployment, DbError> {
        if (kind == DeploymentKind::Rollback) != release_id.is_some() {
            return Err(DbError::Invalid {
                what: "deployment",
                rule: "a rollback names its release, and only a rollback does",
            });
        }
        let mut queued = Deployment {
            id: DeploymentId::generate(),
            app_id,
            release_id,
            kind,
            image: None,
            state: DeploymentState::Queued,
            failure: None,
            actor: actor.name.clone(),
            created_at_unix_ms: now_unix_ms(),
            finished_at_unix_ms: None,
        };
        let actor = actor.clone();
        self.write(move |conn| {
            let now = queued.created_at_unix_ms;
            change(conn, &actor, "deployment.create", now, |tx| {
                let app = app_id.to_string();
                let owner = find(tx, sql::APP, [&app], workload::app, "app")?;
                match (owner.runtime.container(), kind) {
                    (Some(container), DeploymentKind::Upload | DeploymentKind::Git) => {
                        if container.image.is_some() {
                            return Err(DbError::ContainerApp);
                        }
                    }
                    (Some(container), DeploymentKind::Image) => {
                        // An app built from its source stays that way: its
                        // Git pushes would be refused once it had an image.
                        let Some(current) = &container.image else {
                            return Err(DbError::BuiltFromSource);
                        };
                        if let Some(image) = &image {
                            let row = params![app, image.as_str()];
                            tx.execute(sql::SET_APP_IMAGE, row)?;
                        }
                        queued.image = Some(image.unwrap_or_else(|| current.clone()));
                    }
                    (None, DeploymentKind::Image) => {
                        return Err(DbError::Invalid {
                            what: "deployment",
                            rule: "only a container app is deployed from an image",
                        });
                    }
                    (_, DeploymentKind::Rollback) | (None, _) => {}
                }
                if kind == DeploymentKind::Git && find_git_source(tx, &app)?.is_none() {
                    return Err(DbError::NotFound { what: "git source" });
                }
                if let Some(release_id) = release_id {
                    let named = find_release(tx, release_id)?;
                    if named.app_id != app_id {
                        return Err(DbError::NotFound { what: "release" });
                    }
                    if named.live_at_unix_ms.is_none() {
                        return Err(DbError::Invalid {
                            what: "deployment",
                            rule: "a rollback goes back to a release that was live",
                        });
                    }
                }
                let waiting: i64 = tx.query_row(sql::QUEUED_COUNT, [&app], |row| row.get(0))?;
                if usize::try_from(waiting).unwrap_or(usize::MAX) >= MAX_QUEUED_DEPLOYMENTS {
                    return Err(DbError::Full {
                        what: "app",
                        of: "queued deployments",
                        max: MAX_QUEUED_DEPLOYMENTS,
                    });
                }
                let id = queued.id.to_string();
                let release = release_id.map(|id| id.to_string());
                let image = queued.image.as_ref().map(ImageRef::as_str);
                let row = params![id, app, release, kind.as_str(), queued.actor, now, image];
                tx.execute(sql::INSERT_DEPLOYMENT, row)?;
                if receiving {
                    tx.execute(sql::INSERT_RECEIVING_UPLOAD, [&id])?;
                }
                let target = target(owner.name.as_str(), &queued.id);
                Ok((queued, target))
            })
        })
        .await
    }

    /// The deployment with `id`, if there is one.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] for a row that does not decode, and the errors
    /// of reading.
    pub async fn deployment(&self, id: DeploymentId) -> Result<Option<Deployment>, DbError> {
        self.read(move |conn| one(conn, sql::DEPLOYMENT, [id.to_string()], deployment))
            .await
    }

    /// An app's deployments, newest first: at most `limit` (1 to
    /// [`MAX_DEPLOYMENT_PAGE`]) older than `before`, or the newest.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown app, [`DbError::Invalid`] for a
    /// limit out of range, and the errors of reading.
    pub async fn deployments(
        &self,
        app_id: AppId,
        before: Option<DeploymentId>,
        limit: u16,
    ) -> Result<Vec<Deployment>, DbError> {
        if limit == 0 || limit > MAX_DEPLOYMENT_PAGE {
            return Err(DbError::Invalid {
                what: "limit",
                rule: "must be 1 to 100",
            });
        }
        self.read(move |conn| {
            let snapshot = conn.unchecked_transaction()?;
            let app = app_id.to_string();
            find(&snapshot, sql::APP, [&app], workload::app, "app")?;
            // Every id sorts below "g", which no id holds.
            let before = before.map_or_else(|| "g".to_owned(), |id| id.to_string());
            let page = params![app, before, i64::from(limit)];
            rows(&snapshot, sql::DEPLOYMENTS, page, deployment)
        })
        .await
    }

    /// Takes the oldest queued deployment of an app to work on, unless
    /// another one is at work: a rollback starts, anything else builds.
    ///
    /// # Errors
    ///
    /// The errors of writing.
    pub async fn take_queued_deployment(
        &self,
        app_id: AppId,
    ) -> Result<Option<Deployment>, DbError> {
        self.write(move |conn| {
            let tx = conn.transaction()?;
            let app = app_id.to_string();
            let busy = rows(&tx, sql::DEPLOYMENT_AT_WORK, [&app], |(busy,): (bool,)| {
                Ok(busy)
            })?;
            if busy == [true] {
                return Ok(None);
            }
            let Some(mut next) = one(&tx, sql::NEXT_QUEUED, [&app], deployment)? else {
                return Ok(None);
            };
            next.state = match next.kind {
                DeploymentKind::Rollback => DeploymentState::Starting,
                DeploymentKind::Upload | DeploymentKind::Git | DeploymentKind::Image => {
                    DeploymentState::Building
                }
            };
            let row = params![next.id.to_string(), next.state.as_str()];
            tx.execute(sql::SET_DEPLOYMENT_STATE, row)?;
            tx.commit()?;
            Ok(Some(next))
        })
        .await
    }

    /// Stores the release a building deployment built and moves the
    /// deployment on to starting, in one transaction: a release is never
    /// stored without the deployment that will run it.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown deployment, [`DbError::Invalid`]
    /// for one that is not building or for more than 64 arguments,
    /// [`DbError::Duplicate`] for a taken release id, and the errors of
    /// writing.
    pub async fn release_built(
        &self,
        actor: &Actor,
        id: DeploymentId,
        release_id: ReleaseId,
        start: &StartCommand,
        health: Option<&HealthPath>,
    ) -> Result<(Deployment, Release), DbError> {
        check_args(start)?;
        let (actor, start, now) = (actor.clone(), start.clone(), now_unix_ms());
        let health = health.cloned();
        self.write(move |conn| {
            change(conn, &actor, "release.add", now, |tx| {
                let mut found = find_deployment(tx, id)?;
                if found.state != DeploymentState::Building || found.kind == DeploymentKind::Image {
                    return Err(DbError::Invalid {
                        what: "deployment",
                        rule: "only a building deployment gets a built release",
                    });
                }
                let added = insert_release(tx, release_id, found.app_id, start, now)?;
                if let Some(path) = health {
                    tx.execute(
                        sql::INSERT_RELEASE_HEALTH,
                        params![release_id.to_string(), path.as_str()],
                    )?;
                }
                tx.execute(
                    sql::RELEASE_BUILT,
                    params![id.to_string(), release_id.to_string()],
                )?;
                found.release_id = Some(release_id);
                found.state = DeploymentState::Starting;
                let target = format!("{}, release {release_id}", deployment_target(tx, &found)?);
                Ok(((found, added), target))
            })
        })
        .await
    }

    /// Stores the release of an image, pulled or built, and moves its
    /// deployment on to starting, in one transaction.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown deployment, [`DbError::Invalid`]
    /// for one that is not a building deployment of a container app of one
    /// image, [`DbError::Duplicate`] for a taken release id, and the errors
    /// of writing.
    pub async fn release_image_built(
        &self,
        actor: &Actor,
        id: DeploymentId,
        release_id: ReleaseId,
        image: &PinnedImage,
    ) -> Result<(Deployment, Release), DbError> {
        let run = ReleaseRun::Image(image.clone());
        let stored = image.as_str().to_owned();
        self.release_container_built(actor, id, release_id, run, stored)
            .await
    }

    /// [`Database::release_image_built`] for the services of a Compose app.
    ///
    /// # Errors
    ///
    /// As there, for a deployment of a Compose app.
    pub async fn release_services_built(
        &self,
        actor: &Actor,
        id: DeploymentId,
        release_id: ReleaseId,
        services: &Services<PinnedImage>,
    ) -> Result<(Deployment, Release), DbError> {
        let stored = serde_json::to_string(services).map_err(|_| DbError::Invalid {
            what: "release",
            rule: "its services cannot be written",
        })?;
        let run = ReleaseRun::Services(services.clone());
        self.release_container_built(actor, id, release_id, run, stored)
            .await
    }

    /// Stores the release of a container app: `run`, written as `stored`.
    async fn release_container_built(
        &self,
        actor: &Actor,
        id: DeploymentId,
        release_id: ReleaseId,
        run: ReleaseRun,
        stored: String,
    ) -> Result<(Deployment, Release), DbError> {
        let (actor, now) = (actor.clone(), now_unix_ms());
        self.write(move |conn| {
            change(conn, &actor, "release.add", now, |tx| {
                let mut found = find_deployment(tx, id)?;
                // An image is pulled for an image deployment, or built from
                // the source of an upload or Git one (ADR 0045).
                let app = found.app_id.to_string();
                let owner = find(tx, sql::APP, [&app], workload::app, "app")?;
                if found.state != DeploymentState::Building
                    || found.kind == DeploymentKind::Rollback
                    || owner.runtime.container().is_none_or(|container| {
                        container.compose != matches!(run, ReleaseRun::Services(_))
                    })
                {
                    return Err(DbError::Invalid {
                        what: "deployment",
                        rule: "only a building deployment of a container app gets its images",
                    });
                }
                let start = StartCommand {
                    program: StartProgram::Release(parse(IMAGE_PROGRAM, "image program")?),
                    args: Vec::new(),
                };
                let mut added = insert_release(tx, release_id, found.app_id, start, now)?;
                let key = release_id.to_string();
                let insert = match run {
                    ReleaseRun::Services(_) => sql::INSERT_COMPOSE_RELEASE,
                    _ => sql::INSERT_IMAGE_RELEASE,
                };
                tx.execute(insert, params![key, stored])?;
                added.run = run;
                tx.execute(sql::RELEASE_BUILT, params![id.to_string(), key])?;
                found.release_id = Some(release_id);
                found.state = DeploymentState::Starting;
                let target = format!("{}, release {release_id}", deployment_target(tx, &found)?);
                Ok(((found, added), target))
            })
        })
        .await
    }

    /// Stores the static release a building deployment built, with the
    /// folder of the source it serves, and moves the deployment on to
    /// starting: the release is never stored without its deployment.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown deployment, [`DbError::Invalid`]
    /// for one that is not building, [`DbError::Duplicate`] for a taken
    /// release id, and the errors of writing.
    pub async fn site_built(
        &self,
        actor: &Actor,
        id: DeploymentId,
        release_id: ReleaseId,
        dir: Option<ReleasePath>,
    ) -> Result<(Deployment, Release), DbError> {
        let (actor, now) = (actor.clone(), now_unix_ms());
        self.write(move |conn| {
            change(conn, &actor, "release.add", now, |tx| {
                let mut found = find_deployment(tx, id)?;
                if found.state != DeploymentState::Building {
                    return Err(DbError::Invalid {
                        what: "deployment",
                        rule: "only a building deployment gets a built release",
                    });
                }
                let start = StartCommand {
                    program: StartProgram::Release(parse(SITE_PROGRAM, "site program")?),
                    args: Vec::new(),
                };
                let added = insert_release(tx, release_id, found.app_id, start, now)?;
                let key = release_id.to_string();
                let dir = dir.as_ref().map(ReleasePath::as_str);
                tx.execute(sql::INSERT_SITE_RELEASE, params![key, dir])?;
                tx.execute(sql::RELEASE_BUILT, params![id.to_string(), key])?;
                found.release_id = Some(release_id);
                found.state = DeploymentState::Starting;
                let target = format!("{}, release {release_id}", deployment_target(tx, &found)?);
                Ok(((found, added), target))
            })
        })
        .await
    }

    /// Switches the app of a starting deployment to its static release: the
    /// live instance leaves the table, the site takes its place, and
    /// retention runs, all in one transaction.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown deployment, [`DbError::Invalid`]
    /// for one that is not starting or whose release is not a static site,
    /// and the errors of writing.
    pub async fn go_live_site(&self, actor: &Actor, id: DeploymentId) -> Result<SiteLive, DbError> {
        let (actor, now) = (actor.clone(), now_unix_ms());
        self.write(move |conn| {
            change(conn, &actor, "deployment.live", now, |tx| {
                let mut found = find_deployment(tx, id)?;
                let (DeploymentState::Starting, Some(release_id)) = (found.state, found.release_id)
                else {
                    return Err(DbError::Invalid {
                        what: "deployment",
                        rule: "only a starting deployment with a release goes live",
                    });
                };
                let key = release_id.to_string();
                if one(
                    tx,
                    sql::SITE_RELEASE_DIR,
                    [&key],
                    |row: (Option<String>,)| Ok(row.0),
                )?
                .is_none()
                {
                    return Err(DbError::Invalid {
                        what: "deployment",
                        rule: "the release is not a static site",
                    });
                }
                if app_instance(tx, found.app_id, InstanceRole::Next)?.is_some() {
                    return Err(DbError::Invalid {
                        what: "deployment",
                        rule: "a static site has no next instance",
                    });
                }
                let replaced = app_instance(tx, found.app_id, InstanceRole::Live)?;
                if let Some(old) = &replaced {
                    tx.execute(sql::DELETE_INSTANCE, [i64::from(old.port.get())])?;
                }
                let app = found.app_id.to_string();
                tx.execute(sql::SET_SITE, params![app, key, now])?;
                tx.execute(sql::RELEASE_WENT_LIVE, params![key, now])?;
                let row = params![id.to_string(), DeploymentState::Switching.as_str()];
                tx.execute(sql::SET_DEPLOYMENT_STATE, row)?;
                found.state = DeploymentState::Switching;
                let pruned = prune_releases(tx, found.app_id)?;
                let target = format!("{}, release {release_id}", deployment_target(tx, &found)?);
                Ok((
                    SiteLive {
                        deployment: found,
                        replaced,
                        pruned,
                    },
                    target,
                ))
            })
        })
        .await
    }

    /// The release an app's static site serves now, if it has one.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] for an id that does not decode, and the errors
    /// of reading.
    pub async fn app_site(&self, app_id: AppId) -> Result<Option<ReleaseId>, DbError> {
        self.read(move |conn| {
            one(
                conn,
                sql::APP_SITE,
                [app_id.to_string()],
                |row: (String,)| parse(&row.0, "site release id"),
            )
        })
        .await
    }

    /// Whether a release is a static site, and the folder of the source it
    /// serves: `None` for a program, `Some(None)` for the source itself.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] for a folder that does not decode, and the
    /// errors of reading.
    pub async fn site_dir(&self, id: ReleaseId) -> Result<Option<Option<ReleasePath>>, DbError> {
        self.read(move |conn| {
            one(
                conn,
                sql::SITE_RELEASE_DIR,
                [id.to_string()],
                |row: (Option<String>,)| row.0.map(|dir| parse(&dir, "site directory")).transpose(),
            )
        })
        .await
    }

    /// The path of release `id`'s HTTP health check, or `None` when a
    /// connection is enough, or for a release that is not there.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] for a path that does not decode, and the errors
    /// of reading.
    pub async fn release_health(&self, id: ReleaseId) -> Result<Option<HealthPath>, DbError> {
        self.read(move |conn| {
            one(
                conn,
                sql::RELEASE_HEALTH,
                [id.to_string()],
                |row: (String,)| parse(&row.0, "health check path"),
            )
        })
        .await
    }

    /// The ids of every static release, whose files the server keeps.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] for an id that does not decode, and the errors
    /// of reading.
    pub async fn site_release_ids(&self) -> Result<Vec<ReleaseId>, DbError> {
        self.read(move |conn| {
            rows(conn, sql::SITE_RELEASE_IDS, [], |row: (String,)| {
                parse(&row.0, "site release id")
            })
        })
        .await
    }

    /// The deployments in `state`, oldest first.
    ///
    /// # Errors
    ///
    /// The errors of reading.
    pub async fn deployments_in(&self, state: DeploymentState) -> Result<Vec<Deployment>, DbError> {
        self.read(move |conn| rows(conn, sql::DEPLOYMENTS_IN, [state.as_str()], deployment))
            .await
    }

    /// Gives a starting deployment its next instance, on the lowest free
    /// port.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown deployment, [`DbError::Invalid`]
    /// for one that is not starting, has no release, or whose app already
    /// has a next instance, [`DbError::Full`] when every port is taken, and
    /// the errors of writing.
    pub async fn open_next_instance(&self, id: DeploymentId) -> Result<Instance, DbError> {
        self.write(move |conn| {
            let tx = conn.transaction()?;
            let found = find_deployment(&tx, id)?;
            let (DeploymentState::Starting, Some(release_id)) = (found.state, found.release_id)
            else {
                return Err(DbError::Invalid {
                    what: "deployment",
                    rule: "only a starting deployment with a release gets an instance",
                });
            };
            if app_instance(&tx, found.app_id, InstanceRole::Next)?.is_some() {
                return Err(DbError::Invalid {
                    what: "deployment",
                    rule: "the app already has a next instance",
                });
            }
            let port: Option<i64> = tx
                .query_row(sql::FREE_PORT, [], |row| row.get(0))
                .optional()?;
            let port = port.ok_or(DbError::Full {
                what: "server",
                of: "app ports",
                max: 10_000,
            })?;
            let created = now_unix_ms();
            let app = found.app_id.to_string();
            let role = InstanceRole::Next.as_str();
            let row = params![port, app, release_id.to_string(), role, created];
            tx.execute(sql::INSERT_INSTANCE, row)?;
            let opened = instance((port, app, release_id.to_string(), role.to_owned(), created))?;
            tx.commit()?;
            Ok(opened)
        })
        .await
    }

    /// Switches a starting deployment's app over, in one transaction: its
    /// next instance becomes the live one, the old live instance leaves the
    /// table, its release is marked live, and releases beyond the
    /// [`KEPT_RELEASES`] last to have gone live are pruned.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown deployment, [`DbError::Invalid`]
    /// for one that is not starting or has no next instance, and the
    /// errors of writing.
    pub async fn go_live(&self, actor: &Actor, id: DeploymentId) -> Result<WentLive, DbError> {
        let (actor, now) = (actor.clone(), now_unix_ms());
        self.write(move |conn| {
            change(conn, &actor, "deployment.live", now, |tx| {
                let mut found = find_deployment(tx, id)?;
                let next = app_instance(tx, found.app_id, InstanceRole::Next)?;
                let (DeploymentState::Starting, Some(release_id), Some(mut next)) =
                    (found.state, found.release_id, next)
                else {
                    return Err(DbError::Invalid {
                        what: "deployment",
                        rule: "only a starting deployment with a next instance goes live",
                    });
                };
                if next.release_id != release_id {
                    return Err(DbError::Invalid {
                        what: "deployment",
                        rule: "the next instance runs another release",
                    });
                }
                let replaced = app_instance(tx, found.app_id, InstanceRole::Live)?;
                if let Some(old) = &replaced {
                    tx.execute(sql::DELETE_INSTANCE, [i64::from(old.port.get())])?;
                }
                tx.execute(sql::DELETE_SITE, [found.app_id.to_string()])?;
                let port = i64::from(next.port.get());
                tx.execute(
                    sql::SET_INSTANCE_ROLE,
                    params![port, InstanceRole::Live.as_str()],
                )?;
                next.role = InstanceRole::Live;
                let key = release_id.to_string();
                tx.execute(sql::RELEASE_WENT_LIVE, params![key, now])?;
                let row = params![id.to_string(), DeploymentState::Switching.as_str()];
                tx.execute(sql::SET_DEPLOYMENT_STATE, row)?;
                found.state = DeploymentState::Switching;
                let gone = prune_releases(tx, found.app_id)?;
                let target = format!("{}, release {release_id}", deployment_target(tx, &found)?);
                let outcome = WentLive {
                    deployment: found,
                    live: next,
                    replaced,
                    pruned: gone,
                };
                Ok((outcome, target))
            })
        })
        .await
    }

    /// Marks a switching deployment live, once the proxy follows the switch
    /// and what it replaced has stopped (ADR 0021). The switch itself is in
    /// the audit log already.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown deployment, [`DbError::Invalid`]
    /// for one that is not switching, and the errors of writing.
    pub async fn finish_switch(&self, id: DeploymentId) -> Result<Deployment, DbError> {
        let now = now_unix_ms();
        self.write(move |conn| {
            let tx = conn.transaction()?;
            let mut found = find_deployment(&tx, id)?;
            if found.state != DeploymentState::Switching {
                return Err(DbError::Invalid {
                    what: "deployment",
                    rule: "only a switching deployment finishes its switch",
                });
            }
            let live = DeploymentState::Live.as_str();
            let row = params![id.to_string(), live, None::<String>, now];
            tx.execute(sql::FINISH_DEPLOYMENT, row)?;
            found.state = DeploymentState::Live;
            found.finished_at_unix_ms = Some(now);
            tx.commit()?;
            Ok(found)
        })
        .await
    }

    /// Fails a deployment that is at work: its next instance leaves the
    /// table, and its release too when it never went live and was built
    /// for it.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown deployment, [`DbError::Invalid`]
    /// for one that already ended or still waits, and the errors of writing.
    pub async fn fail_deployment(
        &self,
        actor: &Actor,
        id: DeploymentId,
        failure: DeploymentFailure,
    ) -> Result<Failed, DbError> {
        let (actor, now) = (actor.clone(), now_unix_ms());
        self.write(move |conn| {
            change(conn, &actor, "deployment.fail", now, |tx| {
                let mut found = find_deployment(tx, id)?;
                // A switching deployment only goes on to live: the database
                // serves its release already, and the proxy may too.
                if !matches!(
                    found.state,
                    DeploymentState::Building | DeploymentState::Starting
                ) {
                    return Err(DbError::Invalid {
                        what: "deployment",
                        rule: "only a deployment at work can fail",
                    });
                }
                let next = app_instance(tx, found.app_id, InstanceRole::Next)?;
                if let Some(next) = &next {
                    tx.execute(sql::DELETE_INSTANCE, [i64::from(next.port.get())])?;
                }
                let mut pruned = None;
                if let Some(release_id) = found.release_id
                    && found.kind != DeploymentKind::Rollback
                    && find_release(tx, release_id)?.live_at_unix_ms.is_none()
                {
                    tx.execute(sql::FORGET_DEPLOYMENT_RELEASE, [id.to_string()])?;
                    delete_release(tx, &release_id.to_string())?;
                    found.release_id = None;
                    pruned = Some(release_id);
                }
                let failed = DeploymentState::Failed.as_str();
                let row = params![id.to_string(), failed, failure.as_str(), now];
                tx.execute(sql::FINISH_DEPLOYMENT, row)?;
                found.state = DeploymentState::Failed;
                found.failure = Some(failure);
                found.finished_at_unix_ms = Some(now);
                let target = format!("{}: {}", deployment_target(tx, &found)?, failure.as_str());
                let outcome = Failed {
                    deployment: found,
                    next,
                    pruned,
                };
                Ok((outcome, target))
            })
        })
        .await
    }

    /// Puts a deployment in `state`, finished now when that ends it, as
    /// nothing but a crash or another process could: for tests of code that
    /// meets such a deployment. Only with the `testing` feature, which a
    /// release build never has.
    ///
    /// # Errors
    ///
    /// The errors of writing.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub async fn force_deployment_state(
        &self,
        id: DeploymentId,
        state: DeploymentState,
    ) -> Result<(), DbError> {
        self.write(move |conn| {
            conn.execute(
                "UPDATE deployments SET state = ?2, \
                 finished_at = CASE WHEN ?2 IN ('live', 'failed') THEN ?3 END WHERE id = ?1",
                params![id.to_string(), state.as_str(), now_unix_ms()],
            )?;
            Ok(())
        })
        .await
    }

    /// Every instance, by port.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] for a row that does not decode, and the errors
    /// of reading.
    pub async fn instances(&self) -> Result<Vec<Instance>, DbError> {
        self.read(|conn| rows(conn, sql::INSTANCES, [], instance))
            .await
    }

    /// Every domain with the port of its app's live instance, by host,
    /// each hostname before the wildcard over it. An app's `next` instance
    /// is not served yet.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] for a row that does not decode, and the errors
    /// of reading.
    pub async fn served_domains(&self) -> Result<Vec<ServedDomain>, DbError> {
        self.read(|conn| rows(conn, sql::SERVED_DOMAINS, [], served))
            .await
    }
}
