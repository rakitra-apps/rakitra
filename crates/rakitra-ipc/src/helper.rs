//! Messages on `helper.sock`, between `rakitrad` and `rakitra-helper`.
//!
//! The helper runs as root, so this list is its whole allowlist: a request
//! that is not a variant here cannot reach it. Every variant that does
//! something privileged gets its own typed fields (ADR 0002), never a
//! command line or a free-form string. The enums are deliberately not
//! `#[non_exhaustive]`: the helper must match every request explicitly, so a
//! new variant cannot slip through a catch-all arm.

use std::time::Duration;

use std::collections::BTreeSet;

use crate::network::Network;
use rakitra_core::{
    AppName, AppPort, Capability, CommandArg, ContainerEngine, ContainerPort, CpuQuota,
    DatabaseEngine, DatabaseName, DatabasePort, DatabaseRuntime, DeploymentId, EnvVarName,
    GitBranch, GitUrl, ImageDigest, ImageRef, LogCursor, LogLines, ManagementLevel, MemorySize,
    PinnedImage, ReleaseId, ReleasePath, RequestId, ServiceName, Services,
};
use serde::{Deserialize, Serialize};

use crate::{
    ActionTarget, ContainerAction, ContainerDetail, ContainerItem, ContainerLogLine, ContainerSpec,
    ContainerUsage, Engine, ImageSelector, InventoryItem, InventorySource, ItemData, Limits,
    PodSpec, RegistryHost, RegistryPassword, RegistryUser, ResourceKind, ResourceName,
    TerminalData, TerminalSize, UnitAction, UnitInfo, UnitName,
};

pub use crate::build::{
    BUILD_TIME_LIMIT, BadStepCount, BuildSpec, BuildStep, BuildSteps, FETCH_TIME_LIMIT, FetchSpec,
    GitAuth, GoPackage, MAX_BUILD_STEPS, ParseBuildNameError, ToolchainDir,
};

/// The largest frame on the helper link: 64 KiB keeps a connection well
/// inside the helper's 3 MB memory budget.
pub const HELPER_MAX_FRAME_LEN: usize = 64 * 1024;

/// How long one frame on the helper link may take.
pub const HELPER_FRAME_TIMEOUT: Duration = Duration::from_secs(5);

/// How long `rakitrad` waits for the helper's answer to one request. The
/// longest request runs two system programs one after the other, such as
/// `systemctl disable --now` and then `systemctl daemon-reload`, each
/// bounded at 60 seconds by the helper, plus some file work.
pub const HELPER_ANSWER_TIMEOUT: Duration = Duration::from_secs(150);

/// How long `rakitrad` waits for the answer to [`HelperRequest::RunBuild`]:
/// the build's own limit, plus the time of an ordinary request for the
/// helper's work around it.
pub const BUILD_ANSWER_TIMEOUT: Duration = Duration::from_secs(
    BUILD_TIME_LIMIT.as_secs() + LOAD_TIME_LIMIT.as_secs() + HELPER_ANSWER_TIMEOUT.as_secs(),
);

/// How long `rakitrad` waits for the answer to [`HelperRequest::FetchGit`]:
/// the fetch's own limit, plus the time of an ordinary request.
pub const FETCH_ANSWER_TIMEOUT: Duration =
    Duration::from_secs(FETCH_TIME_LIMIT.as_secs() + HELPER_ANSWER_TIMEOUT.as_secs());

/// Where the helper writes the dumps of databases for `rakitrad` to read
/// (ADR 0063). Root's, with `rakitrad`'s group.
pub const DATABASE_DUMPS_DIR: &str = "/srv/rakitra/dumps";

/// The file, in `backup-spool` of the data directory of `rakitrad`, that
/// [`HelperRequest::RestoreDatabase`] reads for `name`.
#[must_use]
pub fn database_restore_file(name: &DatabaseName) -> String {
    format!("{name}.restore")
}

/// The file in [`DATABASE_DUMPS_DIR`] the dump of `name` is written to.
#[must_use]
pub fn database_dump_file(name: &DatabaseName) -> String {
    format!("{name}.dump")
}

/// How long one dump of a database may take.
pub const DUMP_TIME_LIMIT: Duration = Duration::from_mins(30);

/// How long `rakitrad` waits for the answer to
/// [`HelperRequest::DumpDatabase`]: the dump's own limit, plus the time of an
/// ordinary request.
pub const DUMP_ANSWER_TIMEOUT: Duration =
    Duration::from_secs(DUMP_TIME_LIMIT.as_secs() + HELPER_ANSWER_TIMEOUT.as_secs());

/// The limits of the helper link.
///
/// # Panics
///
/// Never: the constants above are valid limits, which a test checks.
#[must_use]
pub fn helper_limits() -> Limits {
    match Limits::new(HELPER_MAX_FRAME_LEN, HELPER_FRAME_TIMEOUT) {
        Ok(limits) => limits,
        Err(_) => unreachable!("the helper limits are within MAX_FRAME_LEN"),
    }
}

/// The limits for reading the helper's answer: the waiting for its first
/// byte is part of a frame's time, and the helper answers only once the
/// request is carried out ([`HELPER_ANSWER_TIMEOUT`]). `rakitrad`'s helper
/// client (step 3.2) reads every answer with these, never with
/// [`helper_limits`].
///
/// # Panics
///
/// Never: the constants above are valid limits, which a test checks.
#[must_use]
pub fn helper_answer_limits() -> Limits {
    match Limits::new(HELPER_MAX_FRAME_LEN, HELPER_ANSWER_TIMEOUT) {
        Ok(limits) => limits,
        Err(_) => unreachable!("the helper limits are within MAX_FRAME_LEN"),
    }
}

/// The limits for reading the answer to a build: as
/// [`helper_answer_limits`], with [`BUILD_ANSWER_TIMEOUT`].
///
/// # Panics
///
/// Never: the constants above are valid limits, which a test checks.
#[must_use]
pub fn build_answer_limits() -> Limits {
    match Limits::new(HELPER_MAX_FRAME_LEN, BUILD_ANSWER_TIMEOUT) {
        Ok(limits) => limits,
        Err(_) => unreachable!("the helper limits are within MAX_FRAME_LEN"),
    }
}

/// How long `rakitrad` waits for the answer to
/// [`HelperRequest::PublishSite`]: a copy of up to 2 GiB on a slow disk,
/// plus the time of an ordinary request.
pub const SITE_ANSWER_TIMEOUT: Duration = Duration::from_secs(600);

/// The limits for reading the answer to a site publish: as
/// [`helper_answer_limits`], with [`SITE_ANSWER_TIMEOUT`].
///
/// # Panics
///
/// Never: the constants above are valid limits, which a test checks.
#[must_use]
pub fn site_answer_limits() -> Limits {
    match Limits::new(HELPER_MAX_FRAME_LEN, SITE_ANSWER_TIMEOUT) {
        Ok(limits) => limits,
        Err(_) => unreachable!("the helper limits are within MAX_FRAME_LEN"),
    }
}

/// The limits for reading the answer to a Git fetch: as
/// [`helper_answer_limits`], with [`FETCH_ANSWER_TIMEOUT`].
///
/// # Panics
///
/// Never: the constants above are valid limits, which a test checks.
#[must_use]
pub fn fetch_answer_limits() -> Limits {
    match Limits::new(HELPER_MAX_FRAME_LEN, FETCH_ANSWER_TIMEOUT) {
        Ok(limits) => limits,
        Err(_) => unreachable!("the helper limits are within MAX_FRAME_LEN"),
    }
}

/// [`helper_answer_limits`], with [`DUMP_ANSWER_TIMEOUT`].
///
/// # Panics
///
/// Never: the constants above are valid limits, which a test checks.
#[must_use]
pub fn dump_answer_limits() -> Limits {
    match Limits::new(HELPER_MAX_FRAME_LEN, DUMP_ANSWER_TIMEOUT) {
        Ok(limits) => limits,
        Err(_) => unreachable!("the helper limits are within MAX_FRAME_LEN"),
    }
}

/// How long one image pull may take.
pub const PULL_TIME_LIMIT: Duration = Duration::from_secs(600);

/// How long copying a built image into Docker may take (ADR 0047).
pub const LOAD_TIME_LIMIT: Duration = Duration::from_secs(300);

/// How long `rakitrad` waits for the answer to
/// [`HelperRequest::PullImage`] and [`HelperRequest::RemoveImages`]: the
/// pull's own limit, plus the time of an ordinary request.
pub const IMAGE_ANSWER_TIMEOUT: Duration =
    Duration::from_secs(PULL_TIME_LIMIT.as_secs() + HELPER_ANSWER_TIMEOUT.as_secs());

/// The limits for reading the answer to an image request: as
/// [`helper_answer_limits`], with [`IMAGE_ANSWER_TIMEOUT`].
///
/// # Panics
///
/// Never: the constants above are valid limits, which a test checks.
#[must_use]
pub fn image_answer_limits() -> Limits {
    match Limits::new(HELPER_MAX_FRAME_LEN, IMAGE_ANSWER_TIMEOUT) {
        Ok(limits) => limits,
        Err(_) => unreachable!("the helper limits are within MAX_FRAME_LEN"),
    }
}

/// The most images one [`HelperRequest::RemoveImages`] keeps: 256 digests
/// of 71 bytes fit well inside [`HELPER_MAX_FRAME_LEN`].
pub const MAX_IMAGE_KEEP: usize = 256;

/// The most arguments an app's start command may have.
pub const MAX_UNIT_ARGS: usize = 64;

/// The most static releases one [`HelperRequest::PruneSites`] keeps: 1,024
/// ids of 36 bytes fit well inside [`HELPER_MAX_FRAME_LEN`].
pub const MAX_SITE_KEEP: usize = 1024;

/// The largest env file the helper installs: 2 MiB, about what the kernel
/// lets a process start with in arguments and environment together.
pub const MAX_ENV_FILE_LEN: u64 = 2 * 1024 * 1024;

/// The longest message of one log entry, in bytes: a longer one is cut.
pub const MAX_LOG_MESSAGE_LEN: usize = 4 * 1024;

/// How large the log entries of one [`HelperResponse::Logs`] may be in
/// JSON, in bytes: the helper stops adding entries before they pass it, so
/// the answer fits in one frame of [`HELPER_MAX_FRAME_LEN`].
pub const MAX_LOG_ENTRIES_LEN: usize = 48 * 1024;

/// The most bytes of a build log one [`HelperResponse::BuildLog`] carries.
pub const BUILD_LOG_CHUNK: usize = 16 * 1024;

/// What a host has and uses now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostUsage {
    /// How many processors it has.
    pub cpus: u32,
    /// The load averages over 1, 5 and 15 minutes, in thousandths.
    pub load_milli: [u32; 3],
    /// Its memory, in bytes.
    pub memory_total: u64,
    /// The memory programs can still get, in bytes.
    pub memory_available: u64,
    /// The size of the file system apps are on, in bytes.
    pub disk_total: u64,
    /// The free space there, in bytes.
    pub disk_free: u64,
    /// How long it has been up, in seconds.
    pub uptime_secs: u64,
}

/// What the instances of one app use now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppUsage {
    /// How many instances are running.
    pub instances: u32,
    /// The memory they use, in bytes.
    pub memory_bytes: u64,
    /// The processor time they have used since they started, in
    /// microseconds. Two readings give the share of a processor.
    pub cpu_usec: u64,
}

/// The name of the systemd unit of one instance of an app, which the helper
/// writes and `rakitrad` reads the status of. App names never contain `--`,
/// so the name always splits back into the app and the port.
#[must_use]
pub fn unit_name(app: &AppName, port: AppPort) -> String {
    format!("{}.service", instance_name(app, port))
}

/// The name of one instance without the unit suffix: what `OpenRC` calls its
/// service (ADR 0040).
#[must_use]
pub fn instance_name(app: &AppName, port: AppPort) -> String {
    format!("{}{}", unit_prefix(app), port.get())
}

/// What the names of an app's units start with.
#[must_use]
pub fn unit_prefix(app: &AppName) -> String {
    format!("rakitra-{app}--")
}

/// What `rakitrad` may ask the helper to do.
///
/// The requests that change the system name an app, and the helper builds
/// every path, user name and unit name from it (ADR 0010).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum HelperRequest {
    /// Checks that the helper is up and answering.
    Ping,
    /// Asks which build of the helper is running.
    Version,
    /// Creates the system user `rk-<app>` the app runs as.
    CreateAppUser {
        /// The app.
        app: AppName,
    },
    /// Deletes the user `rk-<app>`, if Rakitra created it.
    DeleteAppUser {
        /// The app.
        app: AppName,
    },
    /// Gives the user `rk-<app>` of a container app 65,536 subordinate user
    /// and group IDs, in ranges no other user holds.
    AllocateSubIds {
        /// The app.
        app: AppName,
    },
    /// Downloads the image of a container app into the app's own storage,
    /// as its user, and answers with its digest (ADR 0045). The answer comes
    /// when the pull is over: read it with [`image_answer_limits`].
    PullImage {
        /// The app.
        app: AppName,
        /// What runs the app's containers.
        engine: ContainerEngine,
        /// The image to download.
        image: ImageRef,
        /// The most memory the download may use.
        memory: MemorySize,
    },
    /// Builds the image of a container app from one deployment's source
    /// with `podman build`, as the app's user (ADR 0045, amendment 1.4),
    /// and answers with its digest. The answer comes when the build is
    /// over: read it with [`build_answer_limits`].
    BuildImage {
        /// The app.
        app: AppName,
        /// What runs the app's containers.
        engine: ContainerEngine,
        /// The deployment whose source is built.
        deployment: DeploymentId,
        /// What to build from it.
        build: ImageBuild,
    },
    /// Removes the images of a container app, except those with one of the
    /// digests to keep. Read the answer with [`image_answer_limits`].
    RemoveImages {
        /// The app.
        app: AppName,
        /// What runs the app's containers.
        engine: ContainerEngine,
        /// The digests of the images to keep.
        keep: ImageKeep,
    },
    /// Writes the unit of one instance of a container app and reloads
    /// systemd (ADR 0045). The image must have been pulled. The instance is
    /// then started, stopped and removed like any other.
    WriteContainerUnit {
        /// What the unit runs.
        spec: ContainerUnitSpec,
    },
    /// Puts in place the connections and strict rules of the apps of this
    /// server, replacing those of before (ADR 0049).
    ApplyConnections {
        /// Every app with rules.
        network: Network,
    },
    /// Writes the systemd unit of one instance of an app and reloads systemd.
    WriteUnit {
        /// What the unit runs.
        spec: UnitSpec,
    },
    /// Stops one instance of an app and removes its unit.
    RemoveUnit {
        /// The app.
        app: AppName,
        /// The port that tells its instances apart.
        port: AppPort,
    },
    /// Starts, stops or restarts one instance of an app.
    Service {
        /// The app.
        app: AppName,
        /// The port that tells its instances apart.
        port: AppPort,
        /// What to do.
        action: ServiceAction,
    },
    /// Copies the app's env file from `rakitrad`'s staging directory into
    /// the directory only root reads.
    InstallEnvFile {
        /// The app.
        app: AppName,
    },
    /// Removes the app's persistent data and its env file, once it has no
    /// unit left.
    RemoveAppData {
        /// The app.
        app: AppName,
    },
    /// Builds a release from its source, as the app's user (ADR 0012).
    /// The answer comes when the build is over: read it with
    /// [`build_answer_limits`].
    RunBuild {
        /// What to build.
        spec: BuildSpec,
    },
    /// Fetches a branch of a Git repository into the app's build cache, as
    /// the app's user (ADR 0011, amendment 3.5b). The answer comes when the
    /// fetch is over: read it with [`fetch_answer_limits`].
    FetchGit {
        /// What to fetch.
        spec: FetchSpec,
    },
    /// Reads the app's log from the journal (ADR 0015): the entries of its
    /// instances' units after `after`, or the last ones without it.
    ReadLogs {
        /// The app.
        app: AppName,
        /// The cursor of the last entry already read.
        #[serde(deserialize_with = "Option::deserialize")]
        after: Option<LogCursor>,
        /// The most entries to read.
        max: LogLines,
    },
    /// Copies the public folder of a source into `/srv/rakitra/sites` as the
    /// files of a static release (ADR 0020). Idempotent: a release that is
    /// already there counts as published.
    PublishSite {
        /// The app the source belongs to.
        app: AppName,
        /// The deployment whose source is copied.
        deployment: DeploymentId,
        /// The release the copy is named after.
        release: ReleaseId,
        /// The public folder inside the source, or the source's root.
        #[serde(deserialize_with = "Option::deserialize")]
        dir: Option<ReleasePath>,
    },
    /// Removes the files of a static release from `/srv/rakitra/sites`.
    /// Removing one that is not there counts as done.
    RemoveSite {
        /// The release.
        release: ReleaseId,
    },
    /// Removes everything in `/srv/rakitra/sites` that is not the files of
    /// one of the releases named, unfinished copies and leftovers of
    /// deleted apps included (ADR 0020).
    PruneSites {
        /// The static releases the database keeps.
        keep: SiteKeep,
    },
    /// Loads the host firewall (ADR 0024): default deny, ports 80 and 443,
    /// and the SSH port. The old rules come back by themselves after
    /// [`FIREWALL_CONFIRM_WINDOW`] unless [`Self::ConfirmFirewall`] comes
    /// first, so a mistake never cuts the administrator off.
    ApplyFirewall {
        /// The port `sshd` listens on, which stays open.
        ssh_port: SshPort,
    },
    /// Keeps the rules [`Self::ApplyFirewall`] loaded: they are saved and
    /// loaded again at boot.
    ConfirmFirewall,
    /// Applies one step of the host hardening (ADR 0024).
    Harden {
        /// Which step.
        step: HardenStep,
    },
    /// Answers with the server management level (ADR 0048).
    ServerManagement,
    /// Lowers the level. Raising it takes root on the server itself, so a
    /// level above the current one is refused.
    LowerServerManagement {
        /// The level wanted.
        level: ManagementLevel,
    },
    /// Lists one kind of resource of one engine (ADR 0050), from the
    /// `view` level up.
    Inventory {
        /// Whose.
        source: InventorySource,
        /// What.
        kind: ResourceKind,
        /// How many entries to skip: the `next` of the answer before.
        offset: u32,
    },
    /// Starts, stops, restarts or removes a container or a pod, from the
    /// `manage` level up. Starting what reaches the host takes `full`, and
    /// what Rakitra made for an app is refused.
    ContainerAction {
        /// Whose.
        engine: Engine,
        /// A container or a pod.
        target: ActionTarget,
        /// Its name or ID.
        name: ResourceName,
        /// What to do.
        action: ContainerAction,
        /// The highest level the caller's way in allows: the public panel
        /// never acts at `full`.
        ceiling: ManagementLevel,
    },
    /// Creates a container and starts it, from the `manage` level up. What
    /// reaches the host takes `full`.
    CreateContainer {
        /// With which engine.
        engine: Engine,
        /// What to make it from.
        spec: Box<ContainerSpec>,
        /// The highest level the caller's way in allows.
        ceiling: ManagementLevel,
    },
    /// Writes the file of a secret or config of a container, before the
    /// container is made or before it starts again (ADR 0052), from the
    /// `manage` level up. A container that exists takes only the files it
    /// mounts already.
    WriteContainerItem {
        /// Whose container.
        engine: Engine,
        /// Its name.
        container: ResourceName,
        /// Which secret or config.
        item: ContainerItem,
        /// Its value.
        data: ItemData,
    },
    /// Asks whether the files of a container's secrets and configs are there,
    /// which they are not after a restart of the server. [`HelperFailure::NotFound`]
    /// when the container is gone, and its files are removed then.
    ContainerItems {
        /// Whose container.
        engine: Engine,
        /// Its name.
        container: ResourceName,
        /// Which secrets and configs.
        items: Vec<ContainerItem>,
    },
    /// Creates a pod of Podman, from the `manage` level up.
    CreatePod {
        /// What to make it from.
        spec: Box<PodSpec>,
        /// The highest level the caller's way in allows.
        ceiling: ManagementLevel,
    },
    /// Downloads an image with an engine of the server, from `manage` up.
    PullServerImage {
        /// Whose.
        engine: Engine,
        /// The image.
        image: ImageRef,
    },
    /// Gives an image another name, from `manage` up.
    TagServerImage {
        /// Whose.
        engine: Engine,
        /// The image.
        source: ImageSelector,
        /// Its new name.
        target: ImageRef,
    },
    /// Uploads an image to its registry, from `manage` up.
    PushServerImage {
        /// Whose.
        engine: Engine,
        /// The image.
        image: ImageRef,
    },
    /// Removes an image that no container uses, from `manage` up.
    RemoveServerImage {
        /// Whose.
        engine: Engine,
        /// The image.
        image: ImageSelector,
    },
    /// Removes the images without a name that nothing uses, from `manage`
    /// up.
    PruneServerImages {
        /// Whose.
        engine: Engine,
    },
    /// Makes a volume of the local driver without options, from `manage` up.
    CreateVolume {
        /// Whose.
        engine: Engine,
        /// Its name, which is not one Rakitra keeps for its apps.
        name: ResourceName,
    },
    /// Removes a volume no container uses, from `manage` up.
    RemoveVolume {
        /// Whose.
        engine: Engine,
        /// Which.
        name: ResourceName,
    },
    /// Removes the volumes without a name that nothing uses, from `manage`
    /// up.
    PruneVolumes {
        /// Whose.
        engine: Engine,
    },
    /// Makes a bridge network, from `manage` up.
    CreateNetwork {
        /// Whose.
        engine: Engine,
        /// Its name, which is not one the engine or Rakitra keeps.
        name: ResourceName,
        /// Without a way out of the server.
        internal: bool,
    },
    /// Removes a network no container uses, from `manage` up.
    RemoveNetwork {
        /// Whose.
        engine: Engine,
        /// Which.
        name: ResourceName,
    },
    /// Removes the networks nothing uses, from `manage` up.
    PruneNetworks {
        /// Whose.
        engine: Engine,
    },
    /// Builds an image from a Git repository or an archive over `https`,
    /// from `manage` up. The engine fetches it itself.
    BuildServerImage {
        /// Whose.
        engine: Engine,
        /// The repository, which ends in `.git`, or the archive.
        url: GitUrl,
        /// The branch of a repository; its default without one.
        branch: Option<GitBranch>,
        /// The name of the image.
        tag: ImageRef,
    },
    /// Keeps the login of a registry, from `manage` up. It is never read
    /// back.
    RegistryLogin {
        /// The registry.
        registry: RegistryHost,
        /// Who signs in.
        username: RegistryUser,
        /// With what.
        password: RegistryPassword,
    },
    /// Forgets the login of a registry, from `manage` up.
    RegistryLogout {
        /// The registry.
        registry: RegistryHost,
    },
    /// Names the registries with a login, from `view` up.
    Registries,
    /// Answers with the chosen fields of a container, from `view` up.
    InspectContainer {
        /// Whose.
        engine: Engine,
        /// Its name or ID.
        name: ResourceName,
    },
    /// Reads what the host has and uses.
    HostUsage,
    /// Reads what the running instances of an app use.
    AppUsage {
        /// The app.
        app: AppName,
    },
    /// Reads what the build of a deployment printed, from `offset`.
    ReadBuildLog {
        /// The app.
        app: AppName,
        /// The deployment that was built.
        deployment: DeploymentId,
        /// How many bytes of the log the caller has read.
        offset: u64,
    },
    /// Answers with what a container uses now, from `view` up.
    ContainerUsage {
        /// Whose.
        engine: Engine,
        /// Its name or ID.
        name: ResourceName,
    },
    /// Answers with a page of the native services of the server, at `full`
    /// (ADR 0053).
    ListServices {
        /// How many to skip: the `next` of the answer before.
        offset: u32,
        /// The most this request may use, whatever the server's level.
        ceiling: ManagementLevel,
    },
    /// Starts, stops, restarts, enables or disables a native service, at
    /// `full`. What keeps the server reachable is never stopped.
    ControlService {
        /// Which.
        name: UnitName,
        /// What to do.
        action: UnitAction,
        /// The most this request may use, whatever the server's level.
        ceiling: ManagementLevel,
    },
    /// Answers with the last lines of a native service in the journal, at
    /// `full`, as a [`HelperResponse::ContainerLog`].
    ServiceLogs {
        /// Which.
        name: UnitName,
        /// How many lines, at most
        /// [`MAX_CONTAINER_LOG_LINES`](crate::MAX_CONTAINER_LOG_LINES).
        lines: u32,
        /// The most this request may use, whatever the server's level.
        ceiling: ManagementLevel,
    },
    /// Answers with the last lines a container printed, from `manage` up.
    ContainerLogs {
        /// Whose.
        engine: Engine,
        /// Its name or ID.
        name: ResourceName,
        /// How many lines, at most
        /// [`MAX_CONTAINER_LOG_LINES`](crate::MAX_CONTAINER_LOG_LINES).
        lines: u32,
    },
    /// Opens a terminal inside a container, from `manage` up (ADR 0050).
    OpenTerminal {
        /// Whose.
        engine: Engine,
        /// Its name or ID.
        name: ResourceName,
        /// The window.
        size: TerminalSize,
        /// The most this request may use, whatever the server's level.
        ceiling: ManagementLevel,
    },
    /// Waits briefly for what a terminal printed.
    ReadTerminal {
        /// Which.
        session: RequestId,
    },
    /// Types into a terminal, and tells it a new size of its window.
    WriteTerminal {
        /// Which.
        session: RequestId,
        /// What was typed.
        data: TerminalData,
        /// The window's new size, when it changed.
        size: Option<TerminalSize>,
    },
    /// Ends a terminal and what runs in it.
    CloseTerminal {
        /// Which.
        session: RequestId,
    },
    /// Writes the unit of a container database and reloads systemd
    /// (ADR 0062). Its user, image and env file, which holds the password,
    /// come first, through the requests an app uses, under the database's
    /// identity `db-<name>`.
    WriteDatabaseUnit {
        /// What the database runs.
        spec: DatabaseUnitSpec,
    },
    /// Starts, stops or restarts a container database.
    DatabaseService {
        /// The database.
        name: DatabaseName,
        /// What to do.
        action: ServiceAction,
    },
    /// Stops a container database and removes its unit. Its data stays until
    /// [`Self::RemoveAppData`].
    RemoveDatabaseUnit {
        /// The database.
        name: DatabaseName,
    },
    /// Creates a role and a database in the distribution's `PostgreSQL`,
    /// with the password in the installed env file of `db-<name>`.
    CreateNativeDatabase {
        /// The database.
        name: DatabaseName,
    },
    /// Drops the database and the role of [`Self::CreateNativeDatabase`],
    /// if they exist.
    DropNativeDatabase {
        /// The database.
        name: DatabaseName,
    },
    /// Writes the dump of a database to
    /// [`database_dump_file`] in [`DATABASE_DUMPS_DIR`], with the engine's
    /// own tool (ADR 0063). A container database must be running.
    DumpDatabase {
        /// The database.
        name: DatabaseName,
        /// What it runs.
        engine: DatabaseEngine,
        /// Where it runs.
        runtime: DatabaseRuntime,
    },
    /// Replaces what a database holds with the dump `rakitrad` staged as
    /// [`database_restore_file`] (ADR 0063), with the engine's own tool. A
    /// container database must be running.
    RestoreDatabase {
        /// The database.
        name: DatabaseName,
        /// What it runs.
        engine: DatabaseEngine,
        /// Where it runs.
        runtime: DatabaseRuntime,
    },
    /// Removes the dump of [`Self::DumpDatabase`], if it is there.
    RemoveDatabaseDump {
        /// The database.
        name: DatabaseName,
    },
}

impl HelperRequest {
    /// The limits to read the answer to this request with.
    #[must_use]
    pub fn answer_limits(&self) -> Limits {
        match self {
            Self::RunBuild { .. } | Self::BuildImage { .. } | Self::BuildServerImage { .. } => {
                build_answer_limits()
            }
            Self::FetchGit { .. } => fetch_answer_limits(),
            Self::DumpDatabase { .. } | Self::RestoreDatabase { .. } => dump_answer_limits(),
            Self::PublishSite { .. } => site_answer_limits(),
            Self::PullImage { .. }
            | Self::RemoveImages { .. }
            | Self::CreateContainer { .. }
            | Self::PullServerImage { .. }
            | Self::PushServerImage { .. }
            | Self::PruneServerImages { .. }
            | Self::PruneVolumes { .. }
            | Self::PruneNetworks { .. }
            | Self::ControlService { .. } => image_answer_limits(),
            Self::Ping
            | Self::CreateVolume { .. }
            | Self::RemoveVolume { .. }
            | Self::CreateNetwork { .. }
            | Self::RemoveNetwork { .. }
            | Self::Version
            | Self::ApplyFirewall { .. }
            | Self::ConfirmFirewall
            | Self::Harden { .. }
            | Self::ServerManagement
            | Self::LowerServerManagement { .. }
            | Self::Inventory { .. }
            | Self::ContainerAction { .. }
            | Self::CreatePod { .. }
            | Self::WriteContainerItem { .. }
            | Self::ContainerItems { .. }
            | Self::TagServerImage { .. }
            | Self::RemoveServerImage { .. }
            | Self::RegistryLogin { .. }
            | Self::RegistryLogout { .. }
            | Self::Registries
            | Self::InspectContainer { .. }
            | Self::ContainerUsage { .. }
            | Self::ContainerLogs { .. }
            | Self::ListServices { .. }
            | Self::ServiceLogs { .. }
            | Self::OpenTerminal { .. }
            | Self::ReadTerminal { .. }
            | Self::WriteTerminal { .. }
            | Self::CloseTerminal { .. }
            | Self::CreateAppUser { .. }
            | Self::DeleteAppUser { .. }
            | Self::AllocateSubIds { .. }
            | Self::WriteUnit { .. }
            | Self::RemoveUnit { .. }
            | Self::Service { .. }
            | Self::InstallEnvFile { .. }
            | Self::RemoveAppData { .. }
            | Self::ReadLogs { .. }
            | Self::HostUsage
            | Self::AppUsage { .. }
            | Self::ReadBuildLog { .. }
            | Self::RemoveSite { .. }
            | Self::WriteContainerUnit { .. }
            | Self::PruneSites { .. }
            | Self::WriteDatabaseUnit { .. }
            | Self::DatabaseService { .. }
            | Self::RemoveDatabaseUnit { .. }
            | Self::CreateNativeDatabase { .. }
            | Self::DropNativeDatabase { .. }
            | Self::RemoveDatabaseDump { .. }
            | Self::ApplyConnections { .. } => helper_answer_limits(),
        }
    }
}

/// How long the rules of [`HelperRequest::ApplyFirewall`] wait to be
/// confirmed before the old ones come back.
pub const FIREWALL_CONFIRM_WINDOW: Duration = Duration::from_secs(60);

/// The ports of an app's instances: the firewall never opens them, and the
/// SSH port may not be one of them.
pub const APP_PORT_RANGE: std::ops::RangeInclusive<u16> = 20_000..=29_999;

/// The port `sshd` listens on: 1 to 65535, outside the apps' ports and not
/// 80 or 443, which belong to the proxy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct SshPort(u16);

impl SshPort {
    /// The port number.
    #[must_use]
    pub fn get(self) -> u16 {
        self.0
    }
}

/// A port that cannot be the SSH port.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error(
    "the SSH port is 1 to 65535, not 80, not 443, and not one of the apps' ports (20000-29999)"
)]
pub struct BadSshPort;

impl TryFrom<u16> for SshPort {
    type Error = BadSshPort;

    fn try_from(port: u16) -> Result<Self, Self::Error> {
        if port == 0 || port == 80 || port == 443 || APP_PORT_RANGE.contains(&port) {
            return Err(BadSshPort);
        }
        Ok(Self(port))
    }
}

impl std::str::FromStr for SshPort {
    type Err = BadSshPort;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        text.parse::<u16>()
            .map_err(|_| BadSshPort)
            .and_then(Self::try_from)
    }
}

impl<'de> Deserialize<'de> for SshPort {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::try_from(u16::deserialize(deserializer)?).map_err(serde::de::Error::custom)
    }
}

/// One step of the host hardening. Each writes fixed content: nothing in
/// the request reaches a file or a command line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HardenStep {
    /// Kernel settings for a server: no redirects, SYN cookies, hidden
    /// kernel pointers and logs, protected links.
    Sysctl,
    /// A 1 GiB swap file, once.
    Swap,
    /// Automatic security updates.
    AutoUpdates,
    /// `sshd` without passwords and without root passwords. Refused when
    /// no login has an authorized key, so it cannot lock everyone out.
    Ssh,
}

/// What one instance of an app runs, as the helper writes it into a unit.
///
/// Everything else in the unit, such as the user, the sandbox and the
/// paths, is fixed by the helper.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnitSpec {
    /// The app.
    pub app: AppName,
    /// The port the instance listens on, which also names its unit.
    pub port: AppPort,
    /// The release it runs, which is also its working directory.
    pub release: ReleaseId,
    /// The program to start.
    pub program: Program,
    /// The program's arguments, passed as they are, without a shell.
    pub args: UnitArgs,
    /// The memory limit, or none of its own.
    #[serde(deserialize_with = "Option::deserialize")]
    pub memory: Option<MemorySize>,
    /// The CPU limit, or none of its own.
    #[serde(deserialize_with = "Option::deserialize")]
    pub cpu: Option<CpuQuota>,
}

/// One image built from a deployment's source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImageBuild {
    /// The Dockerfile, a path from the top of the source.
    pub dockerfile: ReleasePath,
    /// The directory the build sees, or the whole source.
    #[serde(deserialize_with = "Option::deserialize")]
    pub context: Option<ReleasePath>,
    /// The service of a Compose app it is for, which names the image.
    #[serde(deserialize_with = "Option::deserialize")]
    pub service: Option<ServiceName>,
}

/// The containers of one instance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContainerRun {
    /// One container of this image.
    Image(PinnedImage),
    /// The services of a Compose app, in one pod (ADR 0046).
    Services(Services<PinnedImage>),
}

/// What one instance of a container app runs.
///
/// Everything else, such as the user, the sandbox, the mounts, the network
/// and the address the port is published on, is fixed by the helper.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContainerUnitSpec {
    /// The app.
    pub app: AppName,
    /// What runs the containers. Docker takes one image and neither of the
    /// relaxations below (ADR 0047).
    pub engine: ContainerEngine,
    /// The port on the host's loopback, which also names the unit.
    pub port: AppPort,
    /// The release it runs.
    pub release: ReleaseId,
    /// What runs, by digest.
    pub run: ContainerRun,
    /// The port the process listens on inside the container.
    pub container_port: ContainerPort,
    /// The memory limit, or none of its own.
    #[serde(deserialize_with = "Option::deserialize")]
    pub memory: Option<MemorySize>,
    /// The CPU limit, or none of its own.
    #[serde(deserialize_with = "Option::deserialize")]
    pub cpu: Option<CpuQuota>,
    /// The variables of the app's env file the container gets. Empty for
    /// services, which each name their own.
    pub env: ContainerEnv,
    /// Whether the root filesystem can be written to.
    pub writable_root: bool,
    /// The capabilities given back; all others are dropped.
    pub capabilities: BTreeSet<Capability>,
}

/// What a container database runs. Its image repository, data directory,
/// variables, capabilities, command and network are fixed by the helper.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DatabaseUnitSpec {
    /// The database.
    pub name: DatabaseName,
    /// The server it runs.
    pub engine: DatabaseEngine,
    /// The port on the host's loopback.
    pub port: DatabasePort,
    /// The image, by digest, of the engine's repository.
    pub image: PinnedImage,
    /// The memory limit.
    pub memory: MemorySize,
}

/// The most variables a container app may have.
pub const MAX_CONTAINER_ENV: usize = 512;

/// The names of the variables a container gets: at most
/// [`MAX_CONTAINER_ENV`], none of which steers the container engine.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct ContainerEnv(Vec<EnvVarName>);

impl ContainerEnv {
    /// The names.
    #[must_use]
    pub fn as_slice(&self) -> &[EnvVarName] {
        &self.0
    }
}

/// Why names cannot be the variables of a container.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ContainerEnvError {
    /// More than [`MAX_CONTAINER_ENV`].
    #[error("a container app has at most 512 env vars")]
    TooMany,
    /// A name [`EnvVarName::steers_container_engine`] refuses.
    #[error("an env var of a container app would steer the container engine")]
    Reserved,
}

impl TryFrom<Vec<EnvVarName>> for ContainerEnv {
    type Error = ContainerEnvError;

    fn try_from(names: Vec<EnvVarName>) -> Result<Self, Self::Error> {
        if names.len() > MAX_CONTAINER_ENV {
            return Err(ContainerEnvError::TooMany);
        }
        if names.iter().any(EnvVarName::steers_container_engine) {
            return Err(ContainerEnvError::Reserved);
        }
        Ok(Self(names))
    }
}

impl<'de> Deserialize<'de> for ContainerEnv {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // The frame limit bounds the list before it is counted.
        let names = Vec::<EnvVarName>::deserialize(deserializer)?;
        Self::try_from(names).map_err(serde::de::Error::custom)
    }
}

/// A one-off job of the helper that `rakitra-run --job` confines like an
/// instance: a build step or a clone, on a host without systemd (ADR 0040).
///
/// The helper writes it as `build-<app>.json`, root-owned and closed to
/// others, and reads nothing back. The job runs as `rk-<app>` in the cgroup
/// `rakitra/build-<app>`, with the file system read-only except `writable`
/// and a private `/tmp`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobSpec {
    /// The app whose user runs the job.
    pub app: AppName,
    /// The program, as an absolute path.
    pub program: String,
    /// Its arguments, as they are.
    pub args: Vec<String>,
    /// Its working directory, an absolute path that exists.
    pub workdir: String,
    /// Paths it may read and execute besides the system's and its
    /// toolchain's.
    pub readable: Vec<String>,
    /// The one place besides `/tmp` it may write.
    pub writable: String,
    /// Its whole environment, in order; `PATH` among it.
    pub env: Vec<(String, String)>,
    /// An env file read as root, after `env`, such as a clone's credentials.
    #[serde(deserialize_with = "Option::deserialize")]
    pub env_file: Option<String>,
    /// `memory.max`, in bytes.
    pub memory: u64,
    /// `cpu.max` as a percent of one CPU.
    pub cpu_percent: u32,
    /// `pids.max`.
    pub pids: u32,
}

/// Where the runtime state of each container app lives, one directory per
/// app.
pub const CONTAINER_RUN_ROOT: &str = "/run/rakitra-containers";

/// The same for an app whose name leaves no room under
/// [`CONTAINER_RUN_ROOT`].
pub const SHORT_CONTAINER_RUN_ROOT: &str = "/run/rkc";

/// The longest `--runroot` Podman accepts.
const MAX_RUNROOT_LEN: usize = 50;

/// The directory that holds the runtime directory of the container app `app`,
/// whose `runroot` is in that one.
#[must_use]
pub fn container_run_root(app: &AppName) -> &'static str {
    let runroot = [CONTAINER_RUN_ROOT, app.as_str(), "runroot"].join("/");
    if runroot.len() <= MAX_RUNROOT_LEN {
        CONTAINER_RUN_ROOT
    } else {
        SHORT_CONTAINER_RUN_ROOT
    }
}

/// The named pipe in an app's runtime directory that the container logs of
/// one instance are written to, on a host without systemd.
#[must_use]
pub fn log_pipe_name(port: AppPort) -> String {
    format!("{port}.log.fifo")
}

/// Which cgroup under `rakitra/` a run of Podman belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum PodmanCgroup {
    /// One instance of the app: `<app>--<port>`.
    Instance(AppPort),
    /// The app's pause process, which stays while instances run: `ctr-<app>`.
    Keeper,
    /// A pull, a build, or another short task: `build-<app>`.
    Task,
}

impl PodmanCgroup {
    /// The name of the cgroup of `app`, which is also the name of the spec
    /// file without its `.json`.
    #[must_use]
    pub fn name(self, app: &AppName) -> String {
        match self {
            Self::Instance(port) => format!("{app}--{port}"),
            Self::Keeper => format!("ctr-{app}"),
            Self::Task => format!("build-{app}"),
        }
    }
}

/// One `podman` command of a [`PodmanSpec`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PodmanStep {
    /// The arguments of `podman`, as they are.
    pub args: Vec<String>,
    /// Whether the next step runs even when this one failed.
    pub ignore_failure: bool,
}

/// What `rakitra-run --podman` runs, on a host without systemd (ADR 0045).
///
/// The helper writes it, root-owned and closed to others, as
/// `<cgroup name>.json`. The program is always `podman` and runs as
/// `rk-<app>`, without `no_new_privs` so that rootless containers can map
/// their users.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PodmanSpec {
    /// The app whose user runs `podman`.
    pub app: AppName,
    /// The cgroup it runs in.
    pub cgroup: PodmanCgroup,
    /// `memory.max` of that cgroup.
    #[serde(deserialize_with = "Option::deserialize")]
    pub memory: Option<MemorySize>,
    /// `cpu.max` as a percent of one CPU.
    #[serde(deserialize_with = "Option::deserialize")]
    pub cpu_percent: Option<u32>,
    /// `pids.max` of that cgroup.
    pub pids: u32,
    /// `HOME` and working directory, an absolute path that exists.
    pub home: String,
    /// Whether the app's env file is read as root into the environment.
    pub env_file: bool,
    /// The commands that start it, run in order. The last one replaces the
    /// launcher.
    pub start: Vec<PodmanStep>,
    /// The commands that stop it, for an instance.
    pub stop: Vec<PodmanStep>,
}

/// Where the program an instance starts lives.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    rename_all = "snake_case",
    deny_unknown_fields,
    try_from = "ProgramWire"
)]
pub enum Program {
    /// A file inside the release, such as `bin/server`.
    Release(ReleasePath),
    /// A file inside a toolchain, such as `node@24.24.0/bin/node`: its first
    /// part is a [`ToolchainDir`], which the helper also writes into the
    /// unit's `PATH`.
    Toolchain(ReleasePath),
}

/// [`Program`] as it is read, before its toolchain is checked.
#[derive(Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum ProgramWire {
    Release(ReleasePath),
    Toolchain(ReleasePath),
}

/// A toolchain program whose first part is not a toolchain's directory, or
/// that names only the directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a toolchain program is a file inside a toolchain, such as node@24.24.0/bin/node")]
pub struct BadToolchainProgram;

impl TryFrom<ProgramWire> for Program {
    type Error = BadToolchainProgram;

    fn try_from(wire: ProgramWire) -> Result<Self, Self::Error> {
        match wire {
            ProgramWire::Release(path) => Ok(Self::Release(path)),
            ProgramWire::Toolchain(path) => match path.as_str().split_once('/') {
                Some((dir, _)) if dir.parse::<ToolchainDir>().is_ok() => Ok(Self::Toolchain(path)),
                _ => Err(BadToolchainProgram),
            },
        }
    }
}

/// The arguments of a start command: at most [`MAX_UNIT_ARGS`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct UnitArgs(Vec<CommandArg>);

impl UnitArgs {
    /// The arguments, in order.
    #[must_use]
    pub fn as_slice(&self) -> &[CommandArg] {
        &self.0
    }
}

/// More than [`MAX_UNIT_ARGS`] arguments.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a start command has at most 64 arguments")]
pub struct TooManyArgs;

impl TryFrom<Vec<CommandArg>> for UnitArgs {
    type Error = TooManyArgs;

    fn try_from(args: Vec<CommandArg>) -> Result<Self, Self::Error> {
        if args.len() > MAX_UNIT_ARGS {
            return Err(TooManyArgs);
        }
        Ok(Self(args))
    }
}

impl<'de> Deserialize<'de> for UnitArgs {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // The frame limit bounds the list before it is counted.
        let args = Vec::<CommandArg>::deserialize(deserializer)?;
        Self::try_from(args).map_err(serde::de::Error::custom)
    }
}

/// The static releases [`HelperRequest::PruneSites`] keeps: at most
/// [`MAX_SITE_KEEP`], so the request fits one frame.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct SiteKeep(Vec<ReleaseId>);

impl SiteKeep {
    /// The releases.
    #[must_use]
    pub fn as_slice(&self) -> &[ReleaseId] {
        &self.0
    }
}

/// More than [`MAX_SITE_KEEP`] releases.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("at most 1024 static releases can be kept at once")]
pub struct TooManySites;

impl TryFrom<Vec<ReleaseId>> for SiteKeep {
    type Error = TooManySites;

    fn try_from(releases: Vec<ReleaseId>) -> Result<Self, Self::Error> {
        if releases.len() > MAX_SITE_KEEP {
            return Err(TooManySites);
        }
        Ok(Self(releases))
    }
}

impl<'de> Deserialize<'de> for SiteKeep {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // The frame limit bounds the list before it is counted.
        let releases = Vec::<ReleaseId>::deserialize(deserializer)?;
        Self::try_from(releases).map_err(serde::de::Error::custom)
    }
}

/// The images [`HelperRequest::RemoveImages`] keeps, at most
/// [`MAX_IMAGE_KEEP`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct ImageKeep(Vec<ImageDigest>);

impl ImageKeep {
    /// The digests.
    #[must_use]
    pub fn as_slice(&self) -> &[ImageDigest] {
        &self.0
    }
}

/// More than [`MAX_IMAGE_KEEP`] digests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("at most 256 images can be kept at once")]
pub struct TooManyImages;

impl TryFrom<Vec<ImageDigest>> for ImageKeep {
    type Error = TooManyImages;

    fn try_from(digests: Vec<ImageDigest>) -> Result<Self, Self::Error> {
        if digests.len() > MAX_IMAGE_KEEP {
            return Err(TooManyImages);
        }
        Ok(Self(digests))
    }
}

impl<'de> Deserialize<'de> for ImageKeep {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // The frame limit bounds the list before it is counted.
        let digests = Vec::<ImageDigest>::deserialize(deserializer)?;
        Self::try_from(digests).map_err(serde::de::Error::custom)
    }
}

/// What [`HelperRequest::Service`] does to an instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServiceAction {
    /// Starts it, if it is not running.
    Start,
    /// Stops it, if it is running.
    Stop,
    /// Stops it if it is running, then starts it.
    Restart,
}

/// The helper's answer to a [`HelperRequest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum HelperResponse {
    /// The answer to [`HelperRequest::Ping`].
    Pong,
    /// The answer to [`HelperRequest::Version`].
    Version {
        /// The helper's package version, such as `0.1.0`.
        version: String,
        /// The IPC protocol version it speaks.
        protocol: u16,
    },
    /// The request was carried out, or there was nothing left to do.
    Done,
    /// The answer to [`HelperRequest::PullImage`] and
    /// [`HelperRequest::BuildImage`].
    Image {
        /// The digest of the downloaded image.
        digest: ImageDigest,
    },
    /// The answer to [`HelperRequest::ReadLogs`].
    Logs {
        /// The entries read, oldest first.
        entries: Vec<LogEntry>,
        /// Where to go on from: the cursor of the last entry read, the
        /// request's `after` when there was none, or nothing when the app
        /// has no log yet.
        #[serde(deserialize_with = "Option::deserialize")]
        cursor: Option<LogCursor>,
    },
    /// The answer to [`HelperRequest::ServerManagement`] and
    /// [`HelperRequest::LowerServerManagement`].
    ServerManagement {
        /// The level now.
        level: ManagementLevel,
        /// When `full` ends, in seconds since the Unix epoch.
        #[serde(deserialize_with = "Option::deserialize")]
        full_until: Option<u64>,
    },
    /// The answer to [`HelperRequest::Inventory`].
    Inventory {
        /// At most [`MAX_INVENTORY_ITEMS`](crate::MAX_INVENTORY_ITEMS)
        /// entries.
        items: Vec<InventoryItem>,
        /// Where the next page starts, when there is one.
        #[serde(deserialize_with = "Option::deserialize")]
        next: Option<u32>,
    },
    /// The answer to [`HelperRequest::ListServices`].
    Services {
        /// At most [`MAX_INVENTORY_ITEMS`](crate::MAX_INVENTORY_ITEMS).
        services: Vec<UnitInfo>,
        /// Where the next page starts, when there is one.
        #[serde(deserialize_with = "Option::deserialize")]
        next: Option<u32>,
    },
    /// The container or pod was made.
    Created {
        /// The ID the engine gave it.
        id: String,
    },
    /// The answer to [`HelperRequest::ContainerItems`].
    ItemsPresent {
        /// Whether every file is there.
        all: bool,
    },
    /// The terminal of an [`HelperRequest::OpenTerminal`] is open.
    Terminal {
        /// Names it in the requests that follow.
        session: RequestId,
    },
    /// The answer to [`HelperRequest::ReadTerminal`].
    TerminalOutput {
        /// What it printed; nothing when it stayed quiet.
        data: TerminalData,
        /// Whether it has ended: there is nothing more to read.
        closed: bool,
    },
    /// The answer to [`HelperRequest::InspectContainer`].
    Inspected {
        /// Its chosen fields.
        container: Box<ContainerDetail>,
    },
    /// The answer to [`HelperRequest::Registries`].
    Registries {
        /// Those with a login.
        registries: Vec<RegistryHost>,
    },
    /// The answer to [`HelperRequest::HostUsage`].
    HostUsage {
        /// What the host has and uses.
        host: HostUsage,
    },
    /// The answer to [`HelperRequest::AppUsage`].
    AppUsage {
        /// What the app's instances use; nothing when they cannot be
        /// measured, as for Docker containers.
        #[serde(deserialize_with = "Option::deserialize")]
        usage: Option<AppUsage>,
    },
    /// The answer to [`HelperRequest::ReadBuildLog`].
    BuildLog {
        /// What the build printed from the offset asked for, at most
        /// [`BUILD_LOG_CHUNK`] bytes of it. Empty when there is nothing more.
        text: String,
        /// Where to go on from.
        next: u64,
    },
    /// The answer to [`HelperRequest::ContainerUsage`].
    Usage {
        /// What it uses.
        usage: ContainerUsage,
    },
    /// The answer to [`HelperRequest::ContainerLogs`].
    ContainerLog {
        /// The newest lines that fit one answer, oldest first.
        lines: Vec<ContainerLogLine>,
    },
    /// The request was not carried out.
    Failed {
        /// Why not.
        reason: HelperFailure,
    },
}

/// One entry of an app's log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LogEntry {
    /// When it was written, in microseconds since the Unix epoch.
    pub time: u64,
    /// The instance that wrote it.
    pub port: AppPort,
    /// Its syslog priority, from 0 (emergency) to 7 (debug), when it has
    /// one.
    #[serde(deserialize_with = "Option::deserialize")]
    pub priority: Option<u8>,
    /// The message, cut at [`MAX_LOG_MESSAGE_LEN`] bytes. Bytes that are not
    /// UTF-8 are replaced with U+FFFD.
    pub message: String,
}

/// Why the helper did not carry out a request.
///
/// The reasons name a kind of failure, never a path or a program's output:
/// the helper's log has the details.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HelperFailure {
    /// The user or file exists, but Rakitra did not make it.
    NotRakitra,
    /// Something still uses it: a process of the user, or a unit of the app.
    InUse,
    /// The staged env file is missing, or is not a regular file owned by
    /// `rakitrad` with one link.
    StagingRefused,
    /// The staged env file is larger than [`MAX_ENV_FILE_LEN`].
    TooLarge,
    /// A system program, such as `useradd` or `systemctl`, failed.
    CommandFailed,
    /// A system program did not finish in time.
    TimedOut,
    /// Reading or writing a file failed.
    Io,
    /// A build step failed: the app's code, its dependencies, or the
    /// build's limits on time and memory.
    BuildFailed,
    /// Fetching a Git repository failed: the repository, the branch, the
    /// network, or the fetch's limits on time, memory and size.
    FetchFailed,
    /// The folder to publish is not a site: it is missing, is not a
    /// directory, or holds a file that is neither a regular file nor a
    /// directory (ADR 0020).
    SiteInvalid,
    /// The folder to publish has more entries or bytes than a site may.
    SiteTooLarge,
    /// A firewall change is already waiting to be confirmed.
    FirewallPending,
    /// There is no firewall change to confirm: none was made, or its
    /// window ran out and the old rules are back.
    NothingPending,
    /// Hardening `sshd` was refused: no login has an authorized key, so
    /// turning passwords off would lock everyone out.
    NoSshKey,
    /// A program the step needs is not installed.
    NotInstalled,
    /// The server management level does not allow it (ADR 0048).
    LevelTooLow,
    /// Rakitra made it for an app, so it is read only here.
    Protected,
    /// It reaches the host, so starting it takes the `full` level.
    ReachesHost,
    /// There is no such resource, or its engine does not answer.
    NotFound,
    /// The disk ran short: the build grew past what one app's storage may
    /// hold, or the filesystem was nearly full.
    DiskFull,
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use rakitra_core::RequestId;

    use super::*;
    use crate::Envelope;

    #[test]
    fn an_ssh_port_gives_back_the_number_it_was_made_from() {
        assert_eq!(SshPort::try_from(2222).unwrap().get(), 2222);
        assert_eq!(SshPort::try_from(22).unwrap().get(), 22);
    }

    #[test]
    fn unit_names_are_built_from_the_app_and_port() {
        assert_eq!(unit_name(&app(), port()), "rakitra-web--20001.service");
        assert_eq!(unit_prefix(&app()), "rakitra-web--");
    }

    #[test]
    fn helper_limits_are_64_kib_and_5_seconds() {
        let limits = helper_limits();

        assert_eq!(limits.max_len(), 65_536);
        assert_eq!(limits.timeout(), Duration::from_secs(5));
    }

    #[test]
    fn builds_are_awaited_for_the_build_the_load_and_the_answer() {
        let limits = build_answer_limits();
        assert_eq!(limits.max_len(), 65_536);
        assert_eq!(limits.timeout(), Duration::from_secs(2250));
        let build = HelperRequest::RunBuild {
            spec: serde_json::from_str(&format!(
                r#"{{"app":"web","deployment":"{RELEASE}","toolchain":"go@1.27.5","steps":["npm_ci"]}}"#
            ))
            .unwrap(),
        };
        assert_eq!(build.answer_limits().timeout(), Duration::from_secs(2250));
        for other in [
            HelperRequest::Ping,
            HelperRequest::RemoveAppData { app: app() },
            HelperRequest::ReadLogs {
                app: app(),
                after: None,
                max: LogLines::MIN,
            },
            HelperRequest::RemoveSite {
                release: RELEASE.parse().unwrap(),
            },
            HelperRequest::PruneSites {
                keep: SiteKeep::default(),
            },
        ] {
            assert_eq!(other.answer_limits().timeout(), Duration::from_secs(150));
        }
        let publish = HelperRequest::PublishSite {
            app: app(),
            deployment: RELEASE.parse().unwrap(),
            release: RELEASE.parse().unwrap(),
            dir: None,
        };
        assert_eq!(publish.answer_limits().timeout(), Duration::from_secs(600));
        assert_eq!(site_answer_limits().max_len(), 65_536);
    }

    #[test]
    fn fetches_are_awaited_for_their_limit_and_150_seconds() {
        assert_eq!(FETCH_TIME_LIMIT, Duration::from_mins(10));
        let limits = fetch_answer_limits();
        assert_eq!(limits.max_len(), 65_536);
        assert_eq!(limits.timeout(), Duration::from_secs(750));
        let fetch = HelperRequest::FetchGit { spec: fetch_spec() };
        assert_eq!(fetch.answer_limits().timeout(), Duration::from_secs(750));
    }

    fn fetch_spec() -> FetchSpec {
        FetchSpec {
            app: app(),
            deployment: RELEASE.parse().unwrap(),
            url: "https://example.com/team/web.git".parse().unwrap(),
            branch: "main".parse().unwrap(),
            auth: None,
        }
    }

    #[test]
    fn a_fetch_spec_refuses_what_its_types_refuse() {
        let json = |url: &str, branch: &str| {
            format!(
                r#"{{"fetch_git":{{"spec":{{"app":"web","deployment":"{RELEASE}","url":"{url}","branch":"{branch}","auth":null}}}}}}"#
            )
        };
        let good = json("https://example.com/team/web.git", "main");
        assert!(serde_json::from_str::<HelperRequest>(&good).is_ok());
        for bad in [
            json("http://example.com/team/web.git", "main"),
            json("https://user:pw@example.com/web", "main"),
            json("https://example.com/%2e%2e/web", "main"),
            json("https://example.com/team/web.git", "--upload-pack=x"),
            json("https://example.com/team/web.git", "HEAD"),
            good.replace(r#""branch""#, r#""extra":1,"branch""#),
        ] {
            assert!(
                serde_json::from_str::<HelperRequest>(&bad).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn answers_are_awaited_for_150_seconds() {
        let limits = helper_answer_limits();

        assert_eq!(limits.max_len(), 65_536);
        assert_eq!(limits.timeout(), Duration::from_secs(150));
    }

    fn app() -> AppName {
        "web".parse().unwrap()
    }

    fn port() -> AppPort {
        "20001".parse().unwrap()
    }

    const RELEASE: &str = "0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e9f";

    fn spec() -> UnitSpec {
        UnitSpec {
            app: app(),
            port: port(),
            release: RELEASE.parse().unwrap(),
            program: Program::Toolchain("node@22.0.0/bin/node".parse().unwrap()),
            args: vec!["server.js".parse().unwrap()].try_into().unwrap(),
            memory: Some("256M".parse().unwrap()),
            cpu: None,
        }
    }

    fn spec_json() -> String {
        format!(
            r#"{{"app":"web","port":20001,"release":"{RELEASE}","program":{{"toolchain":"node@22.0.0/bin/node"}},"args":["server.js"],"memory":"256M","cpu":null}}"#
        )
    }

    /// Each request serialises to its documented body and parses back.
    fn assert_json_forms(cases: impl IntoIterator<Item = (HelperRequest, String)>) {
        for (request, json) in cases {
            let payload = Envelope::new(RequestId::generate(), request.clone())
                .to_payload(helper_limits())
                .unwrap();
            let text = String::from_utf8(payload.to_vec()).unwrap();
            assert!(text.ends_with(&format!(r#""body":{json}}}"#)), "{text}");
            assert_eq!(
                serde_json::from_str::<HelperRequest>(&json).unwrap(),
                request
            );
        }
    }

    #[test]
    fn requests_have_the_documented_json_form() {
        assert_json_forms([
            (HelperRequest::Ping, r#""ping""#.to_owned()),
            (HelperRequest::Version, r#""version""#.to_owned()),
            (
                HelperRequest::ApplyFirewall {
                    ssh_port: SshPort::try_from(2222).unwrap(),
                },
                r#"{"apply_firewall":{"ssh_port":2222}}"#.to_owned(),
            ),
            (
                HelperRequest::ConfirmFirewall,
                r#""confirm_firewall""#.to_owned(),
            ),
            (
                HelperRequest::Harden {
                    step: HardenStep::AutoUpdates,
                },
                r#"{"harden":{"step":"auto_updates"}}"#.to_owned(),
            ),
            (
                HelperRequest::CreateAppUser { app: app() },
                r#"{"create_app_user":{"app":"web"}}"#.to_owned(),
            ),
            (
                HelperRequest::DeleteAppUser { app: app() },
                r#"{"delete_app_user":{"app":"web"}}"#.to_owned(),
            ),
            (
                HelperRequest::AllocateSubIds { app: app() },
                r#"{"allocate_sub_ids":{"app":"web"}}"#.to_owned(),
            ),
            (
                HelperRequest::WriteUnit { spec: spec() },
                format!(r#"{{"write_unit":{{"spec":{}}}}}"#, spec_json()),
            ),
            (
                HelperRequest::RemoveUnit {
                    app: app(),
                    port: port(),
                },
                r#"{"remove_unit":{"app":"web","port":20001}}"#.to_owned(),
            ),
            (
                HelperRequest::Service {
                    app: app(),
                    port: port(),
                    action: ServiceAction::Restart,
                },
                r#"{"service":{"app":"web","port":20001,"action":"restart"}}"#.to_owned(),
            ),
            (
                HelperRequest::InstallEnvFile { app: app() },
                r#"{"install_env_file":{"app":"web"}}"#.to_owned(),
            ),
            (
                HelperRequest::RemoveAppData { app: app() },
                r#"{"remove_app_data":{"app":"web"}}"#.to_owned(),
            ),
        ]);
    }

    #[test]
    fn site_log_and_fetch_requests_have_the_documented_json_form() {
        assert_json_forms([
            (
                HelperRequest::PublishSite {
                    app: app(),
                    deployment: RELEASE.parse().unwrap(),
                    release: RELEASE.parse().unwrap(),
                    dir: Some("dist".parse().unwrap()),
                },
                format!(
                    r#"{{"publish_site":{{"app":"web","deployment":"{RELEASE}","release":"{RELEASE}","dir":"dist"}}}}"#
                ),
            ),
            (
                HelperRequest::PublishSite {
                    app: app(),
                    deployment: RELEASE.parse().unwrap(),
                    release: RELEASE.parse().unwrap(),
                    dir: None,
                },
                format!(
                    r#"{{"publish_site":{{"app":"web","deployment":"{RELEASE}","release":"{RELEASE}","dir":null}}}}"#
                ),
            ),
            (
                HelperRequest::RemoveSite {
                    release: RELEASE.parse().unwrap(),
                },
                format!(r#"{{"remove_site":{{"release":"{RELEASE}"}}}}"#),
            ),
            (
                HelperRequest::ReadLogs {
                    app: app(),
                    after: Some("s=1;i=2".parse().unwrap()),
                    max: LogLines::DEFAULT,
                },
                r#"{"read_logs":{"app":"web","after":"s=1;i=2","max":100}}"#.to_owned(),
            ),
            (
                HelperRequest::ReadLogs {
                    app: app(),
                    after: None,
                    max: LogLines::MAX,
                },
                r#"{"read_logs":{"app":"web","after":null,"max":200}}"#.to_owned(),
            ),
            (
                HelperRequest::FetchGit { spec: fetch_spec() },
                format!(
                    r#"{{"fetch_git":{{"spec":{{"app":"web","deployment":"{RELEASE}","url":"https://example.com/team/web.git","branch":"main","auth":null}}}}}}"#
                ),
            ),
        ]);
    }

    #[test]
    fn every_action_and_program_kind_has_its_name() {
        for (action, json) in [
            (ServiceAction::Start, r#""start""#),
            (ServiceAction::Stop, r#""stop""#),
            (ServiceAction::Restart, r#""restart""#),
        ] {
            assert_eq!(serde_json::to_string(&action).unwrap(), json);
            assert_eq!(serde_json::from_str::<ServiceAction>(json).unwrap(), action);
        }
        let release = Program::Release("bin/server".parse().unwrap());
        assert_eq!(
            serde_json::to_string(&release).unwrap(),
            r#"{"release":"bin/server"}"#
        );
    }

    #[test]
    fn a_prune_keeps_up_to_1024_releases_and_fits_a_frame() {
        let release: ReleaseId = RELEASE.parse().unwrap();
        let most = SiteKeep::try_from(vec![release; MAX_SITE_KEEP]).unwrap();
        assert_eq!(most.as_slice().len(), 1024);
        assert_eq!(
            SiteKeep::try_from(vec![release; MAX_SITE_KEEP + 1]),
            Err(TooManySites)
        );

        let one = HelperRequest::PruneSites {
            keep: SiteKeep::try_from(vec![release]).unwrap(),
        };
        assert_eq!(
            serde_json::to_string(&one).unwrap(),
            format!(r#"{{"prune_sites":{{"keep":["{RELEASE}"]}}}}"#)
        );
        let none = HelperRequest::PruneSites {
            keep: SiteKeep::default(),
        };
        assert_eq!(
            serde_json::to_string(&none).unwrap(),
            r#"{"prune_sites":{"keep":[]}}"#
        );

        let json = |count: usize| {
            let ids = vec![format!(r#""{RELEASE}""#); count].join(",");
            format!(r#"{{"keep":[{ids}]}}"#)
        };
        let request = |count: usize| format!(r#"{{"prune_sites":{}}}"#, json(count));
        assert!(serde_json::from_str::<HelperRequest>(&request(1024)).is_ok());
        assert!(request(1024).len() < HELPER_MAX_FRAME_LEN);
        let error = serde_json::from_str::<HelperRequest>(&request(1025)).unwrap_err();
        assert!(error.to_string().contains("at most 1024"), "{error}");
    }

    fn job_json(extra: &str) -> String {
        format!(
            r#"{{"app":"web","program":"/bin/cp","args":["-R","a","b"],"workdir":"/tmp","readable":["/srv/x"],"writable":"/var/cache/x","env":[["HOME","/tmp"]],"env_file":null,"memory":1073741824,"cpu_percent":200,"pids":512{extra}}}"#
        )
    }

    #[test]
    fn a_job_spec_round_trips() {
        let spec: JobSpec = serde_json::from_str(&job_json("")).unwrap();
        assert_eq!(spec.app.as_str(), "web");
        assert_eq!(spec.env, [("HOME".to_owned(), "/tmp".to_owned())]);
        assert_eq!(spec.env_file, None);
        let again: JobSpec = serde_json::from_str(&serde_json::to_string(&spec).unwrap()).unwrap();
        assert_eq!(again, spec);
    }

    #[test]
    fn a_job_spec_refuses_unknown_and_missing_fields() {
        assert!(serde_json::from_str::<JobSpec>(&job_json(r#","shell":"sh""#)).is_err());
        let missing = job_json("").replace(r#""env_file":null,"#, "");
        assert!(serde_json::from_str::<JobSpec>(&missing).is_err());
        let bad_app = job_json("").replace(r#""app":"web""#, r#""app":"../x""#);
        assert!(serde_json::from_str::<JobSpec>(&bad_app).is_err());
    }

    #[test]
    fn a_unit_spec_takes_up_to_64_arguments() {
        let arg: CommandArg = "a".parse().unwrap();
        let most = UnitArgs::try_from(vec![arg.clone(); MAX_UNIT_ARGS]).unwrap();
        assert_eq!(most.as_slice().len(), 64);
        assert_eq!(
            UnitArgs::try_from(vec![arg; MAX_UNIT_ARGS + 1]),
            Err(TooManyArgs)
        );
        let none: &[CommandArg] = &[];
        assert_eq!(UnitArgs::default().as_slice(), none);

        let json = |count: usize| {
            let args = vec![r#""a""#; count].join(",");
            spec_json().replace(r#"["server.js"]"#, &format!("[{args}]"))
        };
        assert!(serde_json::from_str::<UnitSpec>(&json(0)).is_ok());
        assert!(serde_json::from_str::<UnitSpec>(&json(64)).is_ok());
        let error = serde_json::from_str::<UnitSpec>(&json(65)).unwrap_err();
        assert!(
            error.to_string().contains("at most 64 arguments"),
            "{error}"
        );
    }

    #[test]
    fn a_unit_spec_refuses_what_its_types_refuse() {
        let good = spec_json();
        let cases = [
            // The limits must be written, even when there is none.
            good.replace(r#","cpu":null"#, ""),
            good.replace(r#","memory":"256M""#, ""),
            good.replace(r#""app":"web""#, r#""app":"Web""#),
            good.replace(r#""app":"web""#, r#""app":"web--1""#),
            good.replace("20001", "8080"),
            good.replace("20001", r#""20001""#),
            good.replace(RELEASE, "latest"),
            good.replace("node@22.0.0/bin/node", "/usr/bin/node"),
            good.replace("node@22.0.0/bin/node", "../bin/sh"),
            good.replace("node@22.0.0/bin/node", "node@22/bin/node"),
            good.replace("node@22.0.0/bin/node", "x NODE_OPTIONS=x/bin/node"),
            good.replace("node@22.0.0/bin/node", "%h@1.2.3/bin/node"),
            good.replace("node@22.0.0/bin/node", "node@22.0.0"),
            good.replace(r#"{"toolchain""#, r#"{"system""#),
            good.replace(
                r#""server.js""#,
                r#""a
b""#,
            ),
            good.replace(r#""server.js""#, r#""""#),
            good.replace(r#""256M""#, r#""256MB""#),
            good.replace(r#""cpu":null"#, r#""cpu":"0%""#),
            good.replace(r#""cpu":null"#, r#""cpu":null,"user":"root""#),
            good.replace(r#""args":["server.js"]"#, r#""args":"server.js""#),
        ];
        for json in cases {
            let result = serde_json::from_str::<UnitSpec>(&json);
            assert!(result.is_err(), "{json} was accepted as {result:?}");
        }
    }

    #[test]
    fn responses_round_trip() {
        let id = RequestId::generate();
        for response in [
            HelperResponse::Pong,
            HelperResponse::Done,
            HelperResponse::Failed {
                reason: HelperFailure::InUse,
            },
            HelperResponse::Version {
                version: "0.1.0".to_owned(),
                protocol: 3,
            },
            HelperResponse::Logs {
                entries: vec![entry()],
                cursor: Some("s=1".parse().unwrap()),
            },
            HelperResponse::Logs {
                entries: Vec::new(),
                cursor: None,
            },
        ] {
            let envelope = Envelope::new(id, response);
            let payload = envelope.to_payload(helper_limits()).unwrap();
            assert_eq!(Envelope::from_payload(&payload).unwrap(), envelope);
        }
    }

    fn entry() -> LogEntry {
        LogEntry {
            time: 1_765_000_000_000_000,
            port: port(),
            priority: Some(6),
            message: "listening".to_owned(),
        }
    }

    #[test]
    fn read_logs_refuses_what_its_types_refuse() {
        let good = r#"{"read_logs":{"app":"web","after":"s=1","max":100}}"#;
        assert!(serde_json::from_str::<HelperRequest>(good).is_ok());
        for bad in [
            // The cursor must be written, even when there is none.
            good.replace(r#""after":"s=1","#, ""),
            good.replace("s=1", "s=1 --since=x"),
            good.replace("s=1", "--merge"),
            good.replace(r#""s=1""#, r#""""#),
            good.replace("100", "0"),
            good.replace("100", "201"),
            good.replace("100", r#""100""#),
            good.replace(r#""max":100"#, r#""max":100,"unit":"ssh.service""#),
            good.replace(r#""app":"web""#, r#""app":"web--*""#),
            good.replace(r#""app":"web""#, r#""app":"*""#),
        ] {
            assert!(
                serde_json::from_str::<HelperRequest>(&bad).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn logs_have_the_documented_json_form() {
        let response = HelperResponse::Logs {
            entries: vec![entry()],
            cursor: Some("s=1".parse().unwrap()),
        };
        let json = r#"{"logs":{"entries":[{"time":1765000000000000,"port":20001,"priority":6,"message":"listening"}],"cursor":"s=1"}}"#;
        assert_eq!(serde_json::to_string(&response).unwrap(), json);
        assert_eq!(
            serde_json::from_str::<HelperResponse>(json).unwrap(),
            response
        );
        for bad in [
            json.replace(r#","cursor":"s=1""#, ""),
            json.replace(r#""priority":6,"#, ""),
            json.replace(
                r#""message":"listening""#,
                r#""message":"listening","unit":"x""#,
            ),
            json.replace("20001", "22"),
            json.replace(r#""s=1""#, r#""s 1""#),
        ] {
            assert!(
                serde_json::from_str::<HelperResponse>(&bad).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn a_full_logs_answer_fits_one_frame() {
        // The worst message: every byte a control character that JSON
        // writes as \u00XX, six bytes for one.
        let worst = LogEntry {
            time: u64::MAX,
            port: AppPort::MAX,
            priority: Some(7),
            message: "\u{1}".repeat(MAX_LOG_MESSAGE_LEN),
        };
        let one = serde_json::to_vec(&worst).unwrap().len();
        assert!(one < MAX_LOG_ENTRIES_LEN, "{one}");
        let count = MAX_LOG_ENTRIES_LEN / (one + 1);
        let response = HelperResponse::Logs {
            entries: vec![worst; count],
            cursor: Some("a".repeat(256).parse().unwrap()),
        };
        let payload = Envelope::new(RequestId::generate(), response)
            .to_payload(helper_limits())
            .unwrap();
        assert!(payload.len() <= HELPER_MAX_FRAME_LEN);
    }

    #[test]
    fn version_response_json_is_explicit() {
        let response = HelperResponse::Version {
            version: "0.1.0".to_owned(),
            protocol: 3,
        };

        assert_eq!(
            serde_json::to_string(&response).unwrap(),
            r#"{"version":{"version":"0.1.0","protocol":3}}"#
        );
    }

    #[test]
    fn failures_have_the_documented_json_form() {
        for (reason, name) in [
            (HelperFailure::NotRakitra, "not_rakitra"),
            (HelperFailure::DiskFull, "disk_full"),
            (HelperFailure::InUse, "in_use"),
            (HelperFailure::StagingRefused, "staging_refused"),
            (HelperFailure::TooLarge, "too_large"),
            (HelperFailure::CommandFailed, "command_failed"),
            (HelperFailure::TimedOut, "timed_out"),
            (HelperFailure::Io, "io"),
            (HelperFailure::BuildFailed, "build_failed"),
            (HelperFailure::FetchFailed, "fetch_failed"),
            (HelperFailure::LevelTooLow, "level_too_low"),
            (HelperFailure::Protected, "protected"),
            (HelperFailure::ReachesHost, "reaches_host"),
            (HelperFailure::NotFound, "not_found"),
        ] {
            let response = HelperResponse::Failed { reason };
            let json = format!(r#"{{"failed":{{"reason":"{name}"}}}}"#);
            assert_eq!(serde_json::to_string(&response).unwrap(), json);
            assert_eq!(
                serde_json::from_str::<HelperResponse>(&json).unwrap(),
                response
            );
        }
        assert_eq!(
            serde_json::to_string(&HelperResponse::Done).unwrap(),
            r#""done""#
        );
    }

    #[test]
    fn a_log_message_is_cut_at_4_kib() {
        assert_eq!(MAX_LOG_MESSAGE_LEN, 4096);
    }

    #[test]
    fn the_env_file_limit_is_2_mib() {
        assert_eq!(MAX_ENV_FILE_LEN, 2_097_152);
    }

    #[test]
    fn anything_outside_the_allowlist_is_refused() {
        let cases = [
            r#""reboot""#,
            r#""PING""#,
            r#"{"ping":{}}"#,
            r#"{"version":{"verbose":true}}"#,
            r#"["ping"]"#,
            "null",
            r#"{"run":{"command":"id"}}"#,
            r#"{"create_app_user":{"app":"web","uid":0}}"#,
            r#"{"create_app_user":{"user":"root"}}"#,
            r#"{"create_app_user":{}}"#,
            r#""create_app_user""#,
            r#"{"allocate_sub_ids":{}}"#,
            r#"{"allocate_sub_ids":{"app":"web","start":0}}"#,
            r#"{"allocate_sub_ids":{"app":"../web"}}"#,
            r#"{"remove_unit":{"app":"web"}}"#,
            r#"{"remove_unit":{"app":"web","port":19999}}"#,
            r#"{"service":{"app":"web","port":20001,"action":"enable"}}"#,
            r#"{"service":{"app":"web","port":20001,"action":"Start"}}"#,
            r#"{"install_env_file":{"app":"web","staging":"/etc/shadow"}}"#,
            r#"{"remove_app_data":{"app":"../etc"}}"#,
            r#"{"publish_site":{"app":"web","deployment":"0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e9f","release":"0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e9f"}}"#,
            r#"{"publish_site":{"app":"web","deployment":"0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e9f","release":"0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e9f","dir":"../etc"}}"#,
            r#"{"publish_site":{"app":"web","deployment":"0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e9f","release":"0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e9f","dir":"/etc"}}"#,
            r#"{"publish_site":{"app":"web","deployment":"0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e9f","release":"../x","dir":null}}"#,
            r#"{"publish_site":{"app":"web","deployment":"0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e9f","release":"0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e9f","dir":null,"to":"/etc"}}"#,
            r#"{"remove_site":{"release":"../../etc"}}"#,
            r#"{"remove_site":{"release":"0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e9f","path":"/"}}"#,
            r#"{"write_unit":{"spec":null}}"#,
            r#"{"write_unit":{"unit":"[Service]\nUser=root"}}"#,
        ];
        for body in cases {
            let result = serde_json::from_str::<HelperRequest>(body);
            assert!(result.is_err(), "{body} was accepted as {result:?}");
        }
    }

    #[test]
    fn serde_alternative_form_of_a_unit_variant_means_the_same_request() {
        // serde_json also reads {"ping":null} as the unit variant. It names
        // the same allowlisted request, so it grants nothing new.
        assert_eq!(
            serde_json::from_str::<HelperRequest>(r#"{"ping":null}"#).unwrap(),
            HelperRequest::Ping
        );
    }

    #[test]
    fn version_response_requires_both_fields() {
        for json in [
            r#"{"version":{"version":"0.1.0"}}"#,
            r#"{"version":{"protocol":3}}"#,
        ] {
            assert!(
                serde_json::from_str::<HelperResponse>(json).is_err(),
                "{json}"
            );
        }
    }

    #[test]
    fn host_requests_refuse_what_they_do_not_name() {
        for json in [
            r#"{"apply_firewall":{"ssh_port":80}}"#,
            r#"{"apply_firewall":{"ssh_port":22000}}"#,
            r#"{"apply_firewall":{"ssh_port":0}}"#,
            r#"{"apply_firewall":{"ssh_port":22,"extra":1}}"#,
            r#"{"apply_firewall":{}}"#,
            r#"{"harden":{"step":"reboot"}}"#,
            r#"{"harden":{"step":"ssh","path":"/etc/passwd"}}"#,
            r#"{"confirm_firewall":{}}"#,
        ] {
            assert!(
                serde_json::from_str::<HelperRequest>(json).is_err(),
                "{json}"
            );
        }
    }

    #[test]
    fn the_firewall_window_is_a_minute() {
        assert_eq!(FIREWALL_CONFIRM_WINDOW, Duration::from_secs(60));
        assert!(APP_PORT_RANGE.contains(&20_000) && APP_PORT_RANGE.contains(&29_999));
    }

    const DIGEST: &str = "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    #[test]
    fn image_requests_have_a_fixed_wire_form() {
        let pull = HelperRequest::PullImage {
            app: app(),
            engine: ContainerEngine::Docker,
            image: "docker.io/library/nginx:1.27".parse().unwrap(),
            memory: "384M".parse().unwrap(),
        };
        assert_eq!(
            serde_json::to_string(&pull).unwrap(),
            r#"{"pull_image":{"app":"web","engine":"docker","image":"docker.io/library/nginx:1.27","memory":"384M"}}"#
        );
        let remove = HelperRequest::RemoveImages {
            app: app(),
            engine: ContainerEngine::Podman,
            keep: ImageKeep::try_from(vec![DIGEST.parse().unwrap()]).unwrap(),
        };
        let text = serde_json::to_string(&remove).unwrap();
        assert_eq!(
            text,
            format!(r#"{{"remove_images":{{"app":"web","engine":"podman","keep":["{DIGEST}"]}}}}"#)
        );
        assert_eq!(
            serde_json::from_str::<HelperRequest>(&text).unwrap(),
            remove
        );
        for request in [pull, remove] {
            assert_eq!(request.answer_limits().timeout(), Duration::from_secs(750));
        }
    }

    #[test]
    fn a_pulled_image_is_answered_with_its_digest() {
        let response = HelperResponse::Image {
            digest: DIGEST.parse().unwrap(),
        };
        let text = format!(r#"{{"image":{{"digest":"{DIGEST}"}}}}"#);
        assert_eq!(serde_json::to_string(&response).unwrap(), text);
        assert_eq!(
            serde_json::from_str::<HelperResponse>(&text).unwrap(),
            response
        );
    }

    #[test]
    fn image_requests_refuse_what_is_not_an_image_or_a_digest() {
        for bad in [
            r#"{"pull_image":{"app":"web","engine":"podman","image":"nginx","memory":"384M"}}"#,
            r#"{"pull_image":{"app":"web","engine":"podman","image":"docker.io/library/nginx"}}"#,
            r#"{"pull_image":{"app":"web","engine":"podman","image":"docker.io/library/nginx","memory":"384M","x":1}}"#,
            r#"{"remove_images":{"app":"web","engine":"podman","keep":["latest"]}}"#,
            r#"{"remove_images":{"app":"web","engine":"podman"}}"#,
            r#"{"remove_images":{"app":"web","engine":"lxc","keep":[]}}"#,
        ] {
            assert!(serde_json::from_str::<HelperRequest>(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn at_most_256_images_are_kept_at_once() {
        let digest: ImageDigest = DIGEST.parse().unwrap();
        let most = ImageKeep::try_from(vec![digest.clone(); MAX_IMAGE_KEEP]).unwrap();
        assert_eq!(most.as_slice().len(), 256);
        assert_eq!(
            ImageKeep::try_from(vec![digest; MAX_IMAGE_KEEP + 1]),
            Err(TooManyImages)
        );
    }

    const CONTAINER_UNIT: &str = concat!(
        r#"{"write_container_unit":{"spec":{"app":"web","engine":"podman","port":20001,"#,
        r#""release":"0193e4c0-8f3a-7c3e-9b1a-2f4d5e6a7b8d","#,
        r#""run":{"image":"docker.io/library/nginx@sha256:"#,
        r#"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"},"#,
        r#""container_port":80,"memory":null,"cpu":null,"env":["DATABASE_URL"],"#,
        r#""writable_root":false,"capabilities":["NET_BIND_SERVICE"]}}}"#
    );

    #[test]
    fn a_container_unit_has_a_fixed_wire_form() {
        let request: HelperRequest = serde_json::from_str(CONTAINER_UNIT).unwrap();

        assert_eq!(serde_json::to_string(&request).unwrap(), CONTAINER_UNIT);
    }

    #[test]
    fn a_container_unit_takes_only_what_the_helper_can_vouch_for() {
        for (from, to) in [
            ("@sha256:0123", ":latest@sha256:0123"),
            (r#""container_port":80"#, r#""container_port":0"#),
            (r#""env":["DATABASE_URL"]"#, r#""env":["LD_PRELOAD"]"#),
            (r#""env":["DATABASE_URL"]"#, r#""env":["A=B"]"#),
            (r#"["NET_BIND_SERVICE"]"#, r#"["SYS_ADMIN"]"#),
            (r#""memory":null,"#, ""),
            (
                r#""writable_root":false"#,
                r#""writable_root":false,"volume":"/:/h""#,
            ),
        ] {
            let bad = CONTAINER_UNIT.replacen(from, to, 1);
            assert_ne!(bad, CONTAINER_UNIT, "{from}");
            assert!(
                serde_json::from_str::<HelperRequest>(&bad).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn at_most_512_variables_reach_a_container() {
        let name: EnvVarName = "A".parse().unwrap();
        assert!(ContainerEnv::try_from(vec![name.clone(); MAX_CONTAINER_ENV]).is_ok());
        assert_eq!(
            ContainerEnv::try_from(vec![name; MAX_CONTAINER_ENV + 1]),
            Err(ContainerEnvError::TooMany)
        );
    }

    fn podman_json(extra: &str) -> String {
        format!(
            r#"{{"app":"web","cgroup":{{"instance":20001}},"memory":null,"cpu_percent":null,"pids":512,"home":"/h","env_file":true,"start":[{{"args":["ps"],"ignore_failure":false}}],"stop":[]{extra}}}"#
        )
    }

    #[test]
    fn a_podman_spec_round_trips_and_refuses_what_it_does_not_know() {
        let spec: PodmanSpec = serde_json::from_str(&podman_json("")).unwrap();
        let again: PodmanSpec =
            serde_json::from_str(&serde_json::to_string(&spec).unwrap()).unwrap();

        assert_eq!(spec, again);
        assert!(serde_json::from_str::<PodmanSpec>(&podman_json(r#","program":"sh""#)).is_err());
        let missing = podman_json("").replace(r#""memory":null,"#, "");
        assert!(serde_json::from_str::<PodmanSpec>(&missing).is_err());
        let low_port = podman_json("").replace("20001", "80");
        assert!(serde_json::from_str::<PodmanSpec>(&low_port).is_err());
    }

    #[test]
    fn a_podman_cgroup_is_named_after_its_use() {
        let app: AppName = "web".parse().unwrap();
        let port = AppPort::try_from(20001).unwrap();

        assert_eq!(PodmanCgroup::Instance(port).name(&app), "web--20001");
        assert_eq!(PodmanCgroup::Keeper.name(&app), "ctr-web");
        assert_eq!(PodmanCgroup::Task.name(&app), "build-web");
        assert_eq!(log_pipe_name(port), "20001.log.fifo");
    }
}
