//! What a worker does on its own disk when main asks (step 7.5b, ADR 0031).
//!
//! The deploy engine runs on main; the places it works in are on the
//! worker. This is the worker's side: each [`DiskRequest`] is one of the
//! operations of [`Layout`], run on the worker's own layout by the
//! unprivileged `rakitrad`, so a request can do no more than the engine
//! itself does at home. Names are parsed again here and refused when they
//! do not parse; copies never exceed the ceilings below, whatever main
//! asks; secrets arrive sealed and are opened with the worker's own key.

use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::str::FromStr;
use std::sync::{Arc, Mutex, PoisonError};

use anyhow::{Context as _, Result, anyhow};
use rakitra_build::{CopyLimits, Toolchains};
use rakitra_core::{AppName, AppPort, DeploymentId, EnvVarName, HealthPath, ReleaseId, ServerName};
use rakitra_crypto::{WorkerSecretKey, item_context, secret_context};
use rakitra_ipc::helper::HelperRequest;
use rakitra_ipc::{ItemBytes, ItemData};
use rakitra_link::{CopyBounds, DiskOutcome, DiskRequest, FRAME_LIMIT, SealedVar};
use rakitra_runtime::StatusSource;
use secrecy::ExposeSecret as _;
use secrecy::SecretString;

use crate::deploy::env_file;
use crate::deploy::health;
use crate::deploy::layout::Layout;
use crate::deploy::plan::{
    pinned_toolchains, plan_compose, plan_image, plan_source, services_to_wire,
};
use crate::worker_upload::Uploads;

/// The most bytes a copy on the worker writes: what a build is allowed.
const MAX_COPY_BYTES: u64 = 2_147_483_648;

/// The most entries a copy on the worker writes.
const MAX_COPY_ENTRIES: u64 = 200_000;

/// The most env vars one `StageEnv` carries: the database never stores
/// more, so a longer list is not from main.
const MAX_VARS: usize = 1024;

/// The most sealed bytes one env carries: the database stores at most
/// 1 MiB of values per app, and each sealed value adds a few dozen bytes.
const MAX_STAGED_BYTES: usize = 2 * 1024 * 1024;

/// The most apps whose env may be half sent at once.
const MAX_STAGING: usize = 16;

/// The parts of an app's env received so far.
#[derive(Default)]
struct Staging {
    /// The part that comes next.
    next: u16,
    /// The server they were sealed under.
    server: String,
    vars: Vec<SealedVar>,
    /// The sealed bytes in `vars`.
    bytes: usize,
}

impl Staging {
    /// Adds the vars of one part, joining a var that was cut in two.
    fn add(&mut self, vars: &[SealedVar]) -> Result<()> {
        for var in vars {
            self.bytes = self.bytes.saturating_add(var.sealed.len());
            if self.bytes > MAX_STAGED_BYTES {
                return Err(anyhow!("the env is larger than an app's can be"));
            }
            let count = self.vars.len();
            match self.vars.last_mut() {
                Some(before) if before.name == var.name => {
                    before.sealed.extend_from_slice(&var.sealed);
                }
                _ if count >= MAX_VARS => return Err(anyhow!("more env vars than an app has")),
                _ => self.vars.push(var.clone()),
            }
        }
        Ok(())
    }
}

/// The worker's disk and the key its secrets are sealed to.
pub(crate) struct Disks {
    layout: Layout,
    /// `None` until the worker has joined with a key (7.5e); every
    /// `StageEnv` is refused until then.
    key: Option<WorkerSecretKey>,
    /// The pinned toolchains, or `None` on an architecture none is pinned
    /// for.
    toolchains: Option<Toolchains>,
    /// The uploads under way.
    uploads: Uploads,
    /// The envs that arrive in parts, by app.
    staging: Mutex<HashMap<AppName, Staging>>,
}

/// The most bytes the services of a Compose app take in a message to main,
/// leaving room for the rest of the message.
const MAX_WIRE_SERVICES: usize = FRAME_LIMIT - 1024;

fn parse<T: FromStr>(text: &str, what: &str) -> Result<T> {
    text.parse()
        .map_err(|_| anyhow!("{what} is not valid: {text:?}"))
}

fn limits(bounds: CopyBounds) -> CopyLimits {
    CopyLimits {
        max_bytes: bounds.max_bytes.min(MAX_COPY_BYTES),
        max_entries: bounds.max_entries.min(MAX_COPY_ENTRIES),
    }
}

fn names<T: ToString>(items: &[T]) -> DiskOutcome {
    DiskOutcome::Names {
        names: items.iter().map(ToString::to_string).collect(),
    }
}

impl Disks {
    pub(crate) fn new(layout: Layout, key: Option<WorkerSecretKey>) -> Self {
        let toolchains = pinned_toolchains(&layout);
        Self {
            layout,
            key,
            toolchains,
            uploads: Uploads::default(),
            staging: Mutex::default(),
        }
    }

    /// Carries out `request`, on the blocking pool when it only touches
    /// the disk.
    pub(crate) async fn run_async(self: Arc<Self>, request: DiskRequest) -> DiskOutcome {
        match request {
            DiskRequest::Plan { app, deployment } => self.plan(&app, &deployment).await,
            DiskRequest::Probe {
                port,
                path,
                published,
            } => Self::probe(port, path.as_deref(), published).await,
            DiskRequest::PlanImage { app, deployment } => self.plan_image(&app, &deployment).await,
            DiskRequest::PlanCompose { app, deployment } => {
                self.plan_compose(&app, &deployment).await
            }
            DiskRequest::Status { app, port } => Self::status(&app, port).await,
            request @ (DiskRequest::UploadBegin { .. }
            | DiskRequest::UploadChunk { .. }
            | DiskRequest::UploadFinish { .. }
            | DiskRequest::UploadAbort { .. }) => self.upload(request).await,
            request => tokio::task::spawn_blocking(move || self.run(request))
                .await
                .unwrap_or_else(|_| DiskOutcome::Failed {
                    reason: "the work on the disk stopped".to_owned(),
                }),
        }
    }

    /// One step of an upload that arrives in pieces.
    async fn upload(&self, request: DiskRequest) -> DiskOutcome {
        let layout = &self.layout;
        let (DiskRequest::UploadBegin { app, deployment }
        | DiskRequest::UploadChunk {
            app, deployment, ..
        }
        | DiskRequest::UploadFinish { app, deployment }
        | DiskRequest::UploadAbort { app, deployment }) = &request
        else {
            return DiskOutcome::Failed {
                reason: "not a step of an upload".to_owned(),
            };
        };
        let (Ok(app), Ok(deployment)) = (
            parse::<AppName>(app, "the app"),
            parse::<DeploymentId>(deployment, "the deployment"),
        ) else {
            return DiskOutcome::Failed {
                reason: "the app or the deployment is not valid".to_owned(),
            };
        };
        match request {
            DiskRequest::UploadBegin { .. } => self.uploads.begin(layout, app, deployment).await,
            DiskRequest::UploadChunk { data, .. } => {
                self.uploads.chunk(layout, &app, deployment, &data).await
            }
            DiskRequest::UploadFinish { .. } => self.uploads.finish(layout, &app, deployment).await,
            _ => self.uploads.cancel(layout, &app, deployment).await,
        }
    }

    /// Detects the project in a source and makes it ready to build.
    async fn plan(&self, app: &str, deployment: &str) -> DiskOutcome {
        let (Ok(app), Ok(deployment)) = (
            parse::<AppName>(app, "the app"),
            parse::<DeploymentId>(deployment, "the deployment"),
        ) else {
            return DiskOutcome::Failed {
                reason: "the app or the deployment is not valid".to_owned(),
            };
        };
        match plan_source(&self.layout, self.toolchains.as_ref(), &app, deployment).await {
            Ok(plan) => DiskOutcome::Planned {
                plan: plan.to_wire(),
            },
            Err((_, reason)) => DiskOutcome::Failed { reason },
        }
    }

    /// One health check of an instance of this worker, on loopback.
    /// What the init system says about the instance of `app` on `port`.
    async fn status(app: &str, port: u16) -> DiskOutcome {
        let (Ok(app), Ok(port)) = (parse::<AppName>(app, "the app"), AppPort::try_from(port))
        else {
            return DiskOutcome::Failed {
                reason: "the app or the port is not valid".to_owned(),
            };
        };
        match StatusSource::default().show(&app, port).await {
            Ok(status) => DiskOutcome::Status {
                state: status.state.name().to_owned(),
                sub_state: status.sub_state,
                main_pid: status.main_pid,
                restarts: status.restarts,
            },
            Err(error) => DiskOutcome::Failed {
                reason: format!("reading the status: {error}"),
            },
        }
    }

    async fn probe(port: u16, path: Option<&str>, published: bool) -> DiskOutcome {
        let path: Option<HealthPath> = match path.map(str::parse).transpose() {
            Ok(path) => path,
            Err(_) => {
                return DiskOutcome::Failed {
                    reason: "the health path is not valid".to_owned(),
                };
            }
        };
        let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let checked = match path.as_ref() {
            None if published => health::check_published(address).await,
            path => health::check(address, path).await,
        };
        match checked {
            Ok(()) => DiskOutcome::Done,
            Err(reason) => DiskOutcome::Failed { reason },
        }
    }

    /// The Dockerfile a container app is built with.
    async fn plan_image(&self, app: &str, deployment: &str) -> DiskOutcome {
        let (Ok(app), Ok(deployment)) = (
            parse::<AppName>(app, "the app"),
            parse::<DeploymentId>(deployment, "the deployment"),
        ) else {
            return DiskOutcome::Failed {
                reason: "the app or the deployment is not valid".to_owned(),
            };
        };
        match plan_image(&self.layout, &app, deployment).await {
            Ok(path) => DiskOutcome::Dockerfile { path },
            Err((_, reason)) => DiskOutcome::Failed { reason },
        }
    }

    /// The services of a Compose app. Services that do not fit in one
    /// message to main are refused: their unit would not fit in one message
    /// to the helper either.
    async fn plan_compose(&self, app: &str, deployment: &str) -> DiskOutcome {
        let (Ok(app), Ok(deployment)) = (
            parse::<AppName>(app, "the app"),
            parse::<DeploymentId>(deployment, "the deployment"),
        ) else {
            return DiskOutcome::Failed {
                reason: "the app or the deployment is not valid".to_owned(),
            };
        };
        let services = match plan_compose(&self.layout, &app, deployment).await {
            Ok(services) => services,
            Err((_, reason)) => return DiskOutcome::Failed { reason },
        };
        match services_to_wire(&services) {
            Ok(services)
                if serde_json::to_vec(&services)
                    .is_ok_and(|json| json.len() <= MAX_WIRE_SERVICES) =>
            {
                DiskOutcome::Services { services }
            }
            _ => DiskOutcome::Failed {
                reason: "the services of the Compose file are too large".to_owned(),
            },
        }
    }

    /// Carries out `request`. Blocks on the disk: run it on the blocking
    /// pool.
    pub(crate) fn run(&self, request: DiskRequest) -> DiskOutcome {
        match self.attempt(request) {
            Ok(outcome) => outcome,
            Err(error) => DiskOutcome::Failed {
                reason: format!("{error:#}"),
            },
        }
    }

    fn attempt(&self, request: DiskRequest) -> Result<DiskOutcome> {
        let layout = &self.layout;
        let app = |text: &str| parse::<AppName>(text, "the app");
        let release = |text: &str| parse::<ReleaseId>(text, "the release");
        let deployment = |text: &str| parse::<DeploymentId>(text, "the deployment");
        Ok(match request {
            DiskRequest::PointCurrent { app: a, release: r } => {
                layout.point_current(&app(&a)?, release(&r)?)?;
                DiskOutcome::Done
            }
            DiskRequest::RemoveCurrent { app: a } => {
                layout.remove_current(&app(&a)?)?;
                DiskOutcome::Done
            }
            DiskRequest::RemoveRelease { app: a, release: r } => {
                layout.remove_release(&app(&a)?, release(&r)?)?;
                DiskOutcome::Done
            }
            DiskRequest::HasSource {
                app: a,
                deployment: d,
            } => DiskOutcome::Present {
                present: layout.has_source(&app(&a)?, deployment(&d)?)?,
            },
            DiskRequest::RemoveSource {
                app: a,
                deployment: d,
            } => {
                layout.remove_source(&app(&a)?, deployment(&d)?)?;
                DiskOutcome::Done
            }
            DiskRequest::Sources { app: a } => names(&layout.sources(&app(&a)?)?),
            DiskRequest::PartialSources { app: a } => names(&layout.partial_sources(&app(&a)?)?),
            DiskRequest::Releases { app: a } => names(&layout.releases(&app(&a)?)?),
            DiskRequest::Apps => names(&layout.apps()?),
            DiskRequest::Units => DiskOutcome::Units {
                units: layout
                    .units()?
                    .into_iter()
                    .map(|(app, port)| (app.to_string(), port.get()))
                    .collect(),
            },
            DiskRequest::CopyFetch {
                app: a,
                deployment: d,
                bounds,
            } => {
                layout.copy_fetch(&app(&a)?, deployment(&d)?, &limits(bounds))?;
                DiskOutcome::Done
            }
            DiskRequest::CopyBuild {
                app: a,
                release: r,
                bounds,
            } => {
                layout.copy_build(&app(&a)?, release(&r)?, &limits(bounds))?;
                DiskOutcome::Done
            }
            DiskRequest::CopySource {
                app: a,
                deployment: d,
                release: r,
                bounds,
            } => {
                layout.copy_source(&app(&a)?, deployment(&d)?, release(&r)?, &limits(bounds))?;
                DiskOutcome::Done
            }
            DiskRequest::RemoveApp { app: a } => {
                layout.remove_app(&app(&a)?)?;
                DiskOutcome::Done
            }
            DiskRequest::RemoveEnv { app: a } => {
                layout.remove_env(&app(&a)?)?;
                DiskOutcome::Done
            }
            DiskRequest::ClearEnvStaging => {
                layout.clear_env_staging()?;
                DiskOutcome::Done
            }
            DiskRequest::Plan { .. }
            | DiskRequest::PlanImage { .. }
            | DiskRequest::PlanCompose { .. }
            | DiskRequest::Probe { .. }
            | DiskRequest::Status { .. }
            | DiskRequest::UploadBegin { .. }
            | DiskRequest::UploadChunk { .. }
            | DiskRequest::UploadFinish { .. }
            | DiskRequest::UploadAbort { .. } => {
                return Err(anyhow!("this request runs on the async side"));
            }
            DiskRequest::StageEnv {
                server,
                app: a,
                vars,
                part,
                last,
            } => {
                self.receive_env(&server, &app(&a)?, &vars, part, last)?;
                DiskOutcome::Done
            }
        })
    }

    /// Opens the sealed vars and stages the app's env file. A value that
    /// does not open (sealed to another key, worker, app or name, or
    /// changed on the way) refuses the whole file: a half env is worse
    /// than none.
    /// Takes one part of an env and stages the file after the last one.
    fn receive_env(
        &self,
        server: &str,
        app: &AppName,
        vars: &[SealedVar],
        part: u16,
        last: bool,
    ) -> Result<()> {
        match self.collect_env(server, app, vars, part, last)? {
            Some(env) => self.stage_env(&env.server, app, &env.vars),
            None => Ok(()),
        }
    }

    /// Keeps the parts of an env until the last one. Part 0 starts over;
    /// any other must be the one expected, or the whole env is dropped.
    fn collect_env(
        &self,
        server: &str,
        app: &AppName,
        vars: &[SealedVar],
        part: u16,
        last: bool,
    ) -> Result<Option<Staging>> {
        let mut staging = self.staging.lock().unwrap_or_else(PoisonError::into_inner);
        let before = staging.remove(app);
        let mut env = if part == 0 {
            Staging {
                server: server.to_owned(),
                ..Staging::default()
            }
        } else {
            before
                .filter(|env| env.next == part && env.server == server)
                .ok_or_else(|| anyhow!("part {part} of the env of {app} was not expected"))?
        };
        env.add(vars)?;
        if last {
            return Ok(Some(env));
        }
        if staging.len() >= MAX_STAGING {
            return Err(anyhow!("too many envs are arriving at once"));
        }
        env.next = part.saturating_add(1);
        staging.insert(app.clone(), env);
        Ok(None)
    }

    /// Opens the sealed value of a secret or config of a container before
    /// the request reaches the helper (ADR 0052). `None` when it does not
    /// open. Any other request comes back as it is.
    pub(crate) fn open_item(&self, mut request: HelperRequest) -> Option<HelperRequest> {
        if let HelperRequest::WriteContainerItem {
            container,
            item,
            data,
            ..
        } = &mut request
        {
            let ItemData::Sealed(sealed) = data else {
                // Main seals every value it sends to a worker.
                return None;
            };
            let context = item_context(container.as_str(), item.kind.as_str(), item.name.as_str());
            let value = self.key.as_ref()?.open(sealed.expose(), &context).ok()?;
            *data =
                ItemData::Plain(ItemBytes::new(value.expose_secret().as_bytes().to_vec()).ok()?);
        }
        Some(request)
    }

    fn stage_env(&self, server: &str, app: &AppName, vars: &[SealedVar]) -> Result<()> {
        let key = self
            .key
            .as_ref()
            .ok_or_else(|| anyhow!("this worker has no key to open secrets with"))?;
        let server: ServerName = parse(server, "the server")?;
        if vars.len() > MAX_VARS {
            return Err(anyhow!("{} env vars is more than an app has", vars.len()));
        }
        let mut opened: Vec<(EnvVarName, SecretString)> = Vec::with_capacity(vars.len());
        for var in vars {
            let name: EnvVarName = parse(&var.name, "the env var's name")?;
            let context = secret_context(server.as_str(), app.as_str(), name.as_str());
            let value = key
                .open(&var.sealed, &context)
                .map_err(|_| anyhow!("the value of {name} does not open"))?;
            opened.push((name, value));
        }
        let text = env_file::render(&opened).context("building the env file")?;
        self.layout.stage_env(app, &text)
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::path::Path;

    use rakitra_link::SealedVar;

    use super::*;

    fn layout_in(root: &Path) -> Layout {
        Layout {
            apps: root.join("apps"),
            units: root.join("units"),
            env_staging: root.join("env-staging"),
            toolchains: root.join("toolchains"),
            build_cache: root.join("cache"),
        }
    }

    fn sealed(
        key: &WorkerSecretKey,
        server: &str,
        app: &str,
        name: &str,
        value: &str,
    ) -> SealedVar {
        SealedVar {
            name: name.to_owned(),
            sealed: key
                .public()
                .unwrap()
                .seal(
                    &SecretString::from(value.to_owned()),
                    &secret_context(server, app, name),
                )
                .unwrap(),
        }
    }

    fn stage(vars: Vec<SealedVar>) -> StageEnv {
        StageEnv {
            server: "edge-1".to_owned(),
            app: "shop".to_owned(),
            vars,
        }
    }

    struct StageEnv {
        server: String,
        app: String,
        vars: Vec<SealedVar>,
    }

    fn request(s: StageEnv) -> DiskRequest {
        DiskRequest::StageEnv {
            server: s.server,
            app: s.app,
            vars: s.vars,
            part: 0,
            last: true,
        }
    }

    fn part(vars: Vec<SealedVar>, part: u16, last: bool) -> DiskRequest {
        DiskRequest::StageEnv {
            server: "edge-1".to_owned(),
            app: "shop".to_owned(),
            vars,
            part,
            last,
        }
    }

    #[test]
    fn a_var_cut_across_parts_is_joined_and_staged_after_the_last() {
        let dir = tempfile::tempdir().unwrap();
        let key = WorkerSecretKey::generate().unwrap();
        let whole = sealed(&key, "edge-1", "shop", "A", "one");
        let (head, tail) = whole.sealed.split_at(5);
        let piece = |bytes: &[u8]| {
            vec![SealedVar {
                name: "A".to_owned(),
                sealed: bytes.to_vec(),
            }]
        };
        let (head, tail) = (piece(head), piece(tail));
        let disks = Disks::new(layout_in(dir.path()), Some(key));
        let staged = dir.path().join("env-staging/shop.env");

        assert_eq!(disks.run(part(head, 0, false)), DiskOutcome::Done);
        assert!(!staged.exists());
        assert_eq!(disks.run(part(tail, 1, true)), DiskOutcome::Done);

        assert_eq!(std::fs::read_to_string(staged).unwrap(), "A=\"one\"\n");
    }

    #[test]
    fn a_part_that_was_not_expected_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let key = WorkerSecretKey::generate().unwrap();
        let disks = Disks::new(layout_in(dir.path()), Some(key));

        for request in [part(Vec::new(), 1, true), part(Vec::new(), 7, false)] {
            assert!(matches!(disks.run(request), DiskOutcome::Failed { .. }));
        }
        assert_eq!(disks.run(part(Vec::new(), 0, false)), DiskOutcome::Done);
        assert!(matches!(
            disks.run(part(Vec::new(), 2, true)),
            DiskOutcome::Failed { .. }
        ));
        assert!(!dir.path().join("env-staging/shop.env").exists());
    }

    #[test]
    fn an_env_larger_than_an_apps_can_be_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let key = WorkerSecretKey::generate().unwrap();
        let disks = Disks::new(layout_in(dir.path()), Some(key));
        let vars = vec![SealedVar {
            name: "A".to_owned(),
            sealed: vec![0; MAX_STAGED_BYTES + 1],
        }];

        assert!(matches!(
            disks.run(part(vars, 0, false)),
            DiskOutcome::Failed { .. }
        ));
    }

    #[test]
    fn sealed_vars_are_opened_and_staged_as_an_env_file() {
        rakitra_testkit::log::init();
        let dir = tempfile::tempdir().unwrap();
        let key = WorkerSecretKey::generate().unwrap();
        let vars = vec![
            sealed(&key, "edge-1", "shop", "B", "two"),
            sealed(&key, "edge-1", "shop", "A", "one \"quoted\""),
        ];
        let disks = Disks::new(layout_in(dir.path()), Some(key));

        let outcome = disks.run(request(stage(vars)));

        assert_eq!(outcome, DiskOutcome::Done);
        let text = std::fs::read_to_string(dir.path().join("env-staging/shop.env")).unwrap();
        assert_eq!(text, "A=\"one \\\"quoted\\\"\"\nB=\"two\"\n");
    }

    #[test]
    fn a_worker_without_a_key_refuses_secrets() {
        rakitra_testkit::log::init();
        let dir = tempfile::tempdir().unwrap();
        let key = WorkerSecretKey::generate().unwrap();
        let vars = vec![sealed(&key, "edge-1", "shop", "A", "one")];
        let disks = Disks::new(layout_in(dir.path()), None);

        let outcome = disks.run(request(stage(vars)));

        assert!(matches!(outcome, DiskOutcome::Failed { .. }));
        assert!(!dir.path().join("env-staging/shop.env").exists());
    }

    #[test]
    fn a_secret_for_another_worker_app_or_name_stages_nothing() {
        rakitra_testkit::log::init();
        let dir = tempfile::tempdir().unwrap();
        let key = WorkerSecretKey::generate().unwrap();
        let other = WorkerSecretKey::generate().unwrap();
        let cases = [
            sealed(&key, "edge-2", "shop", "A", "x"),
            sealed(&key, "edge-1", "blog", "A", "x"),
            sealed(&key, "edge-1", "shop", "B", "x"),
            sealed(&other, "edge-1", "shop", "A", "x"),
        ];
        let disks = Disks::new(layout_in(dir.path()), Some(key));
        for case in cases {
            let good = SealedVar {
                name: "A".to_owned(),
                sealed: case.sealed,
            };

            let outcome = disks.run(request(stage(vec![good])));

            assert!(matches!(outcome, DiskOutcome::Failed { .. }), "{outcome:?}");
        }
        assert!(!dir.path().join("env-staging/shop.env").exists());
    }

    #[test]
    fn a_failure_never_repeats_a_secret() {
        rakitra_testkit::log::init();
        let dir = tempfile::tempdir().unwrap();
        let key = WorkerSecretKey::generate().unwrap();
        let mut var = sealed(&key, "edge-1", "shop", "A", "hunter2-secret");
        var.sealed.push(0);
        let disks = Disks::new(layout_in(dir.path()), Some(key));

        let DiskOutcome::Failed { reason } = disks.run(request(stage(vec![var]))) else {
            panic!("expected a failure");
        };

        assert!(!reason.contains("hunter2"));
    }

    #[test]
    fn names_that_do_not_parse_are_refused() {
        rakitra_testkit::log::init();
        let dir = tempfile::tempdir().unwrap();
        let disks = Disks::new(layout_in(dir.path()), None);
        for app in ["", "../etc", "a/b", "A B", "x\0y"] {
            let outcome = disks.run(DiskRequest::RemoveApp {
                app: app.to_owned(),
            });

            assert!(matches!(outcome, DiskOutcome::Failed { .. }), "{app:?}");
        }
        assert!(matches!(
            disks.run(DiskRequest::RemoveRelease {
                app: "shop".to_owned(),
                release: "../1".to_owned(),
            }),
            DiskOutcome::Failed { .. }
        ));
    }

    fn every_request(app: &str, deployment: &str, release: &str) -> Vec<DiskRequest> {
        let (app, deployment, release) =
            (app.to_owned(), deployment.to_owned(), release.to_owned());
        let bounds = CopyBounds {
            max_bytes: 1 << 20,
            max_entries: 100,
        };
        vec![
            DiskRequest::PointCurrent {
                app: app.clone(),
                release: release.clone(),
            },
            DiskRequest::RemoveCurrent { app: app.clone() },
            DiskRequest::RemoveRelease {
                app: app.clone(),
                release: release.clone(),
            },
            DiskRequest::HasSource {
                app: app.clone(),
                deployment: deployment.clone(),
            },
            DiskRequest::RemoveSource {
                app: app.clone(),
                deployment: deployment.clone(),
            },
            DiskRequest::Sources { app: app.clone() },
            DiskRequest::PartialSources { app: app.clone() },
            DiskRequest::Releases { app: app.clone() },
            DiskRequest::Apps,
            DiskRequest::Units,
            DiskRequest::CopyFetch {
                app: app.clone(),
                deployment: deployment.clone(),
                bounds,
            },
            DiskRequest::CopyBuild {
                app: app.clone(),
                release: release.clone(),
                bounds,
            },
            DiskRequest::CopySource {
                app: app.clone(),
                deployment,
                release,
                bounds,
            },
            DiskRequest::RemoveApp { app: app.clone() },
            DiskRequest::RemoveEnv { app },
            DiskRequest::ClearEnvStaging,
        ]
    }

    #[test]
    fn no_request_with_a_name_that_does_not_parse_does_anything() {
        rakitra_testkit::log::init();
        let dir = tempfile::tempdir().unwrap();
        let disks = Disks::new(layout_in(dir.path()), None);
        let valid_id = DeploymentId::generate().to_string();
        let mut refused = 0;

        for (app, deployment, release) in [
            ("../x", valid_id.as_str(), "1"),
            ("shop", "../x", "1"),
            ("shop", valid_id.as_str(), "../x"),
        ] {
            for request in every_request(app, deployment, release) {
                if matches!(disks.run(request), DiskOutcome::Failed { .. }) {
                    refused += 1;
                }
            }
        }

        // `Apps`, `Units` and `ClearEnvStaging` carry no name.
        assert!(refused >= 3 * 6, "{refused}");
    }

    #[test]
    fn a_disk_that_cannot_be_read_fails_every_request_that_reads_it() {
        rakitra_testkit::log::init();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("not-a-directory");
        std::fs::write(&root, "a file where the layout lives").unwrap();
        let disks = Disks::new(layout_in(&root), None);
        let id = DeploymentId::generate().to_string();
        let mut failed = Vec::new();

        for request in every_request("shop", &id, "1") {
            let shown = format!("{request:?}");
            if matches!(disks.run(request), DiskOutcome::Failed { .. }) {
                failed.push(shown);
            }
        }

        // Removing what is not there is not a failure; reading is.
        for must in [
            "HasSource",
            "Sources",
            "PartialSources",
            "Releases",
            "Apps",
            "Units",
        ] {
            assert!(
                failed.iter().any(|f| f.starts_with(must)),
                "{must}: {failed:?}"
            );
        }
    }

    #[test]
    fn stray_entries_are_skipped_and_removing_current_is_idempotent() {
        rakitra_testkit::log::init();
        let dir = tempfile::tempdir().unwrap();
        let layout = layout_in(dir.path());
        std::fs::create_dir_all(
            layout
                .apps
                .join("shop/releases/00000000-0000-0000-0000-000000000001"),
        )
        .ok();
        let disks = Disks::new(layout, None);

        assert_eq!(
            disks.run(DiskRequest::Releases {
                app: "shop".to_owned()
            }),
            DiskOutcome::Names { names: Vec::new() }
        );
        assert_eq!(
            disks.run(DiskRequest::RemoveCurrent {
                app: "shop".to_owned()
            }),
            DiskOutcome::Done
        );
        assert_eq!(
            disks.run(DiskRequest::Apps),
            DiskOutcome::Names {
                names: vec!["shop".to_owned()]
            }
        );
    }

    #[test]
    fn copies_never_exceed_the_workers_ceiling() {
        rakitra_testkit::log::init();
        let huge = CopyBounds {
            max_bytes: u64::MAX,
            max_entries: u64::MAX,
        };
        let small = CopyBounds {
            max_bytes: 5,
            max_entries: 6,
        };

        assert_eq!(limits(huge).max_bytes, MAX_COPY_BYTES);
        assert_eq!(limits(huge).max_entries, MAX_COPY_ENTRIES);
        assert_eq!(limits(small).max_bytes, 5);
        assert_eq!(limits(small).max_entries, 6);
    }

    #[tokio::test]
    async fn a_status_of_an_invalid_app_or_port_is_refused() {
        rakitra_testkit::log::init();
        let dir = tempfile::tempdir().unwrap();
        let disks = Arc::new(Disks::new(layout_in(dir.path()), None));

        for (app, port) in [("Not An App!", 20001), ("web", 80)] {
            let outcome = Arc::clone(&disks)
                .run_async(DiskRequest::Status {
                    app: app.to_owned(),
                    port,
                })
                .await;
            assert!(matches!(outcome, DiskOutcome::Failed { .. }), "{outcome:?}");
        }
    }

    #[tokio::test]
    async fn planning_a_missing_source_fails_with_a_reason() {
        rakitra_testkit::log::init();
        let dir = tempfile::tempdir().unwrap();
        let disks = Arc::new(Disks::new(layout_in(dir.path()), None));

        let outcome = disks
            .run_async(DiskRequest::Plan {
                app: "shop".to_owned(),
                deployment: "00000000-0000-0000-0000-000000000001".to_owned(),
            })
            .await;

        assert!(matches!(outcome, DiskOutcome::Failed { .. }), "{outcome:?}");
    }

    fn write_source(root: &Path, file: &str, text: &str) -> String {
        let deployment = DeploymentId::generate();
        let source = layout_in(root).source(&"shop".parse().unwrap(), deployment);
        std::fs::create_dir_all(&source).unwrap();
        std::fs::write(source.join(file), text).unwrap();
        deployment.to_string()
    }

    #[tokio::test]
    async fn the_dockerfile_and_the_services_of_a_source_are_read_for_main() {
        rakitra_testkit::log::init();
        let dir = tempfile::tempdir().unwrap();
        let disks = Arc::new(Disks::new(layout_in(dir.path()), None));
        let app = "shop".to_owned();
        let built = write_source(dir.path(), "Dockerfile", "FROM scratch\n");
        let composed = write_source(
            dir.path(),
            "compose.yaml",
            "services:\n  web:\n    image: docker.io/library/nginx:1.27\n",
        );

        let dockerfile = Arc::clone(&disks)
            .run_async(DiskRequest::PlanImage {
                app: app.clone(),
                deployment: built,
            })
            .await;
        let services = disks
            .run_async(DiskRequest::PlanCompose {
                app,
                deployment: composed,
            })
            .await;

        assert!(
            matches!(&dockerfile, DiskOutcome::Dockerfile { path } if path.as_str() == "Dockerfile"),
            "{dockerfile:?}"
        );
        assert!(
            matches!(&services, DiskOutcome::Services { services } if services.as_slice().len() == 1),
            "{services:?}"
        );
    }

    #[tokio::test]
    async fn container_planning_refuses_a_missing_source_and_bad_names() {
        rakitra_testkit::log::init();
        let dir = tempfile::tempdir().unwrap();
        let disks = Arc::new(Disks::new(layout_in(dir.path()), None));
        for (app, deployment) in [
            ("shop", "00000000-0000-0000-0000-000000000001"),
            ("../etc", "nope"),
        ] {
            let requests = [
                DiskRequest::PlanImage {
                    app: app.to_owned(),
                    deployment: deployment.to_owned(),
                },
                DiskRequest::PlanCompose {
                    app: app.to_owned(),
                    deployment: deployment.to_owned(),
                },
            ];
            for request in requests {
                let outcome = Arc::clone(&disks).run_async(request).await;
                assert!(matches!(outcome, DiskOutcome::Failed { .. }), "{outcome:?}");
            }
        }
    }

    #[tokio::test]
    async fn planning_and_probing_refuse_names_that_do_not_parse() {
        rakitra_testkit::log::init();
        let dir = tempfile::tempdir().unwrap();
        let disks = Arc::new(Disks::new(layout_in(dir.path()), None));

        let plan = Arc::clone(&disks)
            .run_async(DiskRequest::Plan {
                app: "../etc".to_owned(),
                deployment: "nope".to_owned(),
            })
            .await;
        let probe = disks
            .run_async(DiskRequest::Probe {
                published: false,
                port: 1,
                path: Some("no-slash".to_owned()),
            })
            .await;

        assert!(matches!(plan, DiskOutcome::Failed { .. }));
        assert!(matches!(probe, DiskOutcome::Failed { .. }));
    }

    #[tokio::test]
    async fn a_probe_passes_on_a_listening_port_and_fails_on_a_closed_one() {
        rakitra_testkit::log::init();
        let dir = tempfile::tempdir().unwrap();
        let disks = Arc::new(Disks::new(layout_in(dir.path()), None));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();

        let open = Arc::clone(&disks)
            .run_async(DiskRequest::Probe {
                published: false,
                port,
                path: None,
            })
            .await;
        drop(listener);
        let closed = disks
            .run_async(DiskRequest::Probe {
                published: false,
                port,
                path: None,
            })
            .await;

        assert_eq!(open, DiskOutcome::Done);
        assert!(matches!(closed, DiskOutcome::Failed { .. }));
    }

    fn disks() -> (Disks, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        (Disks::new(layout_in(dir.path()), None), dir)
    }

    fn failed(outcome: &DiskOutcome) -> bool {
        matches!(outcome, DiskOutcome::Failed { .. })
    }

    async fn asked(disks: &Arc<Disks>, request: DiskRequest) -> DiskOutcome {
        Arc::clone(disks).run_async(request).await
    }

    #[tokio::test]
    async fn requests_that_name_nothing_valid_fail_on_the_async_side() {
        rakitra_testkit::log::init();
        let (disks, _dir) = disks();
        let disks = Arc::new(disks);
        let bad = "../x".to_owned();
        let requests = [
            DiskRequest::Plan {
                app: bad.clone(),
                deployment: bad.clone(),
            },
            DiskRequest::Status {
                app: bad.clone(),
                port: 20001,
            },
            DiskRequest::Status {
                app: "shop".to_owned(),
                port: 1,
            },
            DiskRequest::Probe {
                published: false,
                port: 20001,
                path: Some("no slash".to_owned()),
            },
            DiskRequest::UploadBegin {
                app: bad.clone(),
                deployment: bad.clone(),
            },
            DiskRequest::UploadChunk {
                app: bad.clone(),
                deployment: bad.clone(),
                data: String::new(),
            },
            DiskRequest::UploadFinish {
                app: "shop".to_owned(),
                deployment: bad.clone(),
            },
            DiskRequest::UploadAbort {
                app: bad.clone(),
                deployment: DeploymentId::generate().to_string(),
            },
        ];
        for request in requests {
            let outcome = asked(&disks, request.clone()).await;
            assert!(failed(&outcome), "{request:?} gave {outcome:?}");
        }
    }

    #[tokio::test]
    async fn a_plan_of_a_source_that_is_not_there_fails() {
        rakitra_testkit::log::init();
        let (disks, _dir) = disks();
        let disks = Arc::new(disks);
        let outcome = asked(
            &disks,
            DiskRequest::Plan {
                app: "shop".to_owned(),
                deployment: DeploymentId::generate().to_string(),
            },
        )
        .await;
        assert!(failed(&outcome), "{outcome:?}");
    }

    #[tokio::test]
    async fn a_probe_of_a_listening_port_is_done_with_or_without_a_path() {
        rakitra_testkit::log::init();
        let (disks, _dir) = disks();
        let disks = Arc::new(disks);
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();

        let plain = asked(
            &disks,
            DiskRequest::Probe {
                published: false,
                port,
                path: None,
            },
        )
        .await;

        assert_eq!(plain, DiskOutcome::Done);
    }

    #[tokio::test]
    async fn the_status_of_an_instance_is_read_or_reported_as_failed() {
        rakitra_testkit::log::init();
        let (disks, _dir) = disks();
        let disks = Arc::new(disks);
        let outcome = asked(
            &disks,
            DiskRequest::Status {
                app: "shop".to_owned(),
                port: 20001,
            },
        )
        .await;
        // The init system of the machine decides which; a status is never
        // invented.
        assert!(
            matches!(
                outcome,
                DiskOutcome::Status { .. } | DiskOutcome::Failed { .. }
            ),
            "{outcome:?}"
        );
    }

    #[tokio::test]
    async fn an_upload_is_opened_fed_and_dropped_through_the_async_side() {
        rakitra_testkit::log::init();
        let (disks, dir) = disks();
        std::fs::create_dir_all(dir.path().join("apps/shop")).unwrap();
        let disks = Arc::new(disks);
        let app = "shop".to_owned();
        let deployment = DeploymentId::generate().to_string();

        let begin = asked(
            &disks,
            DiskRequest::UploadBegin {
                app: app.clone(),
                deployment: deployment.clone(),
            },
        )
        .await;
        let chunk = asked(
            &disks,
            DiskRequest::UploadChunk {
                app: app.clone(),
                deployment: deployment.clone(),
                data: rakitra_link::encode_chunk(b"not an archive"),
            },
        )
        .await;
        // What is not an archive does not finish as one.
        let finish = asked(
            &disks,
            DiskRequest::UploadFinish {
                app: app.clone(),
                deployment: deployment.clone(),
            },
        )
        .await;
        let abort = asked(&disks, DiskRequest::UploadAbort { app, deployment }).await;

        assert_eq!(begin, DiskOutcome::Done);
        assert_eq!(chunk, DiskOutcome::Done);
        assert!(failed(&finish), "{finish:?}");
        // The piece reached the upload (it did not drop it): the failure is
        // the archive's, not "no such upload".
        let DiskOutcome::Failed { reason } = &finish else {
            panic!("{finish:?}");
        };
        assert!(
            reason.starts_with(crate::worker_upload::ARCHIVE_PREFIX),
            "{reason}"
        );
        assert_eq!(abort, DiskOutcome::Done);
    }

    #[test]
    fn requests_of_the_async_side_are_refused_on_the_blocking_side() {
        rakitra_testkit::log::init();
        let (disks, _dir) = disks();
        for request in [
            DiskRequest::Plan {
                app: "shop".to_owned(),
                deployment: DeploymentId::generate().to_string(),
            },
            DiskRequest::Probe {
                published: false,
                port: 1,
                path: None,
            },
            DiskRequest::Status {
                app: "shop".to_owned(),
                port: 1,
            },
            DiskRequest::UploadBegin {
                app: "shop".to_owned(),
                deployment: DeploymentId::generate().to_string(),
            },
        ] {
            assert!(failed(&disks.run(request)));
        }
    }

    #[test]
    fn every_disk_request_is_carried_out_on_the_layout() {
        rakitra_testkit::log::init();
        let (disks, _dir) = disks();
        let app = "shop".to_owned();
        let release = ReleaseId::generate().to_string();
        let deployment = DeploymentId::generate().to_string();
        let bounds = CopyBounds {
            max_bytes: 1024,
            max_entries: 10,
        };

        let done = [
            DiskRequest::RemoveCurrent { app: app.clone() },
            DiskRequest::RemoveRelease {
                app: app.clone(),
                release: release.clone(),
            },
            DiskRequest::RemoveSource {
                app: app.clone(),
                deployment: deployment.clone(),
            },
            DiskRequest::RemoveApp { app: app.clone() },
            DiskRequest::RemoveEnv { app: app.clone() },
            DiskRequest::ClearEnvStaging,
        ];
        for request in done {
            assert_eq!(disks.run(request.clone()), DiskOutcome::Done, "{request:?}");
        }
        assert_eq!(
            disks.run(DiskRequest::HasSource {
                app: app.clone(),
                deployment: deployment.clone(),
            }),
            DiskOutcome::Present { present: false }
        );
        for request in [
            DiskRequest::Sources { app: app.clone() },
            DiskRequest::PartialSources { app: app.clone() },
            DiskRequest::Releases { app: app.clone() },
            DiskRequest::Apps,
        ] {
            assert_eq!(disks.run(request), DiskOutcome::Names { names: Vec::new() });
        }
        assert_eq!(
            disks.run(DiskRequest::Units),
            DiskOutcome::Units { units: Vec::new() }
        );
        // Copies and pointing at what is not there fail, with a reason.
        for request in [
            DiskRequest::PointCurrent {
                app: app.clone(),
                release: release.clone(),
            },
            DiskRequest::CopyFetch {
                app: app.clone(),
                deployment: deployment.clone(),
                bounds,
            },
            DiskRequest::CopyBuild {
                app: app.clone(),
                release: release.clone(),
                bounds,
            },
            DiskRequest::CopySource {
                app,
                deployment,
                release,
                bounds,
            },
        ] {
            assert!(failed(&disks.run(request.clone())), "{request:?}");
        }
    }

    #[test]
    fn as_many_secrets_as_an_app_may_have_are_staged() {
        rakitra_testkit::log::init();
        let dir = tempfile::tempdir().unwrap();
        let key = WorkerSecretKey::generate().unwrap();
        let vars: Vec<_> = (0..MAX_VARS)
            .map(|n| sealed(&key, "edge-1", "shop", &format!("V{n}"), "x"))
            .collect();
        let disks = Disks::new(layout_in(dir.path()), Some(key));

        let outcome = disks.run(request(stage(vars)));

        assert_eq!(outcome, DiskOutcome::Done);
        assert!(dir.path().join("env-staging/shop.env").exists());
    }

    #[test]
    fn one_distinct_secret_too_many_across_parts_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let disks = Disks::new(layout_in(dir.path()), None);
        let vars: Vec<_> = (0..=MAX_VARS)
            .map(|n| SealedVar {
                name: format!("V{n}"),
                sealed: Vec::new(),
            })
            .collect();

        let outcome = disks.run(part(vars, 0, false));

        assert!(failed(&outcome), "{outcome:?}");
    }

    #[test]
    fn a_whole_env_longer_than_an_apps_is_not_staged() {
        let dir = tempfile::tempdir().unwrap();
        let key = WorkerSecretKey::generate().unwrap();
        let one = sealed(&key, "edge-1", "shop", "A", "x");
        let disks = Disks::new(layout_in(dir.path()), Some(key));

        let shop: AppName = "shop".parse().unwrap();
        let staged = disks.stage_env("edge-1", &shop, &vec![one; MAX_VARS + 1]);

        assert!(staged.is_err());
        assert!(!dir.path().join("env-staging/shop.env").exists());
    }

    #[tokio::test]
    async fn only_a_step_of_an_upload_is_taken_as_one() {
        let dir = tempfile::tempdir().unwrap();
        let disks = Disks::new(layout_in(dir.path()), None);

        let outcome = disks.upload(DiskRequest::Apps).await;

        assert!(failed(&outcome), "{outcome:?}");
    }

    #[test]
    fn only_so_many_envs_may_be_arriving_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let disks = Disks::new(layout_in(dir.path()), None);
        let begin = |n: usize| DiskRequest::StageEnv {
            server: "edge-1".to_owned(),
            app: format!("app{n}"),
            vars: Vec::new(),
            part: 0,
            last: false,
        };

        for n in 0..MAX_STAGING {
            assert_eq!(disks.run(begin(n)), DiskOutcome::Done);
        }

        assert!(failed(&disks.run(begin(MAX_STAGING))));
    }

    #[test]
    fn a_secret_list_that_is_too_long_or_badly_named_stages_nothing() {
        rakitra_testkit::log::init();
        let dir = tempfile::tempdir().unwrap();
        let key = WorkerSecretKey::generate().unwrap();
        let one = sealed(&key, "edge-1", "shop", "A", "x");
        let disks = Disks::new(layout_in(dir.path()), Some(key));

        let many = vec![one.clone(); MAX_VARS + 1];
        let mut renamed = one.clone();
        renamed.name = "not a name".to_owned();
        let mut elsewhere = stage(vec![one]);
        elsewhere.server = "Not A Server".to_owned();

        assert!(failed(&disks.run(request(stage(many)))));
        assert!(failed(&disks.run(request(stage(vec![renamed])))));
        assert!(failed(&disks.run(request(elsewhere))));
        assert!(!dir.path().join("env-staging/shop.env").exists());
    }

    /// Every request of the disk that names something, with `app` as the
    /// app it names.
    fn requests(app: &str) -> Vec<DiskRequest> {
        let app = || app.to_owned();
        let id = || "01890000-0000-7000-8000-000000000001".to_owned();
        let bounds = rakitra_link::CopyBounds {
            max_bytes: 1024,
            max_entries: 10,
        };
        vec![
            DiskRequest::RemoveCurrent { app: app() },
            DiskRequest::RemoveRelease {
                app: app(),
                release: id(),
            },
            DiskRequest::HasSource {
                app: app(),
                deployment: id(),
            },
            DiskRequest::RemoveSource {
                app: app(),
                deployment: id(),
            },
            DiskRequest::Sources { app: app() },
            DiskRequest::PartialSources { app: app() },
            DiskRequest::Releases { app: app() },
            DiskRequest::CopyFetch {
                app: app(),
                deployment: id(),
                bounds: bounds.clone(),
            },
            DiskRequest::CopyBuild {
                app: app(),
                release: id(),
                bounds: bounds.clone(),
            },
            DiskRequest::CopySource {
                app: app(),
                deployment: id(),
                release: id(),
                bounds,
            },
            DiskRequest::RemoveApp { app: app() },
            DiskRequest::RemoveEnv { app: app() },
        ]
    }

    #[test]
    fn a_request_that_names_no_app_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let disks = Disks::new(layout_in(dir.path()), None);
        let others = [DiskRequest::PointCurrent {
            app: "../shop".to_owned(),
            release: "01890000-0000-7000-8000-000000000001".to_owned(),
        }];

        for request in requests("../shop").into_iter().chain(others) {
            let shown = format!("{request:?}");
            assert!(
                matches!(disks.run(request), DiskOutcome::Failed { .. }),
                "{shown}"
            );
        }
    }

    #[test]
    fn an_app_with_nothing_on_disk_is_answered() {
        let dir = tempfile::tempdir().unwrap();
        let disks = Disks::new(layout_in(dir.path()), None);

        for request in requests("shop") {
            let shown = format!("{request:?}");
            // Only a copy has something it cannot do without.
            let copy = shown.starts_with("Copy");
            let failed = matches!(disks.run(request), DiskOutcome::Failed { .. });
            assert_eq!(failed, copy, "{shown}");
        }
        for request in [
            DiskRequest::Apps,
            DiskRequest::Units,
            DiskRequest::ClearEnvStaging,
        ] {
            let shown = format!("{request:?}");
            assert!(
                !matches!(disks.run(request), DiskOutcome::Failed { .. }),
                "{shown}"
            );
        }
    }

    #[tokio::test]
    async fn what_runs_on_the_async_side_is_refused_on_the_disk() {
        let dir = tempfile::tempdir().unwrap();
        let disks = Disks::new(layout_in(dir.path()), None);
        let request = DiskRequest::Status {
            app: "shop".to_owned(),
            port: 10_000,
        };

        assert!(matches!(disks.run(request), DiskOutcome::Failed { .. }));
    }

    #[tokio::test]
    async fn a_published_port_is_probed_without_a_path() {
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let dir = tempfile::tempdir().unwrap();
        let disks = Arc::new(Disks::new(layout_in(dir.path()), None));
        let probe = || DiskRequest::Probe {
            port,
            path: None,
            published: true,
        };

        assert_eq!(
            Arc::clone(&disks).run_async(probe()).await,
            DiskOutcome::Done
        );
        drop(listener);

        assert!(matches!(
            Arc::clone(&disks).run_async(probe()).await,
            DiskOutcome::Failed { .. }
        ));
    }

    #[test]
    fn more_vars_than_an_app_has_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let key = WorkerSecretKey::generate().unwrap();
        let disks = Disks::new(layout_in(dir.path()), Some(key));
        let vars = vec![
            SealedVar {
                name: "A".to_owned(),
                sealed: Vec::new(),
            };
            MAX_VARS + 1
        ];

        assert!(matches!(
            disks.run(part(vars, 0, true)),
            DiskOutcome::Failed { .. }
        ));
    }

    fn written(data: ItemData) -> HelperRequest {
        HelperRequest::WriteContainerItem {
            engine: rakitra_ipc::Engine::Podman,
            container: "web".parse().unwrap(),
            item: rakitra_ipc::ContainerItem {
                kind: rakitra_core::ServerItemKind::Secret,
                name: "token".parse().unwrap(),
            },
            data,
        }
    }

    #[test]
    fn a_value_is_opened_for_the_helper_only_when_it_opens() {
        let key = WorkerSecretKey::generate().unwrap();
        let kind = rakitra_core::ServerItemKind::Secret.as_str();
        let context = item_context("web", kind, "token");
        let value = SecretString::from("hunter2".to_owned());
        let sealed = key.public().unwrap().seal(&value, &context).unwrap();
        let sealed = || written(ItemData::Sealed(ItemBytes::new(sealed.clone()).unwrap()));
        let dir = tempfile::tempdir().unwrap();
        let keyless = Disks::new(layout_in(dir.path()), None);
        let disks = Disks::new(layout_in(dir.path()), Some(key));
        let plain = written(ItemData::Plain(
            ItemBytes::new(b"hunter2".to_vec()).unwrap(),
        ));

        assert_eq!(disks.open_item(sealed()), Some(plain.clone()));
        // Main seals every value it sends.
        assert_eq!(disks.open_item(plain), None);
        assert_eq!(keyless.open_item(sealed()), None);
        let changed = written(ItemData::Sealed(ItemBytes::new(vec![0; 64]).unwrap()));
        assert_eq!(disks.open_item(changed), None);
        assert_eq!(
            disks.open_item(HelperRequest::Registries),
            Some(HelperRequest::Registries)
        );
    }

    #[tokio::test]
    async fn a_deployment_with_no_source_is_not_planned() {
        let dir = tempfile::tempdir().unwrap();
        let disks = Arc::new(Disks::new(layout_in(dir.path()), None));
        let app = || "shop".to_owned();
        let deployment = || "01890000-0000-7000-8000-000000000001".to_owned();

        for request in [
            DiskRequest::Plan {
                app: app(),
                deployment: deployment(),
            },
            DiskRequest::PlanImage {
                app: app(),
                deployment: deployment(),
            },
            DiskRequest::PlanCompose {
                app: app(),
                deployment: deployment(),
            },
        ] {
            let shown = format!("{request:?}");
            let outcome = Arc::clone(&disks).run_async(request).await;
            assert!(
                matches!(&outcome, DiskOutcome::Failed { reason } if reason.contains("source")),
                "{shown}: {outcome:?}"
            );
        }
    }
}
