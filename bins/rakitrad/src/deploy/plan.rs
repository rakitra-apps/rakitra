//! What a deployment's source is and how to build it (step 7.5c, ADR 0032).
//!
//! The plan is made where the source lives: at home by the engine, on a
//! worker by its agent, which answers main with a [`WirePlan`]. Both go
//! through [`plan_source`], so a worker plans exactly as main does.

use std::time::Duration;

use rakitra_build::{Arch, CURL, Curl, ImageSource, ProjectKind, Toolchains};
use rakitra_core::{
    AppName, CommandArg, DeploymentId, HealthPath, ReleasePath, Service, Services, ServicesError,
};
use rakitra_db::{StartCommand, StartProgram};
use rakitra_ipc::helper::BuildSpec;
use rakitra_link::{WireImageSource, WirePlan, WireStart};
use tracing::info;

use super::layout::Layout;
use super::{Failure, build_failed, build_spec, on_disk, start_command};

/// How long the download of a toolchain may take.
pub(crate) const TOOLCHAIN_DOWNLOAD: Duration = Duration::from_mins(10);

/// The pinned toolchains of this machine, or `None` on an architecture
/// none is pinned for.
pub(crate) fn pinned_toolchains(layout: &Layout) -> Option<Toolchains> {
    let curl = Curl::new(CURL, TOOLCHAIN_DOWNLOAD);
    Arch::current().map(|arch| Toolchains::new(layout.toolchains.clone(), arch, curl))
}

/// What to do with a source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Planned {
    /// A static site: publish it, from `dir` of the source or all of it.
    Site {
        /// The folder of the source it serves.
        dir: Option<ReleasePath>,
    },
    /// A finished program: copy the source into a release as it is.
    Binary {
        /// How to start it.
        start: StartCommand,
        /// The path the health check asks for.
        health: Option<HealthPath>,
    },
    /// A program to build, with its toolchain installed.
    Program {
        /// The helper's build request.
        build: BuildSpec,
        /// How to start what it builds.
        start: StartCommand,
        /// The path the health check asks for.
        health: Option<HealthPath>,
    },
}

/// The services of a Compose app as a worker sends them.
pub(crate) fn services_to_wire(
    services: &Services<ImageSource>,
) -> Result<Services<WireImageSource>, ServicesError> {
    map_images(services, |image| match image {
        ImageSource::Pull(image) => WireImageSource::Pull {
            image: image.clone(),
        },
        ImageSource::Build {
            context,
            dockerfile,
        } => WireImageSource::Build {
            context: context.clone(),
            dockerfile: dockerfile.clone(),
        },
    })
}

/// The services a worker read from a Compose file.
pub(crate) fn services_from_wire(
    services: &Services<WireImageSource>,
) -> Result<Services<ImageSource>, ServicesError> {
    map_images(services, |image| match image {
        WireImageSource::Pull { image } => ImageSource::Pull(image.clone()),
        WireImageSource::Build {
            context,
            dockerfile,
        } => ImageSource::Build {
            context: context.clone(),
            dockerfile: dockerfile.clone(),
        },
    })
}

fn map_images<A, B>(
    services: &Services<A>,
    image: impl Fn(&A) -> B,
) -> Result<Services<B>, ServicesError> {
    let services: Vec<Service<B>> = services
        .as_slice()
        .iter()
        .map(|service| Service {
            name: service.name.clone(),
            image: image(&service.image),
            command: service.command.clone(),
            env: service.env.clone(),
            volumes: service.volumes.clone(),
        })
        .collect();
    Services::try_from(services)
}

/// The Dockerfile a container app's image is built with, read from the
/// deployment's source.
pub(crate) async fn plan_image(
    layout: &Layout,
    app: &AppName,
    deployment: DeploymentId,
) -> Result<ReleasePath, Failure> {
    let name = app.clone();
    on_disk(layout, move |layout| {
        if !layout.has_source(&name, deployment)? {
            anyhow::bail!("the deployment has no source directory");
        }
        Ok(rakitra_build::dockerfile(&layout.source(&name, deployment)))
    })
    .await
    .map_err(|e| build_failed("reading the source", &format!("{e:#}")))?
    .map_err(|e| {
        build_failed(
            "finding the Dockerfile",
            &format!("{:#}", anyhow::Error::new(e)),
        )
    })
}

/// The services of a Compose app, read from the deployment's source.
pub(crate) async fn plan_compose(
    layout: &Layout,
    app: &AppName,
    deployment: DeploymentId,
) -> Result<Services<ImageSource>, Failure> {
    let name = app.clone();
    on_disk(layout, move |layout| {
        if !layout.has_source(&name, deployment)? {
            anyhow::bail!("the deployment has no source directory");
        }
        Ok(rakitra_build::compose(&layout.source(&name, deployment)))
    })
    .await
    .map_err(|e| build_failed("reading the source", &format!("{e:#}")))?
    .map_err(|e| {
        build_failed(
            "reading the Compose file",
            &format!("{:#}", anyhow::Error::new(e)),
        )
    })
}

/// Detects the project in a deployment's source, installs its toolchain,
/// and says how to build and start it.
pub(crate) async fn plan_source(
    layout: &Layout,
    toolchains: Option<&Toolchains>,
    app: &AppName,
    deployment: DeploymentId,
) -> Result<Planned, Failure> {
    let name = app.clone();
    let plan = on_disk(layout, move |layout| {
        if !layout.has_source(&name, deployment)? {
            anyhow::bail!("the deployment has no source directory");
        }
        Ok(rakitra_build::detect(&layout.source(&name, deployment)))
    })
    .await
    .map_err(|e| build_failed("reading the source", &format!("{e:#}")))?
    .map_err(|e| {
        build_failed(
            "detecting the project",
            &format!("{:#}", anyhow::Error::new(e)),
        )
    })?;
    let Some(start) = plan.start else {
        return Ok(Planned::Site { dir: plan.dir });
    };
    let start = start_command(start).map_err(|e| build_failed("planning the start", &e))?;
    if plan.kind == ProjectKind::Binary {
        return Ok(Planned::Binary {
            start,
            health: plan.health,
        });
    }
    let Some(toolchain) = plan.toolchain else {
        return Err(build_failed(
            "detecting the project",
            &"it needs no toolchain",
        ));
    };
    let toolchains = toolchains.ok_or_else(|| {
        build_failed(
            "installing the toolchain",
            &"none is pinned for this server's architecture",
        )
    })?;
    info!(%app, toolchain = %toolchain.dir_name(), "making sure the toolchain is installed");
    toolchains.ensure(toolchain).await.map_err(|e| {
        build_failed(
            "installing the toolchain",
            &format!("{:#}", anyhow::Error::new(e)),
        )
    })?;
    let build = build_spec(app, deployment, toolchain, &plan.steps)
        .map_err(|e| build_failed("planning the build", &e))?;
    Ok(Planned::Program {
        build,
        start,
        health: plan.health,
    })
}

fn wire_start(start: &StartCommand) -> WireStart {
    let (in_toolchain, path) = match &start.program {
        StartProgram::Release(path) => (false, path),
        StartProgram::Toolchain(path) => (true, path),
    };
    WireStart {
        in_toolchain,
        program: path.as_str().to_owned(),
        args: start.args.iter().map(|a| a.as_str().to_owned()).collect(),
    }
}

fn parsed_start(start: &WireStart) -> Result<StartCommand, String> {
    let path: ReleasePath = start
        .program
        .parse()
        .map_err(|_| "the start program is not a valid path".to_owned())?;
    let args = start
        .args
        .iter()
        .map(|a| a.parse::<CommandArg>())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| "a start argument is not valid".to_owned())?;
    Ok(StartCommand {
        program: if start.in_toolchain {
            StartProgram::Toolchain(path)
        } else {
            StartProgram::Release(path)
        },
        args,
    })
}

fn parsed_health(health: Option<&str>) -> Result<Option<HealthPath>, String> {
    health
        .map(|h| {
            h.parse()
                .map_err(|_| "the health path is not valid".to_owned())
        })
        .transpose()
}

impl Planned {
    /// The plan as it travels from a worker to main.
    pub(crate) fn to_wire(&self) -> WirePlan {
        match self {
            Self::Site { dir } => WirePlan::Site {
                dir: dir.as_ref().map(|d| d.as_str().to_owned()),
            },
            Self::Binary { start, health } => WirePlan::Binary {
                start: wire_start(start),
                health: health.as_ref().map(|h| h.as_str().to_owned()),
            },
            Self::Program {
                build,
                start,
                health,
            } => WirePlan::Program {
                build: build.clone(),
                start: wire_start(start),
                health: health.as_ref().map(|h| h.as_str().to_owned()),
            },
        }
    }

    /// The plan a worker sent, parsed again: main trusts no text.
    pub(crate) fn from_wire(plan: &WirePlan) -> Result<Self, String> {
        Ok(match plan {
            WirePlan::Site { dir } => Self::Site {
                dir: dir
                    .as_deref()
                    .map(|d| d.parse().map_err(|_| "the site folder is not valid"))
                    .transpose()?,
            },
            WirePlan::Binary { start, health } => Self::Binary {
                start: parsed_start(start)?,
                health: parsed_health(health.as_deref())?,
            },
            WirePlan::Program {
                build,
                start,
                health,
            } => Self::Program {
                build: build.clone(),
                start: parsed_start(start)?,
                health: parsed_health(health.as_deref())?,
            },
        })
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    fn start(toolchain: bool) -> StartCommand {
        let path: ReleasePath = "bin/app".parse().unwrap();
        StartCommand {
            program: if toolchain {
                StartProgram::Toolchain(path)
            } else {
                StartProgram::Release(path)
            },
            args: vec!["--port".parse().unwrap()],
        }
    }

    #[test]
    fn plans_round_trip_the_wire() {
        rakitra_testkit::log::init();
        let plans = [
            Planned::Site { dir: None },
            Planned::Site {
                dir: Some("dist".parse().unwrap()),
            },
            Planned::Binary {
                start: start(false),
                health: Some("/health".parse().unwrap()),
            },
            Planned::Binary {
                start: start(true),
                health: None,
            },
        ];
        for plan in plans {
            assert_eq!(Planned::from_wire(&plan.to_wire()), Ok(plan));
        }
    }

    #[test]
    fn a_program_to_build_round_trips_the_wire_and_is_checked_again() {
        rakitra_testkit::log::init();
        let build = rakitra_ipc::helper::BuildSpec {
            app: "web".parse().unwrap(),
            deployment: rakitra_core::DeploymentId::generate(),
            toolchain: "node@24.24.0".parse().unwrap(),
            steps: vec![rakitra_ipc::helper::BuildStep::NpmCi]
                .try_into()
                .unwrap(),
        };
        let plan = Planned::Program {
            build: build.clone(),
            start: start(true),
            health: Some("/health".parse().unwrap()),
        };

        assert_eq!(Planned::from_wire(&plan.to_wire()), Ok(plan));

        let bad_site = WirePlan::Site {
            dir: Some("/abs".to_owned()),
        };
        assert!(Planned::from_wire(&bad_site).is_err());
        let bad_start = WirePlan::Program {
            build,
            start: WireStart {
                in_toolchain: true,
                program: "/abs".to_owned(),
                args: vec![],
            },
            health: None,
        };
        assert!(Planned::from_wire(&bad_start).is_err());
    }

    #[test]
    fn a_wire_plan_that_does_not_parse_is_refused() {
        rakitra_testkit::log::init();
        let bad_path = WirePlan::Site {
            dir: Some("../etc".to_owned()),
        };
        assert!(Planned::from_wire(&bad_path).is_err());
        let bad_health = WirePlan::Binary {
            start: wire_start(&start(false)),
            health: Some("health".to_owned()),
        };
        assert!(Planned::from_wire(&bad_health).is_err());
        let bad_start = WirePlan::Binary {
            start: WireStart {
                in_toolchain: false,
                program: "/abs".to_owned(),
                args: vec![],
            },
            health: None,
        };
        assert!(Planned::from_wire(&bad_start).is_err());
        let bad_arg = WirePlan::Binary {
            start: WireStart {
                in_toolchain: false,
                program: "bin/app".to_owned(),
                args: vec!["a\nb".to_owned()],
            },
            health: None,
        };
        assert!(Planned::from_wire(&bad_arg).is_err());
    }
}
