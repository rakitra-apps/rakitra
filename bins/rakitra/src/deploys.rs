//! `rakitra deploy`, `deployment`, `release` and `rollback` ([ADR 0016]):
//! ask for a deployment, follow it, and go back to an earlier release.
//!
//! - A deployment is queued and runs in the background. A command returns
//!   once rakitrad has queued it, and says how to follow it.
//! - `deploy` without `--archive` or `--dir` builds the app's Git source,
//!   or pulls the image of an app that runs in a container; `--image`
//!   changes which image that is. With `--archive`, the archive is streamed as it is read, so a large
//!   one never sits in memory, and one over 512 MiB is refused before
//!   anything is sent. With `--dir`, the directory is packed while it is
//!   sent ([`crate::pack`]), and the upload stops once it passes 512 MiB.
//! - `rollback` without a release goes back to the release that was live
//!   last before the current one.
//!
//! [ADR 0016]: https://github.com/rakitra-apps/rakitra/blob/develop/docs/adr/0016-cli.md#upload-dari-direktori

use std::fs::File;
use std::io::{self, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use clap::{Arg, ArgMatches, Command, value_parser};
use rakitra_api::{
    APP_DEPLOYMENTS_PATH, APP_RELEASES_PATH, DEFAULT_DEPLOYMENT_LIMIT, DEPLOYMENT_PATH,
    DeploymentInfo, Deployments, MAX_DEPLOYMENT_LIMIT, MAX_UPLOAD_BYTES, NewDeploymentRequest,
    ReleaseInfo, Releases,
};
use rakitra_client::Error;
use rakitra_core::{AppName, DeploymentId, ReleaseId};
use serde::Serialize;

use crate::call::{self, parse, path};
use crate::table::{Table, utc};
use crate::workloads::{Run, decode, text};
use crate::{Context, Failure, Io, Options, json_line, pack, sanitize, usage};

/// The subcommands `deploy`, `deployment`, `release` and `rollback`.
pub(crate) fn commands() -> [Command; 4] {
    let app = || Arg::new("app").value_name("APP").required(true);
    [
        Command::new("deploy")
            .about("Deploy an app from its Git source, an archive or its image")
            .long_about(
                "Deploy an app from its Git source, an archive or its image.\n\n\
                 The deployment is queued and runs in the background; follow it with \
                 `rakitra deployment show`. Without --archive or --dir, rakitrad \
                 fetches the last commit of the source's branch. A container app has its \
                 image pulled instead.\n\n\
                 --dir packs the directory as it is sent: regular files, directories \
                 and symlinks, without .git. A FIFO, socket or device in it is refused \
                 before anything is sent.",
            )
            .arg(app())
            .arg(
                Arg::new("archive")
                    .long("archive")
                    .value_name("FILE")
                    .value_parser(value_parser!(PathBuf))
                    .help("Deploy this .tar.gz instead, at most 512 MiB"),
            )
            .arg(
                Arg::new("dir")
                    .long("dir")
                    .value_name("DIR")
                    .value_parser(value_parser!(PathBuf))
                    .conflicts_with("archive")
                    .help("Deploy this directory instead, at most 512 MiB packed"),
            )
            .arg(
                Arg::new("image")
                    .long("image")
                    .value_name("IMAGE")
                    .conflicts_with_all(["archive", "dir"])
                    .help(
                        "Run this image from now on, such as docker.io/library/nginx:1.27 \
                         (container apps)",
                    ),
            ),
        Command::new("deployment")
            .about("List and show the deployments of an app")
            .subcommand_required(true)
            .subcommand(
                Command::new("list")
                    .about("List an app's deployments, newest first")
                    .arg(app())
                    .arg(
                        Arg::new("limit")
                            .long("limit")
                            .value_name("N")
                            .value_parser(
                                value_parser!(u16).range(1..=i64::from(MAX_DEPLOYMENT_LIMIT)),
                            )
                            .help(format!(
                                "The most to list, 1 to {MAX_DEPLOYMENT_LIMIT} \
                                 [default: {DEFAULT_DEPLOYMENT_LIMIT}]"
                            )),
                    )
                    .arg(
                        Arg::new("before")
                            .long("before")
                            .value_name("ID")
                            .help("List those older than the deployment with this id"),
                    ),
            )
            .subcommand(
                Command::new("show")
                    .about("Show one deployment")
                    .arg(Arg::new("id").value_name("ID").required(true)),
            ),
        Command::new("release")
            .about("List the releases an app keeps")
            .subcommand_required(true)
            .subcommand(
                Command::new("list")
                    .about("List an app's releases, newest first")
                    .arg(app()),
            ),
        Command::new("rollback")
            .about("Make an earlier release of an app live again")
            .long_about(
                "Make an earlier release of an app live again.\n\n\
                 Without RELEASE, the release that was live last before the \
                 current one. The rollback is queued like a deployment.",
            )
            .arg(app())
            .arg(
                Arg::new("release")
                    .value_name("RELEASE")
                    .help("The id of a release that was live before"),
            ),
    ]
}

/// `rakitra deploy`.
pub(crate) fn deploy(
    context: &Context,
    options: &Options,
    matches: &ArgMatches,
    io: &mut Io<'_>,
) -> Result<Vec<u8>, Failure> {
    let app: AppName = parse(text(matches, "app"), "APP")?;
    let archive = matches
        .get_one::<PathBuf>("archive")
        .map(|file| archive(file))
        .transpose()?;
    let tree = matches
        .get_one::<PathBuf>("dir")
        .map(|dir| pack::scan(dir).map(Arc::new))
        .transpose()
        .map_err(|error| usage(format!("--dir: {error}")))?;
    let image = matches.get_one::<String>("image");
    let mut run = Run::new(context, options, io)?;
    let raw = run.call(&async |client| {
        let found = call::app(client, &app).await?;
        let deployments = path(APP_DEPLOYMENTS_PATH, &found.id)?;
        match (&archive, &tree) {
            (_, Some(tree)) => {
                // A second attempt packs the directory again.
                let tree = Arc::clone(tree);
                client
                    .upload_raw(&deployments, None, move |out| pack::write(&tree, out))
                    .await
            }
            (None, None) => {
                let new = if image.is_some() || found.runtime != "native" {
                    NewDeploymentRequest::Image {
                        image: image.cloned(),
                    }
                } else {
                    NewDeploymentRequest::Git {}
                };
                client.post_raw(&deployments, &new).await
            }
            (Some((file, length)), None) => {
                // A second attempt, after the password was asked again,
                // reads the file from its start.
                let mut file = file.try_clone().map_err(Error::Upload)?;
                file.seek(SeekFrom::Start(0)).map_err(Error::Upload)?;
                client
                    .upload_raw(&deployments, Some(*length), move |out| {
                        io::copy(&mut file, out).map(drop)
                    })
                    .await
            }
        }
    })?;
    queued(&run, &raw, || format!("Deployment of app {app}"))
}

/// The archive of `--archive`, opened, with its length: a regular file of
/// at most [`MAX_UPLOAD_BYTES`].
///
/// The path is looked at before it is opened, so a FIFO is refused instead
/// of blocking the open, and the opened file again, as the path may have
/// changed in between. A FIFO put there in between still blocks the open;
/// only someone who can already change the user's path can do that.
fn archive(file: &Path) -> Result<(File, u64), Failure> {
    let regular = |metadata: io::Result<std::fs::Metadata>, doing: &str| {
        let metadata = metadata
            .map_err(|error| usage(format!("--archive: cannot {doing} the file: {error}")))?;
        if metadata.is_file() {
            Ok(metadata)
        } else {
            Err(usage("--archive: not a regular file".to_owned()))
        }
    };
    regular(std::fs::metadata(file), "open")?;
    let opened = File::open(file)
        .map_err(|error| usage(format!("--archive: cannot open the file: {error}")))?;
    let metadata = regular(opened.metadata(), "read")?;
    let length = metadata.len();
    if length > MAX_UPLOAD_BYTES {
        return Err(usage(format!(
            "--archive: the file has {length} bytes, and rakitrad takes at most \
             {MAX_UPLOAD_BYTES}"
        )));
    }
    Ok((opened, length))
}

/// What a queued deployment prints: the answer with `--json`, else what
/// was queued and how to follow it.
fn queued(
    run: &Run<'_, '_, '_>,
    raw: &[u8],
    what: impl FnOnce() -> String,
) -> Result<Vec<u8>, Failure> {
    if run.options.json {
        return Ok(json_line(raw));
    }
    let deployment: DeploymentInfo = decode(raw)?;
    let id = sanitize(&deployment.id);
    Ok(format!(
        "{} is queued as deployment {id}.\nFollow it with: rakitra deployment show {id}\n",
        what()
    )
    .into_bytes())
}

/// `rakitra deployment ...`.
pub(crate) fn deployment(
    context: &Context,
    options: &Options,
    matches: &ArgMatches,
    io: &mut Io<'_>,
) -> Result<Vec<u8>, Failure> {
    // clap requires a subcommand.
    let (action, sub) = matches.subcommand().unwrap_or(("list", matches));
    if action == "show" {
        let id: DeploymentId = parse(text(sub, "id"), "ID")?;
        let mut run = Run::new(context, options, io)?;
        let raw = run.call(&async |client| {
            client
                .get_raw(&path(DEPLOYMENT_PATH, &id.to_string())?)
                .await
        })?;
        if run.options.json {
            return Ok(json_line(&raw));
        }
        let deployment: DeploymentInfo = decode(&raw)?;
        let mut table = Table::new(&["id", &deployment.id]);
        table.row(["app", &deployment.app_id]);
        table.row(["kind".to_owned(), wire(deployment.kind)]);
        table.row(["state".to_owned(), state(&deployment)]);
        table.row([
            "release",
            deployment.release_id.as_deref().unwrap_or("none"),
        ]);
        table.row(["actor", &deployment.actor]);
        table.row([
            "created (UTC)".to_owned(),
            utc(deployment.created_at_unix_ms),
        ]);
        table.row(["finished (UTC)".to_owned(), finished(&deployment)]);
        return Ok(table.render().into_bytes());
    }
    let app: AppName = parse(text(sub, "app"), "APP")?;
    let mut query = Vec::new();
    if let Some(before) = sub.get_one::<String>("before") {
        let before: DeploymentId = parse(before, "--before")?;
        query.push(format!("before={before}"));
    }
    if let Some(limit) = sub.get_one::<u16>("limit") {
        query.push(format!("limit={limit}"));
    }
    let mut run = Run::new(context, options, io)?;
    let raw = run.call(&async |client| {
        let found = call::app(client, &app).await?;
        let mut list = path(APP_DEPLOYMENTS_PATH, &found.id)?;
        if !query.is_empty() {
            list.push('?');
            list.push_str(&query.join("&"));
        }
        client.get_raw(&list).await
    })?;
    run.list(&raw, |deployments: Deployments| {
        let mut table = Table::new(&[
            "ID",
            "KIND",
            "STATE",
            "ACTOR",
            "CREATED (UTC)",
            "FINISHED (UTC)",
        ]);
        for deployment in deployments.deployments {
            table.row([
                deployment.id.clone(),
                wire(deployment.kind),
                state(&deployment),
                deployment.actor.clone(),
                utc(deployment.created_at_unix_ms),
                finished(&deployment),
            ]);
        }
        table
    })
}

/// A deployment's state, with why it failed when it did.
fn state(deployment: &DeploymentInfo) -> String {
    match deployment.failure {
        Some(failure) => format!("{} ({})", wire(deployment.state), wire(failure)),
        None => wire(deployment.state),
    }
}

/// When a deployment ended, or `-` while it runs.
fn finished(deployment: &DeploymentInfo) -> String {
    deployment
        .finished_at_unix_ms
        .map_or_else(|| "-".to_owned(), utc)
}

/// `value` as the API writes it; `unknown` for a value from a later
/// server that this build cannot write.
fn wire(value: impl Serialize) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_else(|| "unknown".to_owned())
}

/// `rakitra release list`.
pub(crate) fn release(
    context: &Context,
    options: &Options,
    matches: &ArgMatches,
    io: &mut Io<'_>,
) -> Result<Vec<u8>, Failure> {
    // clap requires a subcommand, and `list` is the only one.
    let sub = matches.subcommand().map_or(matches, |(_, sub)| sub);
    let app: AppName = parse(text(sub, "app"), "APP")?;
    let mut run = Run::new(context, options, io)?;
    let raw = run.call(&async |client| {
        let found = call::app(client, &app).await?;
        client.get_raw(&path(APP_RELEASES_PATH, &found.id)?).await
    })?;
    run.list(&raw, |releases: Releases| {
        let mut table = Table::new(&["ID", "LIVE", "PROGRAM", "CREATED (UTC)", "LAST LIVE (UTC)"]);
        for release in releases.releases {
            table.row([
                release.id.clone(),
                if release.live { "live" } else { "-" }.to_owned(),
                release.program.clone(),
                utc(release.created_at_unix_ms),
                release
                    .live_at_unix_ms
                    .map_or_else(|| "never".to_owned(), utc),
            ]);
        }
        table
    })
}

/// `rakitra rollback`.
pub(crate) fn rollback(
    context: &Context,
    options: &Options,
    matches: &ArgMatches,
    io: &mut Io<'_>,
) -> Result<Vec<u8>, Failure> {
    let app: AppName = parse(text(matches, "app"), "APP")?;
    let named = matches
        .get_one::<String>("release")
        .map(|text| parse::<ReleaseId>(text, "RELEASE"))
        .transpose()?;
    let mut run = Run::new(context, options, io)?;
    let (raw, release) = run.call(&async |client| {
        let found = call::app(client, &app).await?;
        let release = if let Some(release) = &named {
            release.to_string()
        } else {
            let releases: Releases = client.get(&path(APP_RELEASES_PATH, &found.id)?).await?;
            earlier(&app, releases.releases)?
        };
        let request = NewDeploymentRequest::Rollback {
            release_id: release.clone(),
        };
        let raw = client
            .post_raw(&path(APP_DEPLOYMENTS_PATH, &found.id)?, &request)
            .await?;
        Ok((raw, release))
    })?;
    queued(&run, &raw, || {
        format!("Rollback of app {app} to release {}", sanitize(&release))
    })
}

/// The release of `releases` that was live last before the current one:
/// the one live now or, when none is (the app was stopped), the one live
/// last.
fn earlier(app: &AppName, releases: Vec<ReleaseInfo>) -> Result<String, Error> {
    let any_live = releases.iter().any(|release| release.live);
    let mut been_live: Vec<(i64, String)> = releases
        .into_iter()
        .filter(|release| !release.live)
        .filter_map(|release| release.live_at_unix_ms.map(|at| (at, release.id)))
        .collect();
    // Newest first, ties broken as rakitrad breaks them.
    been_live.sort_by(|left, right| right.cmp(left));
    been_live
        .into_iter()
        .nth(usize::from(!any_live))
        .map(|(_, id)| id)
        .ok_or_else(|| {
            call::missing(format!(
                "app {app} has no earlier release to go back to; see them with: \
                 rakitra release list {app}"
            ))
        })
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
