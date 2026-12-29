//! Images of the engines of the server and the logins of registries
//! (ADR 0050).
//!
//! What Rakitra made for its apps is refused: an image with its labels or
//! its names. A login is written into a file only root reads, which both
//! engines are given, and is never read back to a caller.

use std::collections::BTreeMap;
use std::path::PathBuf;

use rakitra_core::{GitBranch, GitUrl, ImageRef, ManagementLevel};
use rakitra_ipc::helper::{BUILD_TIME_LIMIT, HelperFailure, HelperResponse, PULL_TIME_LIMIT};
use rakitra_ipc::{Engine, ImageSelector, RegistryHost, RegistryPassword, RegistryUser};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use zeroize::{Zeroize as _, Zeroizing};

use super::{NAME_PREFIX, OWN_LABELS, allow, command, one, protected};
use crate::git_auth::{encode_base64, ensure_dir};
use crate::inventory::state;
use crate::runner::{Runner, SystemCommand};
use crate::system::{Failure, System, blocking, write_atomic};

/// The start of the names of the images Rakitra builds for its apps.
const OWN_IMAGES: &str = "localhost/rakitra/";

/// The label of what the owner made here.
const MANAGED_LABEL: &str = "--label=io.rakitra.managed=true";

/// The name of the file of logins, which `docker --config` expects.
const AUTH_FILE: &str = "config.json";

/// The most registries with a login, which keeps the file small.
const MAX_REGISTRIES: usize = 16;

/// Docker Hub, and the name Docker keeps its login under.
const HUB: &str = "docker.io";
const HUB_KEY: &str = "https://index.docker.io/v1/";

/// One change of the file of logins at a time.
static LOGINS: Mutex<()> = Mutex::const_new(());

/// Where the logins of registries are kept: beside the level, in `0700`.
fn auth_dir<R>(system: &System<R>) -> Result<PathBuf, Failure> {
    system
        .paths
        .level
        .parent()
        .map(|parent| parent.join("registry"))
        .ok_or_else(|| Failure::new(HelperFailure::Io, "the level file has no directory"))
}

/// `engine VERB ...` with the logins, when there are any.
fn with_auth<R>(
    system: &System<R>,
    engine: Engine,
    verb: &str,
    args: &[&str],
) -> Result<SystemCommand, Failure> {
    let dir = auth_dir(system)?;
    let file = dir.join(AUTH_FILE);
    let option = file.exists().then(|| match engine {
        // The last one given wins over the empty one of every call.
        Engine::Docker => format!("--config={}", dir.display()),
        Engine::Podman => format!("--authfile={}", file.display()),
    });
    let mut words = Vec::new();
    match (engine, option.as_deref()) {
        (Engine::Docker, Some(option)) => words.extend([option, verb]),
        (Engine::Podman, Some(option)) => words.extend([verb, option]),
        (_, None) => words.push(verb),
    }
    words.extend(args);
    Ok(command(engine, &words))
}

/// Pulls `image`, signed in when there is a login.
pub(super) async fn fetch<R: Runner>(
    system: &System<R>,
    engine: Engine,
    image: &str,
) -> Result<(), Failure> {
    let pull = with_auth(system, engine, "pull", &[image])?.with_timeout(PULL_TIME_LIMIT);
    run(system, &pull, "pulling an image").await
}

async fn run<R: Runner>(
    system: &System<R>,
    command: &SystemCommand,
    what: &str,
) -> Result<(), Failure> {
    system
        .runner
        .run(command)
        .await
        .map_err(|error| Failure::run(what, &error))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Image {
    #[serde(rename = "RepoTags")]
    tags: Option<Vec<String>>,
    #[serde(rename = "Config")]
    config: Option<ImageConfig>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ImageConfig {
    #[serde(rename = "Labels")]
    labels: Option<BTreeMap<String, String>>,
}

/// Whether `name` is one Rakitra gives its own images.
fn own_name(name: &str) -> bool {
    name.starts_with(OWN_IMAGES) || name.starts_with(NAME_PREFIX)
}

/// Refuses the image `name` when it is not there or is one Rakitra made.
async fn not_ours<R: Runner>(
    system: &System<R>,
    engine: Engine,
    name: &str,
) -> Result<(), Failure> {
    let image: Image = one(system, engine, &["image", "inspect", name]).await?;
    let ours = own_name(name)
        || image.tags.iter().flatten().any(|tag| own_name(tag))
        || image
            .config
            .and_then(|config| config.labels)
            .is_some_and(|labels| OWN_LABELS.iter().any(|label| labels.contains_key(*label)));
    if ours { Err(protected()) } else { Ok(()) }
}

fn new_name(name: &ImageRef) -> Result<&str, Failure> {
    if own_name(name.as_str()) {
        Err(protected())
    } else {
        Ok(name.as_str())
    }
}

pub(crate) async fn pull<R: Runner>(
    system: &System<R>,
    engine: Engine,
    image: &ImageRef,
) -> Result<HelperResponse, Failure> {
    allow(system, engine, ManagementLevel::Manage).await?;
    fetch(system, engine, new_name(image)?).await?;
    Ok(HelperResponse::Done)
}

pub(crate) async fn tag<R: Runner>(
    system: &System<R>,
    engine: Engine,
    source: &ImageSelector,
    target: &ImageRef,
) -> Result<HelperResponse, Failure> {
    allow(system, engine, ManagementLevel::Manage).await?;
    let target = new_name(target)?;
    not_ours(system, engine, source.as_str()).await?;
    let tag = command(engine, &["tag", source.as_str(), target]);
    run(system, &tag, "tagging an image").await?;
    Ok(HelperResponse::Done)
}

pub(crate) async fn push<R: Runner>(
    system: &System<R>,
    engine: Engine,
    image: &ImageRef,
) -> Result<HelperResponse, Failure> {
    allow(system, engine, ManagementLevel::Manage).await?;
    not_ours(system, engine, image.as_str()).await?;
    let push = with_auth(system, engine, "push", &[image.as_str()])?.with_timeout(PULL_TIME_LIMIT);
    run(system, &push, "pushing an image").await?;
    Ok(HelperResponse::Done)
}

pub(crate) async fn remove<R: Runner>(
    system: &System<R>,
    engine: Engine,
    image: &ImageSelector,
) -> Result<HelperResponse, Failure> {
    allow(system, engine, ManagementLevel::Manage).await?;
    not_ours(system, engine, image.as_str()).await?;
    // Without force: an image a container uses stays.
    system
        .runner
        .run(&command(engine, &["rmi", image.as_str()]))
        .await
        .map_err(|_| Failure::new(HelperFailure::InUse, "the engine keeps the image"))?;
    Ok(HelperResponse::Done)
}

pub(crate) async fn prune<R: Runner>(
    system: &System<R>,
    engine: Engine,
) -> Result<HelperResponse, Failure> {
    allow(system, engine, ManagementLevel::Manage).await?;
    // Only images without a name, so none of an app's releases goes.
    let prune = command(engine, &["image", "prune", "--force"]).with_timeout(PULL_TIME_LIMIT);
    run(system, &prune, "pruning images").await?;
    Ok(HelperResponse::Done)
}

pub(crate) async fn build<R: Runner>(
    system: &System<R>,
    engine: Engine,
    url: &GitUrl,
    branch: Option<&GitBranch>,
    tag: &ImageRef,
) -> Result<HelperResponse, Failure> {
    allow(system, engine, ManagementLevel::Manage).await?;
    let tag = format!("--tag={}", new_name(tag)?);
    let context = match branch {
        // Without `.git` the engine takes the URL for an archive.
        Some(branch)
            if url
                .as_str()
                .rsplit_once('.')
                .is_some_and(|(_, end)| end == "git") =>
        {
            format!("{}#{}", url.as_str(), branch.as_str())
        }
        Some(_) => {
            return Err(Failure::new(
                HelperFailure::CommandFailed,
                "a branch needs a repository that ends in .git",
            ));
        }
        None => url.as_str().to_owned(),
    };
    let args = ["--force-rm", MANAGED_LABEL, &tag, &context];
    let build = with_auth(system, engine, "build", &args)?.with_timeout(BUILD_TIME_LIMIT);
    system.runner.run(&build).await.map_err(|error| {
        Failure::new(
            HelperFailure::BuildFailed,
            format!("the build failed: {error}"),
        )
    })?;
    Ok(HelperResponse::Done)
}

#[derive(Serialize, Deserialize, Default)]
struct Logins {
    #[serde(default)]
    auths: BTreeMap<String, Login>,
}

#[derive(Serialize, Deserialize)]
struct Login {
    #[serde(default)]
    auth: String,
}

impl Drop for Login {
    fn drop(&mut self) {
        self.auth.zeroize();
    }
}

/// The keys the engines look the login of `registry` up by.
fn keys(registry: &RegistryHost) -> Vec<&str> {
    if registry.as_str() == HUB {
        vec![HUB, HUB_KEY]
    } else {
        vec![registry.as_str()]
    }
}

async fn logins<R>(system: &System<R>) -> Result<Logins, Failure> {
    let file = auth_dir(system)?.join(AUTH_FILE);
    blocking(move || match std::fs::read(&file) {
        Ok(bytes) => serde_json::from_slice(&Zeroizing::new(bytes))
            .map_err(|_| Failure::new(HelperFailure::Io, "the file of registry logins is damaged")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Logins::default()),
        Err(error) => Err(Failure::io("reading", &file, &error)),
    })
    .await
}

async fn keep<R>(system: &System<R>, logins: Logins) -> Result<(), Failure> {
    let dir = auth_dir(system)?;
    let uid = system.helper_uid;
    blocking(move || {
        ensure_dir(&dir, uid)?;
        let bytes = Zeroizing::new(serde_json::to_vec(&logins).map_err(|_| {
            Failure::new(HelperFailure::Io, "the registry logins cannot be written")
        })?);
        write_atomic(&dir, AUTH_FILE, &bytes, 0o600)
    })
    .await
}

/// The level, without asking for an engine: a login belongs to both.
async fn level<R: Runner>(system: &System<R>, wanted: ManagementLevel) -> Result<(), Failure> {
    if state(system).await.level < wanted {
        return Err(Failure::new(
            HelperFailure::LevelTooLow,
            "the server management level does not allow it",
        ));
    }
    Ok(())
}

pub(crate) async fn login<R: Runner>(
    system: &System<R>,
    registry: &RegistryHost,
    username: &RegistryUser,
    password: &RegistryPassword,
) -> Result<HelperResponse, Failure> {
    level(system, ManagementLevel::Manage).await?;
    let plain = Zeroizing::new(format!("{}:{}", username.as_str(), password.expose()));
    let mut auth = String::with_capacity(plain.len().div_ceil(3).saturating_mul(4));
    encode_base64(plain.as_bytes(), &mut auth);
    let auth = Zeroizing::new(auth);
    let _one = LOGINS.lock().await;
    let mut all = logins(system).await?;
    for key in keys(registry) {
        all.auths.insert(
            key.to_owned(),
            Login {
                auth: auth.as_str().to_owned(),
            },
        );
    }
    if registries_of(&all).len() > MAX_REGISTRIES {
        return Err(Failure::new(
            HelperFailure::InUse,
            "no more registry logins are kept",
        ));
    }
    keep(system, all).await?;
    Ok(HelperResponse::Done)
}

pub(crate) async fn logout<R: Runner>(
    system: &System<R>,
    registry: &RegistryHost,
) -> Result<HelperResponse, Failure> {
    level(system, ManagementLevel::Manage).await?;
    let _one = LOGINS.lock().await;
    let mut all = logins(system).await?;
    let mut found = false;
    for key in keys(registry) {
        found |= all.auths.remove(key).is_some();
    }
    if !found {
        return Err(Failure::new(HelperFailure::NotFound, "there is no login"));
    }
    keep(system, all).await?;
    Ok(HelperResponse::Done)
}

fn registries_of(logins: &Logins) -> Vec<RegistryHost> {
    logins
        .auths
        .keys()
        .filter(|key| *key != HUB_KEY)
        .filter_map(|key| RegistryHost::try_from(key.clone()).ok())
        .collect()
}

pub(crate) async fn registries<R: Runner>(system: &System<R>) -> Result<HelperResponse, Failure> {
    level(system, ManagementLevel::View).await?;
    Ok(HelperResponse::Registries {
        registries: registries_of(&logins(system).await?),
    })
}
