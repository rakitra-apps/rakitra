//! Container apps that run on Docker (ADR 0047).
//!
//! Docker is the server owner's: Rakitra neither installs nor configures it.
//! The helper is root and runs the `docker` client with arguments it writes
//! itself, so `rakitrad` never reaches the daemon. An instance is a unit
//! that runs an attached `docker run`, which puts its log in the journal and
//! lets systemd restart it. Its container runs as the IDs of `rk-<app>`,
//! with every capability dropped and a read-only root, on a network of its
//! own.
//!
//! Images are built with rootless Podman and copied into Docker. Docker's
//! store is one for the whole server, so every image an app runs has a tag
//! under the app's own name, and only those tags are ever removed.

use std::fmt::Write as _;
use std::io::ErrorKind;
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::time::Duration;

use rakitra_core::{AppName, ImageDigest, ImageRef, PinnedImage};
use rakitra_ipc::helper::{
    ContainerRun, ContainerUnitSpec, HelperFailure, LOAD_TIME_LIMIT, PULL_TIME_LIMIT, unit_name,
};
use tracing::warn;

use crate::app_dirs::Ids;
use crate::connections;
use crate::containers::{self, Podman};
use crate::env_file::DOCKER_DIR;
use crate::manager::Init;
use crate::runner::{DOCKER, Runner, SystemCommand};
use crate::system::{Failure, System, blocking, write_atomic};
use crate::unit::{APP_LOG_FIELD, CONNECT_DIR, ENV_DIR, exec_word, reload};

/// The options every `docker` gets: the local daemon, and no settings of
/// root's, which the sandbox of a unit hides anyway.
/// How long the daemon has to say that it is there.
const PROBE_TIME_LIMIT: Duration = Duration::from_secs(5);

const OPTIONS: [&str; 2] = [
    "--host=unix:///var/run/docker.sock",
    "--config=/nonexistent",
];

/// How long a command that neither pulls nor copies may take.
const SMALL_TIME_LIMIT: Duration = Duration::from_secs(60);

/// The memory of the `podman save` that feeds Docker.
const SAVE_MEMORY: u64 = 512 << 20;

/// The most processes the container may have.
const CONTAINER_PIDS: u32 = 128;

/// What the tag of a pulled image starts with; its digest follows. A built
/// image is tagged with its deployment.
const PULLED: &str = "pulled-";

/// The repository of the images Rakitra builds.
const OWN_REPOSITORY: &str = "localhost/rakitra/";

/// The sandbox of an instance's unit, which only talks to Docker's socket.
const SANDBOX: &str = "NoNewPrivileges=yes
CapabilityBoundingSet=
ProtectSystem=strict
ProtectHome=yes
PrivateTmp=yes
PrivateDevices=yes
ProtectKernelTunables=yes
ProtectKernelModules=yes
ProtectControlGroups=yes
RestrictNamespaces=yes
RestrictAddressFamilies=AF_UNIX
IPAddressDeny=any
SystemCallFilter=@system-service";

/// Refuses when the server cannot run Docker apps: they need systemd and
/// Docker.
pub(crate) fn require_docker<R>(system: &System<R>) -> Result<(), Failure> {
    if system.init != Init::Systemd {
        return Err(Failure::new(
            HelperFailure::NotInstalled,
            "Docker apps need systemd",
        ));
    }
    if !system.paths.docker.is_file() {
        return Err(Failure::new(
            HelperFailure::NotInstalled,
            format!(
                "{} is missing: install Docker to run Docker apps",
                system.paths.docker.display()
            ),
        ));
    }
    Ok(())
}

/// The file that says `app` has things in Docker.
fn marker<R>(system: &System<R>, app: &AppName) -> PathBuf {
    system.paths.env.join(format!("{app}.docker"))
}

/// Whether `app` runs, or ran, on Docker.
pub(crate) fn is_marked<R>(system: &System<R>, app: &AppName) -> bool {
    marker(system, app).symlink_metadata().is_ok()
}

async fn mark<R>(system: &System<R>, app: &AppName) -> Result<(), Failure> {
    if is_marked(system, app) {
        return Ok(());
    }
    let dir = system.paths.env.clone();
    let name = format!("{app}.docker");
    blocking(move || write_atomic(&dir, &name, b"", 0o600)).await
}

pub(crate) fn docker<I, S>(args: I) -> SystemCommand
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let words = OPTIONS
        .iter()
        .map(|word| (*word).to_owned())
        .chain(args.into_iter().map(|arg| arg.as_ref().to_owned()));
    SystemCommand::new(DOCKER, words).with_timeout(SMALL_TIME_LIMIT)
}

async fn run<R: Runner>(system: &System<R>, args: &[&str], what: &str) -> Result<(), Failure> {
    system
        .runner
        .run(&docker(args))
        .await
        .map_err(|error| Failure::run(what, &error))
}

async fn read<R: Runner>(
    system: &System<R>,
    args: &[&str],
    what: &str,
) -> Result<Vec<String>, Failure> {
    containers::output(system, &docker(args), what).await
}

fn unreadable() -> Failure {
    Failure::new(
        HelperFailure::CommandFailed,
        "docker did not answer as asked",
    )
}

/// The network of `app`, of its own.
fn network_name(app: &AppName) -> String {
    format!("rakitra-{app}")
}

/// The repository under which the app's images are tagged.
fn repository(app: &AppName) -> String {
    format!("{OWN_REPOSITORY}{app}")
}

fn pulled_tag(app: &AppName, digest: &str) -> String {
    let hex = digest.strip_prefix("sha256:").unwrap_or(digest);
    format!("{}:{PULLED}{hex}", repository(app))
}

/// The name Docker runs `image` by: a built image by its ID, a pulled one by
/// the app's own tag.
fn reference(app: &AppName, image: &PinnedImage) -> String {
    if image.as_str().starts_with(OWN_REPOSITORY) {
        image.digest().to_owned()
    } else {
        pulled_tag(app, image.digest())
    }
}

/// The repository of `image` as Docker writes it, without tag or digest.
fn short_repository(image: &str) -> &str {
    let name = image.split_once('@').map_or(image, |(name, _)| name);
    let slash = name.rfind('/').map_or(0, |at| at.saturating_add(1));
    let name = match name[slash..].find(':') {
        Some(colon) => &name[..slash.saturating_add(colon)],
        None => name,
    };
    name.strip_prefix("docker.io/library/")
        .or_else(|| name.strip_prefix("docker.io/"))
        .unwrap_or(name)
}

/// Pulls `image`, tags it for `app` and answers with its digest.
pub(crate) async fn pull<R: Runner>(
    system: &System<R>,
    app: &AppName,
    image: &ImageRef,
) -> Result<ImageDigest, Failure> {
    require_docker(system)?;
    let image = image.as_str();
    // An image of this name is one an app built: no registry has it.
    if image.starts_with(OWN_REPOSITORY) {
        return Err(Failure::new(
            HelperFailure::CommandFailed,
            "an image under localhost/rakitra/ cannot be pulled",
        ));
    }
    let _slot =
        crate::build::Slot::take(&system.building, &format!("pulling an image of app {app}"))?;
    mark(system, app).await?;
    let had = read(
        system,
        &["image", "inspect", "--format={{.Id}}", image],
        "docker image inspect",
    )
    .await
    .is_ok();
    let command = docker(["pull", "--quiet", image]).with_timeout(PULL_TIME_LIMIT);
    system
        .runner
        .run(&command)
        .await
        .map_err(|error| Failure::run("docker pull", &error))?;
    let digest = if let Some((_, digest)) = image.split_once('@') {
        containers::parse_digest(digest)?
    } else {
        let lines = read(
            system,
            &[
                "image",
                "inspect",
                "--format={{range .RepoDigests}}{{println .}}{{end}}",
                image,
            ],
            "docker image inspect",
        )
        .await?;
        let wanted = short_repository(image);
        let digest = lines
            .iter()
            .filter_map(|line| line.trim().split_once('@'))
            .find(|(name, _)| short_repository(name) == wanted)
            .map(|(_, digest)| digest)
            .ok_or_else(unreadable)?;
        containers::parse_digest(digest)?
    };
    let tag = pulled_tag(app, digest.as_str());
    run(system, &["tag", image, &tag], "docker tag").await?;
    // The name this pull brought in would keep the image after the app's tag
    // is gone. One that was there before is the owner's, and stays.
    if !had && run(system, &["rmi", image], "docker rmi").await.is_err() {
        warn!(app = %app, "the pulled name of an image could not be removed");
    }
    Ok(digest)
}

/// Copies the image Podman built as `tag` into Docker and answers with the ID
/// Docker knows it by.
pub(crate) async fn load<R: Runner>(
    system: &System<R>,
    app: &AppName,
    podman: &Podman<'_, R>,
    tag: &str,
) -> Result<ImageDigest, Failure> {
    mark(system, app).await?;
    // No file in between: nothing running as the app can swap what is loaded.
    let save = podman
        .command(
            &["save", "--quiet", "--format=docker-archive", tag],
            SAVE_MEMORY,
            LOAD_TIME_LIMIT,
        )
        .await?;
    system
        .runner
        .pipe(
            &save,
            &docker(["load", "--quiet"]).with_timeout(LOAD_TIME_LIMIT),
        )
        .await
        .map_err(|error| Failure::run("copying the image into Docker", &error))?;
    let lines = read(
        system,
        &["image", "inspect", "--format={{.Id}}", tag],
        "docker image inspect",
    )
    .await?;
    let id = containers::parse_digest(lines.first().map_or("", String::as_str))?;
    // Docker has it now. Podman keeps the layers its cache needs.
    if podman.run(&["rmi", tag], "podman rmi").await.is_err() {
        warn!(app = %app, "the built image stayed in Podman's storage");
    }
    Ok(id)
}

/// The app's tags that no digest in `keep` asks for, from lines of
/// "tag ID".
fn unwanted(app: &AppName, lines: &[String], keep: &[ImageDigest]) -> Result<Vec<String>, Failure> {
    let mut tags = Vec::new();
    for line in lines {
        let mut words = line.split_whitespace();
        let (Some(tag), Some(id), None) = (words.next(), words.next(), words.next()) else {
            return Err(unreadable());
        };
        let kept = keep.iter().any(|kept| match tag.strip_prefix(PULLED) {
            Some(hex) => kept.as_str().strip_prefix("sha256:") == Some(hex),
            None => kept.as_str() == id,
        });
        if !kept {
            tags.push(format!("{}:{tag}", repository(app)));
        }
    }
    Ok(tags)
}

async fn tagged<R: Runner>(system: &System<R>, app: &AppName) -> Result<Vec<String>, Failure> {
    read(
        system,
        &[
            "image",
            "ls",
            "--no-trunc",
            "--format={{.Tag}} {{.ID}}",
            &repository(app),
        ],
        "docker image ls",
    )
    .await
}

/// Removes the app's tags of the images not in `keep`. Docker frees an image
/// once nothing else names it.
async fn prune<R: Runner>(
    system: &System<R>,
    app: &AppName,
    keep: &[ImageDigest],
) -> Result<(), Failure> {
    let lines = tagged(system, app).await?;
    let mut failed = None;
    for tag in unwanted(app, &lines, keep)? {
        if let Err(failure) = run(system, &["rmi", &tag], "docker rmi").await {
            failed.get_or_insert(failure);
        }
    }
    failed.map_or(Ok(()), Err)
}

pub(crate) async fn remove_images<R: Runner>(
    system: &System<R>,
    app: &AppName,
    keep: &[ImageDigest],
) -> Result<(), Failure> {
    require_docker(system)?;
    let _slot =
        crate::build::Slot::take(&system.building, &format!("removing images of app {app}"))?;
    prune(system, app, keep).await
}

/// Whether the Docker daemon answers.
pub(crate) async fn answers<R: Runner>(system: &System<R>) -> bool {
    let probe = docker(["version"]).with_timeout(PROBE_TIME_LIMIT);
    system.runner.run(&probe).await.is_ok()
}

/// The bridge of one app's network on this host.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Bridge {
    /// Its interface.
    pub(crate) interface: String,
    /// The host's address on it.
    pub(crate) gateway: Ipv4Addr,
}

/// Makes the network of `app` unless it has it.
async fn ensure_network<R: Runner>(system: &System<R>, app: &AppName) -> Result<(), Failure> {
    mark(system, app).await?;
    if !network(system, app).await? {
        let name = network_name(app);
        let label = format!("--label=io.rakitra.app={app}");
        run(
            system,
            &["network", "create", &label, &name],
            "docker network create",
        )
        .await?;
    }
    Ok(())
}

/// The bridge Docker names after the network's ID, and its IPv4 gateway,
/// from a line of `<id> <gateway>...`. Both go into the firewall rules, so
/// only what parses as such does.
fn parse_bridge(line: &str) -> Option<Bridge> {
    let mut words = line.split_whitespace();
    let id = words.next()?.get(..12)?;
    if !id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let gateway = words.find_map(|word| {
        let address = word.split_once('/').map_or(word, |(address, _)| address);
        address.parse().ok()
    })?;
    Some(Bridge {
        interface: format!("br-{id}"),
        gateway,
    })
}

/// The bridge of `app`'s network, which is made when missing.
pub(crate) async fn bridge<R: Runner>(
    system: &System<R>,
    app: &AppName,
) -> Result<Bridge, Failure> {
    require_docker(system)?;
    ensure_network(system, app).await?;
    let name = network_name(app);
    let lines = read(
        system,
        &[
            "network",
            "inspect",
            "--format={{.Id}}{{range .IPAM.Config}} {{.Gateway}}{{end}}",
            &name,
        ],
        "docker network inspect",
    )
    .await?;
    lines
        .iter()
        .find_map(|line| parse_bridge(line))
        .ok_or_else(unreadable)
}

/// Whether the app has its network.
async fn network<R: Runner>(system: &System<R>, app: &AppName) -> Result<bool, Failure> {
    let filter = format!("--filter=name=^{}$", network_name(app));
    let lines = read(
        system,
        &["network", "ls", "--quiet", &filter],
        "docker network ls",
    )
    .await?;
    Ok(lines.iter().any(|line| !line.trim().is_empty()))
}

/// Removes what Docker keeps of `app`: its images' tags and its network.
/// An app that never used Docker asks nothing of it.
pub(crate) async fn remove_app<R: Runner>(
    system: &System<R>,
    app: &AppName,
) -> Result<(), Failure> {
    if !is_marked(system, app) {
        return Ok(());
    }
    // Docker may be gone from the server, and its store with it.
    if system.paths.docker.is_file() {
        prune(system, app, &[]).await?;
        if network(system, app).await? {
            let name = network_name(app);
            run(system, &["network", "rm", &name], "docker network rm").await?;
        }
    }
    let path = marker(system, app);
    blocking(move || match std::fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(Failure::io("removing", &path, &error)),
    })
    .await
}

/// The name Docker knows one instance by.
fn container_name(spec: &ContainerUnitSpec) -> String {
    format!("rakitra-{}-{}", spec.app, spec.port)
}

/// The `docker run` arguments of one instance of `image`.
fn run_args(
    spec: &ContainerUnitSpec,
    image: &PinnedImage,
    user: Ids,
    variables: &[String],
) -> Vec<String> {
    let mut args = vec![
        "run".to_owned(),
        "--rm".to_owned(),
        format!("--name={}", container_name(spec)),
        format!("--label=io.rakitra.release={}", spec.release),
        "--init".to_owned(),
        "--pull=never".to_owned(),
        // The unit's output is the log.
        "--log-driver=none".to_owned(),
        format!("--network={}", network_name(&spec.app)),
        format!("--publish=127.0.0.1:{}:{}", spec.port, spec.container_port),
        format!("--user={}:{}", user.uid, user.gid),
    ];
    args.extend(containers::confinement(spec));
    args.push(format!("--pids-limit={CONTAINER_PIDS}"));
    // Docker puts the container outside the unit's cgroup, so it is given
    // the limits itself.
    if let Some(memory) = spec.memory {
        args.push(format!("--memory={}", memory.bytes()));
        args.push(format!("--memory-swap={}", memory.bytes()));
    }
    if let Some(cpu) = spec.cpu {
        let percent = u32::from(cpu.percent());
        args.push(format!("--cpus={}.{:02}", percent / 100, percent % 100));
    }
    args.push(format!("--env=PORT={}", spec.container_port));
    // A name alone: the value comes from the unit's environment, so it is
    // never written into the unit or shown in a list of processes.
    args.extend(
        spec.env
            .as_slice()
            .iter()
            .map(|name| format!("--env={name}")),
    );
    args.extend(variables.iter().map(|name| format!("--env={name}")));
    args.push(reference(&spec.app, image));
    args
}

/// The text of the unit of one instance.
fn render_instance(
    spec: &ContainerUnitSpec,
    image: &PinnedImage,
    user: Ids,
    variables: &[String],
) -> String {
    let app = &spec.app;
    let port = spec.port;
    let name = container_name(spec);
    let line = |args: Vec<String>| {
        OPTIONS
            .iter()
            .map(|word| (*word).to_owned())
            .chain(args)
            .fold(DOCKER.to_owned(), |mut line, word| {
                let _ = write!(line, " {}", exec_word(&word));
                line
            })
    };
    let words = |words: &[&str]| line(words.iter().map(|word| (*word).to_owned()).collect());
    let remove = words(&["rm", "--force", &name]);
    let stop = words(&["stop", "--time=10", &name]);
    let start = line(run_args(spec, image, user, variables));
    format!(
        "# Written by rakitra-helper. Changes here are overwritten.\n\
         [Unit]\n\
         Description=Rakitra app {app} on port {port}\n\
         Requires=docker.service\n\
         After=network.target docker.service\n\
         \n\
         [Service]\n\
         Type=simple\n\
         EnvironmentFile={ENV_DIR}/{DOCKER_DIR}/{app}.env\n\
         EnvironmentFile=-{CONNECT_DIR}/{app}.env\n\
         ExecStartPre=-{remove}\n\
         ExecStart={start}\n\
         ExecStop={stop}\n\
         ExecStopPost=-{remove}\n\
         TimeoutStartSec=60\n\
         TimeoutStopSec=30\n\
         Restart=on-failure\n\
         RestartSec=2\n\
         SuccessExitStatus=143\n\
         UMask=0077\n\
         LogExtraFields={APP_LOG_FIELD}={app}\n\
         {SANDBOX}\n\
         \n\
         [Install]\n\
         WantedBy=multi-user.target\n"
    )
}

/// Writes the unit of one instance on Docker, whose app's user is `user`.
pub(crate) async fn write_unit<R: Runner>(
    system: &System<R>,
    spec: &ContainerUnitSpec,
    user: Ids,
) -> Result<(), Failure> {
    let app = &spec.app;
    require_docker(system)?;
    let ContainerRun::Image(image) = &spec.run else {
        return Err(Failure::new(
            HelperFailure::CommandFailed,
            "Docker apps run one image, not a Compose file",
        ));
    };
    if spec.writable_root || !spec.capabilities.is_empty() {
        return Err(Failure::new(
            HelperFailure::CommandFailed,
            "Docker apps cannot relax the container's defaults",
        ));
    }
    ensure_network(system, app).await?;
    let variables = connections::variables(system, app).await?;
    let dir = system.paths.units.clone();
    let name = unit_name(app, spec.port);
    let text = render_instance(spec, image, user, &variables);
    blocking(move || write_atomic(&dir, &name, text.as_bytes(), 0o644)).await?;
    reload(system).await
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
#[path = "docker/tests.rs"]
mod tests;
