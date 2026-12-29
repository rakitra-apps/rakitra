//! Carries out the requests that change the system (ADR 0010).
//!
//! Every path, user name and unit name is built here from an app's typed
//! name and port, never taken from `rakitrad`. The places are fixed; only
//! tests move them into a temporary directory.

use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Write as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use rakitra_core::{AppName, LEVEL_FILE};
use rakitra_ipc::PROTOCOL_VERSION;
use rakitra_ipc::helper::{DATABASE_DUMPS_DIR, HelperFailure, HelperRequest, HelperResponse};
use tracing::warn;

use crate::app_dirs::{self, Ids};
use crate::connections;
use crate::hardening::{self, HostPaths};
use crate::manager::{Init, ServiceManager as _};
use crate::runner::{DOCKER, PODMAN, PSQL, RunError, Runner};
use crate::{
    build, build_log, containers, database_dumps, database_restores, databases, env_file, fetch,
    git_auth, image_build, inventory, logs, manage, openrc, site, subids, unit, usage, users,
};

/// Where the helper reads and writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Paths {
    /// Where `OpenRC` keeps its scripts, `/etc/init.d`.
    pub(crate) init_d: PathBuf,
    /// Where the specs `rakitra-run` reads are written, `/etc/rakitra/run`.
    pub(crate) run_specs: PathBuf,
    /// The runlevel `OpenRC` starts instances from at boot.
    pub(crate) runlevel: PathBuf,
    /// Every runlevel, `/etc/runlevels`.
    pub(crate) runlevels: PathBuf,
    /// Where `OpenRC` marks what runs, `/run/openrc`.
    pub(crate) openrc_state: PathBuf,
    /// The parent of the cgroups `rakitra-run` makes, `/sys/fs/cgroup/rakitra`.
    pub(crate) cgroup: PathBuf,
    /// Where the logs of `OpenRC` apps are written, `/var/log/rakitra`.
    pub(crate) log_dir: PathBuf,
    /// Where processes are listed, `/proc`.
    pub(crate) proc: PathBuf,
    /// The file that allows a degraded `rakitra-run`.
    pub(crate) degraded_flag: PathBuf,
    /// `PostgreSQL`'s client, `/usr/bin/psql`.
    pub(crate) psql: PathBuf,
    /// The user database, `/etc/passwd`.
    pub(crate) passwd: PathBuf,
    /// The subordinate user IDs of the users, `/etc/subuid`.
    pub(crate) subuid: PathBuf,
    /// The subordinate group IDs of the users, `/etc/subgid`.
    pub(crate) subgid: PathBuf,
    /// Where systemd units are written, `/etc/systemd/system`.
    pub(crate) units: PathBuf,
    /// Where env files are installed, `/etc/rakitra/env`, root `0700`.
    pub(crate) env: PathBuf,
    /// Where `rakitrad` stages env files: one of its own directories.
    pub(crate) env_staging: PathBuf,
    /// Where apps keep their data, `/var/lib/rakitra-apps`. systemd creates
    /// each app's directory from the unit's `StateDirectory=`.
    pub(crate) app_data: PathBuf,
    /// `rakitrad`'s app directories, `/srv/rakitra/apps`, where it puts the
    /// source of each build. The helper makes each app's directory when it
    /// makes the app's user, closed to every other app.
    pub(crate) apps: PathBuf,
    /// The toolchains, `/srv/rakitra/toolchains`.
    pub(crate) toolchains: PathBuf,
    /// The build directories, `/var/cache/rakitra-build`. The helper makes
    /// each app's when it makes the app's user.
    pub(crate) build_cache: PathBuf,
    /// Where the credentials of a clone are written for systemd to read,
    /// `/run/rakitra-helper/git`: root's, as is its parent.
    pub(crate) git_auth: PathBuf,
    /// Where the files of static sites are published for the proxy,
    /// `/srv/rakitra/sites`.
    pub(crate) sites: PathBuf,
    /// Where dumps of databases are written for `rakitrad`.
    pub(crate) dumps: PathBuf,
    /// The group database, `/etc/group`, which names the proxy's group.
    pub(crate) group: PathBuf,
    /// The files of the host hardening (ADR 0024).
    pub(crate) host: HostPaths,
    /// Where the rules of connections between apps and their state are,
    /// `/etc/rakitra`.
    pub(crate) connections: PathBuf,
    /// The `podman` program, looked for before a container app is set up.
    pub(crate) podman: PathBuf,
    /// Where the files of the secrets and configs of containers are written,
    /// `/run/rakitra/items`, in memory.
    pub(crate) items: PathBuf,
    /// The `docker` program, looked for before a Docker app is set up.
    pub(crate) docker: PathBuf,
    /// Where the runtime state of container apps lives, made by systemd.
    pub(crate) container_run: PathBuf,
    /// The server management level (ADR 0048), [`LEVEL_FILE`].
    pub(crate) level: PathBuf,
}

impl Paths {
    /// The real places, with `rakitrad`'s staging directory.
    pub(crate) fn system(env_staging: PathBuf) -> Self {
        Self {
            init_d: PathBuf::from(openrc::INIT_DIR),
            run_specs: PathBuf::from(openrc::SPEC_DIR),
            runlevel: PathBuf::from(openrc::RUNLEVEL_DIR),
            runlevels: PathBuf::from("/etc/runlevels"),
            openrc_state: PathBuf::from("/run/openrc"),
            cgroup: PathBuf::from(openrc::CGROUP_DIR),
            log_dir: PathBuf::from(openrc::LOG_DIR),
            degraded_flag: PathBuf::from(openrc::DEGRADED_FLAG),
            passwd: PathBuf::from("/etc/passwd"),
            subuid: PathBuf::from("/etc/subuid"),
            subgid: PathBuf::from("/etc/subgid"),
            units: PathBuf::from("/etc/systemd/system"),
            env: PathBuf::from(unit::ENV_DIR),
            env_staging,
            app_data: Path::new("/var/lib").join(unit::STATE_DIR),
            apps: PathBuf::from(unit::APPS_DIR),
            toolchains: PathBuf::from(unit::TOOLCHAINS_DIR),
            build_cache: Path::new("/var/cache").join(build::CACHE_DIR),
            git_auth: PathBuf::from(git_auth::DIR),
            sites: PathBuf::from(site::SITES_DIR),
            dumps: PathBuf::from(DATABASE_DUMPS_DIR),
            group: PathBuf::from("/etc/group"),
            host: HostPaths::system(),
            connections: PathBuf::from("/etc/rakitra"),
            podman: PathBuf::from(PODMAN),
            psql: PathBuf::from(PSQL),
            items: PathBuf::from("/run/rakitra/items"),
            docker: PathBuf::from(DOCKER),
            container_run: Path::new("/run").join(containers::RUN_DIR),
            level: PathBuf::from(LEVEL_FILE),
            proc: PathBuf::from("/proc"),
        }
    }
}

/// What the helper needs to change the system.
#[derive(Debug)]
pub(crate) struct System<R> {
    /// The init system that runs the instances, found when the helper starts.
    pub(crate) init: Init,
    /// Where it reads and writes.
    pub(crate) paths: Paths,
    /// The uid and gid of `rakitrad`. It must own staged env files and the
    /// apps' directories, and reads builds through its group.
    pub(crate) rakitrad: Ids,
    /// The helper's own uid: root, except in tests.
    pub(crate) helper_uid: u32,
    /// Runs `useradd`, `usermod`, `userdel` and `systemctl`.
    pub(crate) runner: R,
    /// Whether a build is running: one at a time on the whole server
    /// (ADR 0012), so a build never takes more than one connection slot.
    pub(crate) building: AtomicBool,
    /// Whether a site is being published or removed: one at a time, so a
    /// publish that `rakitrad` gave up on and asked for again never shares
    /// its copy with the retry.
    pub(crate) publishing: AtomicBool,
    /// Whether subordinate IDs are being handed out: one at a time, so two
    /// users never get the same range.
    pub(crate) allocating: AtomicBool,
    /// How many reads of the journal are running: at most
    /// [`logs::MAX_LOG_READS`], so they never take every connection slot.
    pub(crate) log_reads: AtomicUsize,
    /// The open terminals, shared with what ends them when idle.
    pub(crate) terminals: Arc<manage::Terminals>,
}

/// Why a request was not carried out, with the detail for the helper's log.
#[derive(Debug)]
pub(crate) struct Failure {
    /// What `rakitrad` is told.
    pub(crate) reason: HelperFailure,
    /// What the log says.
    pub(crate) detail: String,
}

impl Failure {
    pub(crate) fn new(reason: HelperFailure, detail: impl Into<String>) -> Self {
        Self {
            reason,
            detail: detail.into(),
        }
    }

    /// A failed file operation on `path`.
    pub(crate) fn io(what: &str, path: &Path, error: &std::io::Error) -> Self {
        Self::new(
            HelperFailure::Io,
            format!("{what} {}: {error}", path.display()),
        )
    }

    /// Turns the error of a file operation on `path` into a failure, for
    /// `map_err`.
    pub(crate) fn io_with<'a>(
        what: &'a str,
        path: &'a Path,
    ) -> impl FnOnce(std::io::Error) -> Self + 'a {
        move |error| Self::io(what, path, &error)
    }

    /// A system program that did not succeed.
    pub(crate) fn run(what: &str, error: &RunError) -> Self {
        let reason = match error {
            RunError::TimedOut => HelperFailure::TimedOut,
            RunError::Spawn(_) | RunError::Exit(_) => HelperFailure::CommandFailed,
        };
        Self::new(reason, format!("{what}: {error}"))
    }
}

/// The name of the Linux user an app runs as.
pub(crate) fn user_name(app: &AppName) -> String {
    format!("rk-{app}")
}

impl<R: Runner> System<R> {
    /// Answers an allowlisted request, carrying it out if it changes the
    /// system.
    pub(crate) async fn answer(&self, request: &HelperRequest) -> HelperResponse {
        match request {
            HelperRequest::Ping => HelperResponse::Pong,
            HelperRequest::Version => HelperResponse::Version {
                version: env!("CARGO_PKG_VERSION").to_owned(),
                protocol: PROTOCOL_VERSION,
            },
            HelperRequest::CreateAppUser { .. }
            | HelperRequest::DeleteAppUser { .. }
            | HelperRequest::AllocateSubIds { .. }
            | HelperRequest::WriteContainerUnit { .. }
            | HelperRequest::WriteDatabaseUnit { .. }
            | HelperRequest::DatabaseService { .. }
            | HelperRequest::RemoveDatabaseUnit { .. }
            | HelperRequest::CreateNativeDatabase { .. }
            | HelperRequest::DropNativeDatabase { .. }
            | HelperRequest::DumpDatabase { .. }
            | HelperRequest::RestoreDatabase { .. }
            | HelperRequest::RemoveDatabaseDump { .. }
            | HelperRequest::WriteUnit { .. }
            | HelperRequest::RemoveUnit { .. }
            | HelperRequest::Service { .. }
            | HelperRequest::InstallEnvFile { .. }
            | HelperRequest::RemoveAppData { .. }
            | HelperRequest::ApplyConnections { .. }
            | HelperRequest::ReadLogs { .. }
            | HelperRequest::AppUsage { .. } => self.answer_apps(request).await,
            HelperRequest::PullImage { .. }
            | HelperRequest::BuildImage { .. }
            | HelperRequest::RemoveImages { .. }
            | HelperRequest::RunBuild { .. }
            | HelperRequest::FetchGit { .. }
            | HelperRequest::PublishSite { .. }
            | HelperRequest::RemoveSite { .. }
            | HelperRequest::PruneSites { .. }
            | HelperRequest::ReadBuildLog { .. } => self.answer_releases(request).await,
            HelperRequest::ServerManagement
            | HelperRequest::LowerServerManagement { .. }
            | HelperRequest::Inventory { .. }
            | HelperRequest::HostUsage
            | HelperRequest::ApplyFirewall { .. }
            | HelperRequest::ConfirmFirewall
            | HelperRequest::Harden { .. }
            | HelperRequest::ListServices { .. }
            | HelperRequest::ControlService { .. }
            | HelperRequest::ServiceLogs { .. } => self.answer_host(request).await,
            HelperRequest::ContainerAction { .. }
            | HelperRequest::CreateContainer { .. }
            | HelperRequest::WriteContainerItem { .. }
            | HelperRequest::ContainerItems { .. }
            | HelperRequest::CreatePod { .. }
            | HelperRequest::OpenTerminal { .. }
            | HelperRequest::ReadTerminal { .. }
            | HelperRequest::WriteTerminal { .. }
            | HelperRequest::CloseTerminal { .. }
            | HelperRequest::InspectContainer { .. }
            | HelperRequest::ContainerUsage { .. }
            | HelperRequest::ContainerLogs { .. } => self.answer_containers(request).await,
            HelperRequest::PullServerImage { .. }
            | HelperRequest::TagServerImage { .. }
            | HelperRequest::PushServerImage { .. }
            | HelperRequest::RemoveServerImage { .. }
            | HelperRequest::CreateVolume { .. }
            | HelperRequest::RemoveVolume { .. }
            | HelperRequest::PruneVolumes { .. }
            | HelperRequest::CreateNetwork { .. }
            | HelperRequest::RemoveNetwork { .. }
            | HelperRequest::PruneNetworks { .. }
            | HelperRequest::PruneServerImages { .. }
            | HelperRequest::BuildServerImage { .. }
            | HelperRequest::RegistryLogin { .. }
            | HelperRequest::RegistryLogout { .. }
            | HelperRequest::Registries => self.answer_resources(request).await,
        }
    }

    /// Answers a request about an app's user, unit or data.
    async fn answer_apps(&self, request: &HelperRequest) -> HelperResponse {
        match request {
            HelperRequest::CreateAppUser { app } => done(match users::create(self, app).await {
                Ok(user) => app_dirs::prepare(self, app, user).await,
                Err(failure) => Err(failure),
            }),
            HelperRequest::DeleteAppUser { app } => done(users::delete(self, app).await),
            HelperRequest::AllocateSubIds { app } => done(subids::allocate(self, app).await),
            HelperRequest::WriteDatabaseUnit { spec } => {
                done(databases::write_unit(self, spec).await)
            }
            HelperRequest::DatabaseService { name, action } => {
                done(databases::service(self, name, *action).await)
            }
            HelperRequest::RemoveDatabaseUnit { name } => {
                done(databases::remove_unit(self, name).await)
            }
            HelperRequest::CreateNativeDatabase { name } => {
                done(databases::create_native(self, name).await)
            }
            HelperRequest::DropNativeDatabase { name } => {
                done(databases::drop_native(self, name).await)
            }
            HelperRequest::DumpDatabase {
                name,
                engine,
                runtime,
            } => done(database_dumps::dump(self, name, *engine, *runtime).await),
            HelperRequest::RestoreDatabase {
                name,
                engine,
                runtime,
            } => done(database_restores::restore(self, name, *engine, *runtime).await),
            HelperRequest::RemoveDatabaseDump { name } => {
                done(database_dumps::remove(self, name).await)
            }
            HelperRequest::WriteContainerUnit { spec } => {
                done(containers::write_unit(self, spec).await)
            }
            HelperRequest::WriteUnit { spec } => done(self.init.write(self, spec).await),
            HelperRequest::RemoveUnit { app, port } => {
                done(self.init.remove(self, app, *port).await)
            }
            HelperRequest::Service { app, port, action } => {
                done({ self.init.service(self, app, *port, *action).await })
            }
            HelperRequest::InstallEnvFile { app } => done(env_file::install(self, app).await),
            HelperRequest::RemoveAppData { app } => {
                done(match build_log::remove(self, app).await {
                    Ok(()) => env_file::remove_app_data(self, app).await,
                    Err(failure) => Err(failure),
                })
            }
            HelperRequest::ApplyConnections { network } => {
                done(connections::apply(self, network).await)
            }
            HelperRequest::ReadLogs { app, after, max } => {
                answered(logs::read(self, app, after.as_ref(), *max).await)
            }
            HelperRequest::AppUsage { app } => answered(usage::app(self, app).await),
            _ => unrouted(),
        }
    }

    /// Answers a request that fetches, builds or publishes what an app runs.
    async fn answer_releases(&self, request: &HelperRequest) -> HelperResponse {
        match request {
            HelperRequest::PullImage {
                app,
                engine,
                image,
                memory,
            } => answered(
                containers::pull(self, app, *engine, image, *memory)
                    .await
                    .map(|digest| HelperResponse::Image { digest }),
            ),
            HelperRequest::BuildImage {
                app,
                engine,
                deployment,
                build,
            } => answered(
                image_build::run(self, app, *engine, *deployment, build)
                    .await
                    .map(|digest| HelperResponse::Image { digest }),
            ),
            HelperRequest::RemoveImages { app, engine, keep } => {
                done({ containers::remove_images(self, app, *engine, keep.as_slice()).await })
            }
            HelperRequest::RunBuild { spec } => done(build::run(self, spec).await),
            HelperRequest::FetchGit { spec } => done(fetch::run(self, spec).await),
            HelperRequest::PublishSite {
                app,
                deployment,
                release,
                dir,
            } => done(site::publish(self, app, deployment, release, dir.as_ref()).await),
            HelperRequest::RemoveSite { release } => done(site::remove(self, release).await),
            HelperRequest::PruneSites { keep } => done(site::prune(self, keep).await),
            HelperRequest::ReadBuildLog {
                app,
                deployment,
                offset,
            } => answered(build_log::read(self, app, *deployment, *offset).await),
            _ => unrouted(),
        }
    }

    /// Answers a request about the server itself and its services.
    async fn answer_host(&self, request: &HelperRequest) -> HelperResponse {
        match request {
            HelperRequest::ServerManagement => inventory::level(self).await,
            HelperRequest::LowerServerManagement { level } => {
                answered(inventory::lower(self, *level).await)
            }
            HelperRequest::Inventory {
                source,
                kind,
                offset,
            } => answered(inventory::list(self, source, *kind, *offset).await),
            HelperRequest::HostUsage => answered(usage::host(self).await),
            HelperRequest::ApplyFirewall { ssh_port } => {
                done({ hardening::apply_firewall(self, *ssh_port).await })
            }
            HelperRequest::ConfirmFirewall => done(hardening::confirm_firewall(self).await),
            HelperRequest::Harden { step } => done(hardening::harden(self, *step).await),
            HelperRequest::ListServices { offset, ceiling } => {
                answered(manage::list_services(self, *offset, *ceiling).await)
            }
            HelperRequest::ControlService {
                name,
                action,
                ceiling,
            } => done(manage::control_service(self, name, *action, *ceiling).await),
            HelperRequest::ServiceLogs {
                name,
                lines,
                ceiling,
            } => answered(manage::service_logs(self, name, *lines, *ceiling).await),
            _ => unrouted(),
        }
    }

    /// Answers a request about the server's containers and pods.
    async fn answer_containers(&self, request: &HelperRequest) -> HelperResponse {
        match request {
            HelperRequest::ContainerAction {
                engine,
                target,
                name,
                action,
                ceiling,
            } => done(manage::act(self, *engine, *target, name, *action, *ceiling).await),
            HelperRequest::CreateContainer {
                engine,
                spec,
                ceiling,
            } => answered(manage::create_container(self, *engine, spec, *ceiling).await),
            HelperRequest::WriteContainerItem {
                engine,
                container,
                item,
                data,
            } => done(manage::write_item(self, *engine, container, item, data).await),
            HelperRequest::ContainerItems {
                engine,
                container,
                items,
            } => answered(manage::items_present(self, *engine, container, items).await),
            HelperRequest::CreatePod { spec, ceiling } => {
                answered(manage::create_pod(self, spec, *ceiling).await)
            }
            HelperRequest::OpenTerminal {
                engine,
                name,
                size,
                ceiling,
            } => answered(manage::open_terminal(self, *engine, name, *size, *ceiling).await),
            HelperRequest::ReadTerminal { session } => {
                answered(manage::read_terminal(self, *session).await)
            }
            HelperRequest::WriteTerminal {
                session,
                data,
                size,
            } => done(manage::write_terminal(self, *session, data, *size).await),
            HelperRequest::CloseTerminal { session } => {
                manage::close_terminal(self, *session).await;
                HelperResponse::Done
            }
            HelperRequest::InspectContainer { engine, name } => {
                answered(manage::inspect(self, *engine, name).await)
            }
            HelperRequest::ContainerUsage { engine, name } => {
                answered(manage::usage(self, *engine, name).await)
            }
            HelperRequest::ContainerLogs {
                engine,
                name,
                lines,
            } => answered(manage::logs(self, *engine, name, *lines).await),
            _ => unrouted(),
        }
    }

    /// Answers a request about images, volumes, networks and registries.
    async fn answer_resources(&self, request: &HelperRequest) -> HelperResponse {
        match request {
            HelperRequest::PullServerImage { engine, image } => {
                answered(manage::pull_image(self, *engine, image).await)
            }
            HelperRequest::TagServerImage {
                engine,
                source,
                target,
            } => answered(manage::tag_image(self, *engine, source, target).await),
            HelperRequest::PushServerImage { engine, image } => {
                answered(manage::push_image(self, *engine, image).await)
            }
            HelperRequest::RemoveServerImage { engine, image } => {
                answered(manage::remove_image(self, *engine, image).await)
            }
            HelperRequest::CreateVolume { engine, name } => {
                answered(manage::create_volume(self, *engine, name).await)
            }
            HelperRequest::RemoveVolume { engine, name } => {
                answered(manage::remove_volume(self, *engine, name).await)
            }
            HelperRequest::PruneVolumes { engine } => {
                answered(manage::prune_volumes(self, *engine).await)
            }
            HelperRequest::CreateNetwork {
                engine,
                name,
                internal,
            } => answered(manage::create_network(self, *engine, name, *internal).await),
            HelperRequest::RemoveNetwork { engine, name } => {
                answered(manage::remove_network(self, *engine, name).await)
            }
            HelperRequest::PruneNetworks { engine } => {
                answered(manage::prune_networks(self, *engine).await)
            }
            HelperRequest::PruneServerImages { engine } => {
                answered(manage::prune_images(self, *engine).await)
            }
            HelperRequest::BuildServerImage {
                engine,
                url,
                branch,
                tag,
            } => answered(manage::build_image(self, *engine, url, branch.as_ref(), tag).await),
            HelperRequest::RegistryLogin {
                registry,
                username,
                password,
            } => answered(manage::registry_login(self, registry, username, password).await),
            HelperRequest::RegistryLogout { registry } => {
                answered(manage::registry_logout(self, registry).await)
            }
            HelperRequest::Registries => answered(manage::registries(self).await),
            _ => unrouted(),
        }
    }
}

/// The answer of a request that changes something and returns nothing.
fn done(outcome: Result<(), Failure>) -> HelperResponse {
    answered(outcome.map(|()| HelperResponse::Done))
}

/// The answer of a request, carried out or not.
fn answered(outcome: Result<HelperResponse, Failure>) -> HelperResponse {
    outcome.unwrap_or_else(|failure| failed(&failure))
}

/// [`System::answer`] sends each request to the function that handles it, so
/// this answer is never given.
fn unrouted() -> HelperResponse {
    failed(&Failure::new(
        HelperFailure::CommandFailed,
        "the request has no handler",
    ))
}

/// The answer to a request that was not carried out.
fn failed(failure: &Failure) -> HelperResponse {
    warn!(reason = ?failure.reason, detail = %failure.detail, "a request failed");
    HelperResponse::Failed {
        reason: failure.reason,
    }
}

/// Runs blocking file work off the async threads.
pub(crate) async fn blocking<T, F>(work: F) -> Result<T, Failure>
where
    F: FnOnce() -> Result<T, Failure> + Send + 'static,
    T: Send + 'static,
{
    match tokio::task::spawn_blocking(work).await {
        Ok(outcome) => outcome,
        // The release build aborts on panic, so only a cancelled runtime
        // ends up here.
        Err(error) => Err(Failure::new(
            HelperFailure::Io,
            format!("file work did not finish: {error}"),
        )),
    }
}

/// Numbers the temporary files of [`replace_file`].
static TEMPORARY: AtomicU64 = AtomicU64::new(0);

/// Writes `bytes` to `dir/name` as [`replace_file`] does.
pub(crate) fn write_atomic(dir: &Path, name: &str, bytes: &[u8], mode: u32) -> Result<(), Failure> {
    replace_file(dir, name, mode, |file, path| {
        file.write_all(bytes)
            .map_err(Failure::io_with("writing", path))
    })
}

/// Replaces `dir/name` so that readers see the old file or the new one,
/// never a part: `fill` writes a new file next to it, which is flushed to
/// disk and then renamed over it. The new file has `mode` from the start.
/// When `fill` fails, the new file is removed and the old one stays.
pub(crate) fn replace_file(
    dir: &Path,
    name: &str,
    mode: u32,
    fill: impl FnOnce(&mut File, &Path) -> Result<(), Failure>,
) -> Result<(), Failure> {
    // Each write has its own temporary file, so writes of the same file at
    // once each rename a whole file: the last one wins, none is cut short.
    let number = TEMPORARY.fetch_add(1, Ordering::Relaxed);
    replace_file_through(dir, name, number, mode, fill)
}

/// [`replace_file`] through the temporary file numbered `number`.
fn replace_file_through(
    dir: &Path,
    name: &str,
    number: u64,
    mode: u32,
    fill: impl FnOnce(&mut File, &Path) -> Result<(), Failure>,
) -> Result<(), Failure> {
    let temporary = dir.join(format!(".{name}.{number}.tmp"));
    let target = dir.join(name);
    // A leftover of the same name can only be from a helper that crashed,
    // and would make create_new fail.
    remove_if_present(&temporary)?;
    let mut created = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(&temporary)
        .map_err(Failure::io_with("creating", &temporary))?;
    let filled = fill(&mut created, &temporary).and_then(|()| {
        created
            .sync_all()
            .map_err(Failure::io_with("flushing", &temporary))
    });
    drop(created);
    let renamed = filled.and_then(|()| {
        std::fs::rename(&temporary, &target).map_err(Failure::io_with("renaming over", &target))
    });
    if let Err(failure) = renamed {
        // The failure that matters is the one above. A temporary file that
        // cannot be removed now goes when the helper starts again, or when
        // the app's data is removed (remove_temporaries).
        let _ = std::fs::remove_file(&temporary);
        return Err(failure);
    }
    File::open(dir)
        .and_then(|directory| directory.sync_all())
        .map_err(Failure::io_with("flushing", dir))
}

/// Removes the temporary files [`replace_file`] left in `dir` for names
/// that start with `prefix`: after a crash, or when removing one failed.
/// A directory that does not exist has none.
pub(crate) fn remove_temporaries(dir: &Path, prefix: &str) -> Result<(), Failure> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(Failure::io("listing", dir, &error)),
    };
    let start = format!(".{prefix}");
    for entry in entries {
        let entry = entry.map_err(Failure::io_with("listing", dir))?;
        let name = entry.file_name();
        if name.to_str().is_some_and(|name| {
            name.starts_with(&start)
                && Path::new(name).extension() == Some(std::ffi::OsStr::new("tmp"))
        }) {
            remove_if_present(&entry.path())?;
        }
    }
    Ok(())
}

impl<R> System<R> {
    /// Removes what an earlier helper left half-written. Run before serving,
    /// while no request can be writing.
    pub(crate) async fn tidy(&self) -> Result<(), Failure> {
        let units = self.paths.units.clone();
        let env = self.paths.env.clone();
        let git_auth = self.paths.git_auth.clone();
        let uid = self.helper_uid;
        blocking(move || {
            // The credentials go whatever fails below.
            let credentials = git_auth::remove_left(&git_auth, uid);
            remove_temporaries(&units, "rakitra-")?;
            remove_temporaries(&env, "")?;
            let copies = env.join(env_file::DOCKER_DIR);
            if copies.is_dir() {
                remove_temporaries(&copies, "")?;
            }
            credentials
        })
        .await
    }
}

/// Removes `path`, if it exists.
pub(crate) fn remove_if_present(path: &Path) -> Result<(), Failure> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(Failure::io("removing", path, &error)),
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
pub(crate) mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use rakitra_core::AppPort;

    use super::*;
    use crate::runner::tests::FakeRunner;

    pub(crate) fn app() -> AppName {
        "web".parse().unwrap()
    }

    pub(crate) fn port() -> AppPort {
        "20001".parse().unwrap()
    }

    /// A passwd line for `rk-web` with the test's own ids and `comment`.
    pub(crate) fn user_line(comment: &str) -> String {
        let Ids { uid, gid } = own();
        format!("rk-web:x:{uid}:{gid}:{comment}:/nonexistent:/usr/sbin/nologin\n")
    }

    /// The test process's uid and gid: the only ones an unprivileged test
    /// may give a file to.
    pub(crate) fn own() -> Ids {
        let metadata = std::fs::metadata("/proc/self").unwrap();
        Ids {
            uid: std::os::unix::fs::MetadataExt::uid(&metadata),
            gid: std::os::unix::fs::MetadataExt::gid(&metadata),
        }
    }

    /// Asks `request` once for each command it runs, with that command failing,
    /// and tells after which of those failures the answer was still not a
    /// refusal.
    pub(crate) async fn tolerated(
        prepare: impl Fn() -> Fixture,
        request: impl Fn() -> HelperRequest,
    ) -> Vec<String> {
        let mut tolerated = Vec::new();
        for after in 0..60 {
            let fixture = prepare();
            fixture.system.runner.fail_nth(after, Some(1));
            let answer = fixture.ask(request()).await;
            let lines = fixture.system.runner.lines();
            let Some(failed) = lines.get(after) else {
                assert!(after > 0, "nothing ran: {answer:?}");
                return tolerated;
            };
            if !matches!(answer, HelperResponse::Failed { .. }) {
                let words: Vec<&str> = failed
                    .split_whitespace()
                    .skip(1)
                    .filter(|word| !word.starts_with('-'))
                    .take(2)
                    .collect();
                tolerated.push(words.join(" "));
            }
        }
        panic!("the request never stops running commands");
    }

    /// A helper whose places are in a temporary directory and whose system
    /// programs are faked.
    pub(crate) struct Fixture {
        pub(crate) dir: tempfile::TempDir,
        pub(crate) system: System<FakeRunner>,
    }

    impl Fixture {
        pub(crate) fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            let paths = Paths {
                init_d: root.join("init.d"),
                run_specs: root.join("etc-rakitra/run"),
                runlevel: root.join("runlevels-default"),
                runlevels: root.join("runlevels"),
                openrc_state: root.join("openrc-state"),
                cgroup: root.join("cgroup/rakitra"),
                log_dir: root.join("var-log-rakitra"),
                degraded_flag: root.join("etc-rakitra/run.allow-degraded"),
                passwd: root.join("passwd"),
                subuid: root.join("subuid"),
                subgid: root.join("subgid"),
                units: root.join("units"),
                env: root.join("etc-rakitra-env"),
                env_staging: root.join("staging"),
                app_data: root.join("rakitra-apps"),
                apps: root.join("apps"),
                toolchains: root.join("toolchains"),
                build_cache: root.join("build-cache"),
                git_auth: root.join("run-helper/git"),
                sites: root.join("sites"),
                dumps: root.join("dumps"),
                group: root.join("group"),
                connections: root.join("etc-rakitra"),
                podman: root.join("podman"),
                psql: root.join("psql"),
                items: root.join("run-items"),
                docker: root.join("docker"),
                proc: root.join("proc"),
                container_run: root.join("run-containers"),
                level: root.join("etc/server-management"),
                host: HostPaths {
                    firewall: root.join("etc-rakitra/firewall.nft"),
                    sysctl: root.join("sysctl.d/90-rakitra.conf"),
                    sshd: root.join("sshd_config.d/00-rakitra.conf"),
                    apt: root.join("apt.conf.d/52rakitra-auto-upgrades"),
                    swap: root.join("swap/rakitra.swap"),
                    fstab: root.join("fstab"),
                    unattended: root.join("unattended-upgrade"),
                    periodic: root.join("periodic/rakitra-security-updates"),
                    crond: root.join("crond"),
                    revert_script: root.join("run/firewall-revert.sh"),
                    revert_pid: root.join("run/firewall-revert.pid"),
                },
            };
            for made in [
                &paths.units,
                &paths.env_staging,
                &paths.app_data,
                &paths.apps,
                &paths.toolchains,
            ] {
                std::fs::create_dir(made).unwrap();
            }
            // As root would have made it, whatever the test's umask.
            std::fs::set_permissions(
                &paths.app_data,
                <std::fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o755),
            )
            .unwrap();
            std::fs::create_dir(root.join("etc-rakitra")).unwrap();
            let system = System {
                init: Init::Systemd,
                paths,
                rakitrad: own(),
                helper_uid: own().uid,
                runner: FakeRunner::default(),
                building: AtomicBool::new(false),
                publishing: AtomicBool::new(false),
                allocating: AtomicBool::new(false),
                log_reads: AtomicUsize::new(0),
                terminals: Arc::default(),
            };
            Self { dir, system }
        }

        pub(crate) async fn ask(&self, request: HelperRequest) -> HelperResponse {
            self.system.answer(&request).await
        }

        pub(crate) fn passwd(&self, text: &str) {
            std::fs::write(&self.system.paths.passwd, text).unwrap();
        }

        pub(crate) fn runner(&self) -> &FakeRunner {
            &self.system.runner
        }

        pub(crate) fn ran(&self) -> Vec<String> {
            self.system.runner.lines()
        }

        /// Asks `request` on a fixture made by `setup`, then again on
        /// fresh ones where each command it ran fails to start, exits
        /// with a code, and times out in turn. Returns the answer of the
        /// clean run, and for every other run the command that failed
        /// (as `piece`, the part of its line that is not the fixture's
        /// directory) and the answer.
        pub(crate) async fn walk(
            setup: impl Fn() -> Self,
            request: &HelperRequest,
        ) -> (HelperResponse, Vec<(String, HelperResponse)>) {
            let base = setup();
            let clean = base.ask(request.clone()).await;
            let root = base.dir.path().display().to_string();
            let lines = base.ran();
            let mut walked = Vec::new();
            for (index, line) in lines.iter().enumerate() {
                let piece = line
                    .split(root.as_str())
                    .max_by_key(|piece| piece.len())
                    .unwrap_or_default()
                    .to_owned();
                let earlier = lines[..index]
                    .iter()
                    .filter(|before| before.contains(&piece))
                    .count();
                let leaked: &'static str = Box::leak(piece.clone().into_boxed_str());
                for code in [Some(1), Some(-1), None] {
                    let fixture = setup();
                    fixture.runner().fail_after(leaked, earlier, code);
                    walked.push((line.clone(), fixture.ask(request.clone()).await));
                }
            }
            (clean, walked)
        }
    }

    #[tokio::test]
    async fn ping_and_version_need_no_system_change() {
        let fixture = Fixture::new();

        assert_eq!(fixture.ask(HelperRequest::Ping).await, HelperResponse::Pong);
        assert_eq!(
            fixture.ask(HelperRequest::Version).await,
            HelperResponse::Version {
                version: env!("CARGO_PKG_VERSION").to_owned(),
                protocol: PROTOCOL_VERSION,
            }
        );
        assert_eq!(fixture.ran(), Vec::<String>::new());
    }

    #[test]
    fn names_are_built_from_the_app_and_port() {
        assert_eq!(user_name(&app()), "rk-web");
        // The longest app name still makes a user name Linux accepts.
        let longest: AppName = "a".repeat(29).parse().unwrap();
        assert_eq!(user_name(&longest).len(), 32);
    }

    #[test]
    fn the_real_places_are_fixed() {
        let paths = Paths::system(PathBuf::from("/var/lib/rakitra/env-staging"));
        assert_eq!(
            paths,
            Paths {
                init_d: PathBuf::from("/etc/init.d"),
                run_specs: PathBuf::from("/etc/rakitra/run"),
                runlevel: PathBuf::from("/etc/runlevels/default"),
                runlevels: PathBuf::from("/etc/runlevels"),
                openrc_state: PathBuf::from("/run/openrc"),
                cgroup: PathBuf::from("/sys/fs/cgroup/rakitra"),
                log_dir: PathBuf::from("/var/log/rakitra"),
                degraded_flag: PathBuf::from("/etc/rakitra/run.allow-degraded"),
                passwd: PathBuf::from("/etc/passwd"),
                subuid: PathBuf::from("/etc/subuid"),
                subgid: PathBuf::from("/etc/subgid"),
                units: PathBuf::from("/etc/systemd/system"),
                env: PathBuf::from("/etc/rakitra/env"),
                env_staging: PathBuf::from("/var/lib/rakitra/env-staging"),
                app_data: PathBuf::from("/var/lib/rakitra-apps"),
                apps: PathBuf::from("/srv/rakitra/apps"),
                toolchains: PathBuf::from("/srv/rakitra/toolchains"),
                build_cache: PathBuf::from("/var/cache/rakitra-build"),
                git_auth: PathBuf::from("/run/rakitra-helper/git"),
                sites: PathBuf::from("/srv/rakitra/sites"),
                dumps: PathBuf::from("/srv/rakitra/dumps"),
                group: PathBuf::from("/etc/group"),
                items: PathBuf::from("/run/rakitra/items"),
                podman: PathBuf::from("/usr/bin/podman"),
                psql: PathBuf::from("/usr/bin/psql"),
                docker: PathBuf::from("/usr/bin/docker"),
                proc: PathBuf::from("/proc"),
                container_run: PathBuf::from("/run/rakitra-containers"),
                level: PathBuf::from("/etc/rakitra/server-management"),
                host: HostPaths::system(),
                connections: PathBuf::from("/etc/rakitra"),
            }
        );
    }

    #[test]
    fn failures_of_programs_map_to_reasons() {
        let timed_out = Failure::run("x", &RunError::TimedOut);
        assert_eq!(timed_out.reason, HelperFailure::TimedOut);
        assert_eq!(timed_out.detail, "x: the program did not finish in time");
        let exit = Failure::run("x", &RunError::Exit(Some(3)));
        assert_eq!(exit.reason, HelperFailure::CommandFailed);
        let spawn = Failure::run("x", &RunError::Spawn(std::io::Error::other("no")));
        assert_eq!(spawn.reason, HelperFailure::CommandFailed);
    }

    /// The names in `dir`, sorted.
    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    fn write(dir: &Path, name: &str, number: u64) -> Result<(), Failure> {
        replace_file_through(dir, name, number, 0o644, |file, path| {
            file.write_all(b"x")
                .map_err(Failure::io_with("writing", path))
        })
    }

    #[test]
    fn write_atomic_replaces_the_file_with_its_mode() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("a.service");
        std::fs::write(&target, "old").unwrap();

        write_atomic(dir.path(), "a.service", b"new", 0o600).unwrap();

        assert_eq!(std::fs::read_to_string(&target).unwrap(), "new");
        let mode = std::fs::metadata(&target).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(names(dir.path()), ["a.service"]);
    }

    #[test]
    fn a_leftover_temporary_of_the_same_number_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(".a.7.tmp"), "half").unwrap();
        std::fs::write(dir.path().join(".a.8.tmp"), "other").unwrap();

        write(dir.path(), "a", 7).unwrap();

        assert_eq!(std::fs::read_to_string(dir.path().join("a")).unwrap(), "x");
        assert_eq!(names(dir.path()), [".a.8.tmp", "a"]);
    }

    #[test]
    fn writes_at_once_each_leave_a_whole_file() {
        let dir = tempfile::tempdir().unwrap();
        let contents: Vec<String> = (0..8).map(|n| n.to_string().repeat(100_000)).collect();

        std::thread::scope(|scope| {
            for content in &contents {
                let dir = dir.path();
                scope.spawn(move || {
                    for _ in 0..10 {
                        write_atomic(dir, "a.env", content.as_bytes(), 0o600).unwrap();
                    }
                });
            }
        });

        let last = std::fs::read_to_string(dir.path().join("a.env")).unwrap();
        assert!(contents.contains(&last), "a mixed or cut file");
        assert_eq!(names(dir.path()), ["a.env"]);
    }

    #[test]
    fn a_failed_fill_keeps_the_old_file() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("a.env");
        std::fs::write(&target, "old").unwrap();

        let failure = replace_file(dir.path(), "a.env", 0o600, |_, _| {
            Err(Failure::new(HelperFailure::TooLarge, "too big"))
        })
        .unwrap_err();

        assert_eq!(failure.reason, HelperFailure::TooLarge);
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "old");
        assert_eq!(names(dir.path()), ["a.env"]);
    }

    #[test]
    fn writing_into_a_missing_directory_is_an_io_failure() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing");

        let failure = write_atomic(&missing, "a", b"x", 0o644).unwrap_err();

        assert_eq!(failure.reason, HelperFailure::Io);
        assert!(
            failure.detail.starts_with("creating "),
            "{}",
            failure.detail
        );
    }

    #[test]
    fn renaming_over_a_directory_fails_and_cleans_up() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("a")).unwrap();
        std::fs::write(dir.path().join("a").join("inside"), "x").unwrap();

        let failure = write_atomic(dir.path(), "a", b"x", 0o644).unwrap_err();

        assert_eq!(failure.reason, HelperFailure::Io);
        assert!(
            failure.detail.starts_with("renaming over "),
            "{}",
            failure.detail
        );
        assert_eq!(names(dir.path()), ["a"]);
    }

    #[test]
    fn a_temporary_that_cannot_be_removed_is_an_io_failure() {
        let dir = tempfile::tempdir().unwrap();
        // A directory where the temporary file goes cannot be removed as a
        // file.
        std::fs::create_dir(dir.path().join(".a.3.tmp")).unwrap();

        let failure = write(dir.path(), "a", 3).unwrap_err();

        assert_eq!(failure.reason, HelperFailure::Io);
        assert!(
            failure.detail.starts_with("removing "),
            "{}",
            failure.detail
        );
    }

    #[tokio::test]
    async fn tidy_removes_only_the_helpers_temporaries() {
        let fixture = Fixture::new();
        let units = &fixture.system.paths.units;
        let env = &fixture.system.paths.env;
        std::fs::create_dir(env).unwrap();
        for name in [
            ".rakitra-web--20001.service.4.tmp",
            ".other.tmp",
            "rakitra-web--20001.service",
        ] {
            std::fs::write(units.join(name), "").unwrap();
        }
        for name in [".web.env.2.tmp", "web.env"] {
            std::fs::write(env.join(name), "").unwrap();
        }
        let copies = env.join(env_file::DOCKER_DIR);
        std::fs::create_dir(&copies).unwrap();
        for name in [".web.env.3.tmp", "web.env"] {
            std::fs::write(copies.join(name), "").unwrap();
        }

        fixture.system.tidy().await.unwrap();

        assert_eq!(names(units), [".other.tmp", "rakitra-web--20001.service"]);
        assert_eq!(names(env), [env_file::DOCKER_DIR, "web.env"]);
        assert_eq!(names(&copies), ["web.env"]);
    }

    #[tokio::test]
    async fn tidy_without_an_env_directory_is_fine() {
        let fixture = Fixture::new();

        fixture.system.tidy().await.unwrap();
    }

    #[test]
    fn temporaries_that_cannot_be_listed_or_removed_fail() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file");
        std::fs::write(&file, "").unwrap();
        assert_eq!(
            remove_temporaries(&file, "").unwrap_err().reason,
            HelperFailure::Io
        );

        std::fs::create_dir(dir.path().join(".a.1.tmp")).unwrap();
        assert_eq!(
            remove_temporaries(dir.path(), "a").unwrap_err().reason,
            HelperFailure::Io
        );
    }

    #[test]
    fn remove_if_present_ignores_a_missing_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x");
        remove_if_present(&path).unwrap();
        std::fs::write(&path, "x").unwrap();
        remove_if_present(&path).unwrap();
        assert!(!path.exists());
        std::fs::create_dir(&path).unwrap();
        assert_eq!(
            remove_if_present(&path).unwrap_err().reason,
            HelperFailure::Io
        );
    }
}
