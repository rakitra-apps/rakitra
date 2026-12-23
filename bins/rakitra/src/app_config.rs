//! `rakitra env` and `rakitra git` ([ADR 0016]): an app's env vars, and
//! the Git source its deployments fetch, with its token and webhook.
//!
//! - A secret (an env var's value, a Git token) never has to be given as
//!   an argument: it is asked without echo at a terminal, else read from
//!   stdin or `--from-file`. `env set NAME=VALUE` is allowed for values
//!   that are not secret.
//! - `env get` shows a value, which takes sudo mode. At a terminal it is
//!   cleaned like any text from the server; into a pipe or a file it is
//!   written exactly as kept, without a newline after it.
//! - A token is sent with the source URL it is meant for, so that rakitrad
//!   refuses it once the source points elsewhere.
//!
//! [ADR 0016]: https://github.com/rakitra-apps/rakitra/blob/develop/docs/adr/0016-cli.md#prompt-dan-secret

use std::fs::File;
use std::path::{Path, PathBuf};

use clap::{Arg, ArgAction, ArgMatches, Command, value_parser};
use rakitra_api::{
    APP_ENV_PATH, APP_ENV_VAR_PATH, APP_GIT_PATH, APP_GIT_TOKEN_PATH, APP_GIT_WEBHOOK_PATH,
    EnvValue, EnvValueRequest, EnvVars, GITHUB_HOOK_PATH, GITLAB_HOOK_PATH, GitSourceInfo,
    GitSourceRequest, GitTokenRequest, GitWebhookSecret, Secret,
};
use rakitra_core::{
    AppName, EnvVarName, GitBranch, GitToken, GitUrl, GitUsername, MAX_GIT_TOKEN_LEN,
};
use secrecy::zeroize::Zeroizing;
use secrecy::{ExposeSecret, SecretString};

use crate::call::{self, parse, path};
use crate::session::read_all;
use crate::table::{Table, utc};
use crate::workloads::{Run, decode, text};
use crate::{Context, Failure, Io, Options, json_line, sanitize, usage};

/// The longest env var value rakitrad keeps, in bytes.
pub(crate) const MAX_ENV_VALUE: usize = 65_536;

/// The largest JSON body rakitrad reads from a request, in bytes.
pub(crate) const MAX_REQUEST_BODY: usize = 64 * 1024;

/// The branch a Git source follows when none is named.
pub(crate) const DEFAULT_BRANCH: &str = "main";

/// The subcommands of `rakitra env` and `rakitra git`.
pub(crate) fn commands() -> [Command; 2] {
    [env_command(), git_command()]
}

fn app() -> Arg {
    Arg::new("app").value_name("APP").required(true)
}

fn yes() -> Arg {
    Arg::new("yes")
        .long("yes")
        .short('y')
        .action(ArgAction::SetTrue)
        .help("Delete without asking")
}

fn from_file(help: &'static str) -> Arg {
    Arg::new("from-file")
        .long("from-file")
        .value_name("FILE")
        .value_parser(value_parser!(PathBuf))
        .help(help)
}

fn env_command() -> Command {
    let name = || Arg::new("name").value_name("NAME").required(true);
    Command::new("env")
        .about("List, show, set and delete the env vars of an app")
        .subcommand_required(true)
        .subcommand(
            Command::new("list")
                .about("List the names of an app's env vars")
                .arg(app()),
        )
        .subcommand(
            Command::new("get")
                .about("Show an env var's value (asks for the password again)")
                .long_about(
                    "Show an env var's value (asks for the password again).\n\n\
                         At a terminal, control characters in the value are shown as \
                         U+FFFD. Into a pipe or a file, the value is written exactly as \
                         kept, without a newline after it.",
                )
                .arg(app())
                .arg(name()),
        )
        .subcommand(
            Command::new("set")
                .about("Set an env var")
                .long_about(
                    "Set an env var.\n\n\
                         NAME=VALUE takes the value from the argument, where the shell's \
                         history and the process list can see it: keep it for values \
                         that are not secret. With NAME alone, the value is asked \
                         without echo at a terminal; otherwise it is the whole of stdin \
                         less one final newline, or the file of --from-file exactly as \
                         it is.",
                )
                .arg(app())
                .arg(Arg::new("var").value_name("NAME[=VALUE]").required(true))
                .arg(from_file("Read the value from FILE, exactly as it is")),
        )
        .subcommand(
            Command::new("delete")
                .about("Delete an env var")
                .arg(app())
                .arg(name())
                .arg(yes()),
        )
}

fn git_command() -> Command {
    Command::new("git")
        .about("Show and set the Git source of an app, its token and its webhook")
        .subcommand_required(true)
        .subcommand(
            Command::new("show")
                .about("Show the Git source of an app")
                .arg(app()),
        )
        .subcommand(
            Command::new("set")
                .about("Set the repository and branch an app's deployments fetch")
                .long_about(
                    "Set the repository and branch an app's deployments fetch.\n\n\
                         A URL on another server than before drops the source's token \
                         and webhook.",
                )
                .arg(app())
                .arg(
                    Arg::new("url")
                        .value_name("URL")
                        .required(true)
                        .help("The repository: https://, without a user or password"),
                )
                .arg(branch()),
        )
        .subcommand(
            Command::new("delete")
                .about("Delete the Git source of an app, with its token and webhook")
                .arg(app())
                .arg(yes()),
        )
        .subcommand(
            Command::new("token")
                .about("Set or delete the token of a private repository")
                .subcommand_required(true)
                .subcommand(
                    Command::new("set")
                        .about("Set the token of a private repository")
                        .long_about(
                            "Set the token of a private repository.\n\n\
                                 The token is asked without echo at a terminal; otherwise \
                                 it is the whole of stdin, or the file of --from-file, less \
                                 one final newline. It is sent with the source's URL, so \
                                 rakitrad refuses it if the source has moved since.",
                        )
                        .arg(app())
                        .arg(
                            Arg::new("username")
                                .long("username")
                                .value_name("NAME")
                                .help("The user name sent with it [default: x-access-token]"),
                        )
                        .arg(
                            Arg::new("url").long("url").value_name("URL").help(
                                "The source URL the token is for [default: the source's now]",
                            ),
                        )
                        .arg(from_file("Read the token from FILE")),
                )
                .subcommand(
                    Command::new("delete")
                        .about("Delete the token of an app's Git source")
                        .arg(app())
                        .arg(yes()),
                ),
        )
        .subcommand(
            Command::new("webhook")
                .about("Create or delete the webhook that deploys on a push")
                .subcommand_required(true)
                .subcommand(
                    Command::new("create")
                        .about("Create the webhook's secret, or replace it; shown only once")
                        .arg(app()),
                )
                .subcommand(
                    Command::new("delete")
                        .about("Delete the webhook of an app's Git source")
                        .arg(app())
                        .arg(yes()),
                ),
        )
}

/// `--branch`, for `git set` and `app create`.
pub(crate) fn branch() -> Arg {
    Arg::new("branch")
        .long("branch")
        .short('b')
        .value_name("BRANCH")
        .help("The branch whose last commit each deployment builds [default: main]")
}

/// `rakitra env ...`.
pub(crate) fn env(
    context: &Context,
    options: &Options,
    matches: &ArgMatches,
    io: &mut Io<'_>,
) -> Result<Vec<u8>, Failure> {
    let mut run = Run::new(context, options, io)?;
    // clap requires a subcommand.
    let (action, sub) = matches.subcommand().unwrap_or(("list", matches));
    let app: AppName = parse(text(sub, "app"), "APP")?;
    match action {
        "get" => {
            let name: EnvVarName = parse(text(sub, "name"), "NAME")?;
            let raw = run.call(&async |client| {
                let found = call::app(client, &app).await?;
                client.get_raw(&var_path(&found.id, &name)?).await
            })?;
            if run.options.json {
                return Ok(json_line(&raw));
            }
            let shown: EnvValue = decode(&raw)?;
            let value = Zeroizing::new(shown.value.expose());
            Ok(if run.io.stdout_terminal {
                format!("{}\n", sanitize(&value)).into_bytes()
            } else {
                value.as_bytes().to_vec()
            })
        }
        "set" => {
            let (name, value) = assignment(&mut run, sub)?;
            let body = EnvValueRequest {
                value: Secret::new(value.expose_secret().to_owned()),
            };
            fits_one_request(&body)?;
            let raw = run.call(&async |client| {
                let found = call::app(client, &app).await?;
                client.put_raw(&var_path(&found.id, &name)?, &body).await
            })?;
            Ok(run.done(&raw, || format!("Set {name} of app {app}.\n")))
        }
        "delete" => {
            let name: EnvVarName = parse(text(sub, "name"), "NAME")?;
            run.confirm(sub, &format!("Delete env var {name} of app {app}?"))?;
            run.call(&async |client| {
                let found = call::app(client, &app).await?;
                client.delete(&var_path(&found.id, &name)?).await
            })?;
            Ok(run.deleted(&format!("env var {name} of app {app}")))
        }
        _ => {
            let raw = run.call(&async |client| {
                let found = call::app(client, &app).await?;
                client.get_raw(&path(APP_ENV_PATH, &found.id)?).await
            })?;
            run.list(&raw, |vars: EnvVars| {
                let mut table = Table::new(&["NAME", "UPDATED (UTC)"]);
                for var in vars.env_vars {
                    table.row([var.name, utc(var.updated_at_unix_ms)]);
                }
                table
            })
        }
    }
}

/// The path of env var `name` of the app with `id`.
fn var_path(id: &str, name: &EnvVarName) -> Result<String, rakitra_client::Error> {
    // A name is ASCII letters, digits and `_`: nothing to escape.
    Ok(path(APP_ENV_VAR_PATH, id)?.replacen("{name}", name.as_str(), 1))
}

/// The name and value of `env set`.
fn assignment(
    run: &mut Run<'_, '_, '_>,
    matches: &ArgMatches,
) -> Result<(EnvVarName, SecretString), Failure> {
    let var = text(matches, "var");
    let file = matches.get_one::<PathBuf>("from-file");
    let (name, value) = if let Some((name, value)) = var.split_once('=') {
        let name: EnvVarName = parse(name, "NAME")?;
        if file.is_some() {
            return Err(usage(
                "--from-file cannot be used with NAME=VALUE".to_owned(),
            ));
        }
        (name, SecretString::from(value))
    } else {
        let name: EnvVarName = parse(var, "NAME")?;
        let value = match file {
            Some(file) => read_file(file, MAX_ENV_VALUE, false)?,
            None => run.input().secret_text(
                &format!("Value of {name}: "),
                "the value",
                MAX_ENV_VALUE,
            )?,
        };
        (name, value)
    };
    let text = value.expose_secret();
    if text.len() > MAX_ENV_VALUE {
        return Err(usage(format!(
            "the value is longer than {MAX_ENV_VALUE} bytes"
        )));
    }
    if text.contains('\0') {
        return Err(usage("the value may not contain NUL".to_owned()));
    }
    Ok((name, value))
}

/// Whether `body` is small enough for rakitrad to read it: the JSON around
/// a value, and the escapes of its quotes, backslashes and control
/// characters, count too.
fn fits_one_request(body: &EnvValueRequest) -> Result<(), Failure> {
    // Counted as it is written, so the value is not copied again.
    let mut sent = Counter(0);
    serde_json::to_writer(&mut sent, body)
        .map_err(|error| usage(format!("cannot encode the value: {error}")))?;
    if sent.0 > MAX_REQUEST_BODY {
        return Err(usage(format!(
            "the value is too long to send: {} bytes as JSON, and rakitrad reads at most \
             {MAX_REQUEST_BODY} bytes in a request",
            sent.0
        )));
    }
    Ok(())
}

/// A writer that only counts the bytes written to it.
struct Counter(usize);

impl std::io::Write for Counter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0 = self.0.saturating_add(bytes.len());
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The file of `--from-file`, at most `max` bytes, less one final newline
/// when `trim` says so.
pub(crate) fn read_file(file: &Path, max: usize, trim: bool) -> Result<SecretString, Failure> {
    let mut opened = File::open(file)
        .map_err(|error| usage(format!("--from-file: cannot open the file: {error}")))?;
    read_all(&mut opened, "--from-file", max, trim)
}

/// `rakitra git ...`.
pub(crate) fn git(
    context: &Context,
    options: &Options,
    matches: &ArgMatches,
    io: &mut Io<'_>,
) -> Result<Vec<u8>, Failure> {
    let mut run = Run::new(context, options, io)?;
    // clap requires a subcommand.
    let (action, sub) = matches.subcommand().unwrap_or(("show", matches));
    match action {
        "set" => {
            let app: AppName = parse(text(sub, "app"), "APP")?;
            let url: GitUrl = parse(text(sub, "url"), "URL")?;
            let branch = branch_of(sub)?;
            let raw = run.call(&async |client| {
                let found = call::app(client, &app).await?;
                set_source(client, &found.id, &url, &branch).await
            })?;
            Ok(run.done(&raw, || {
                format!("Set the Git source of app {app}: branch {branch} of {url}.\n")
            }))
        }
        "delete" => {
            let app: AppName = parse(text(sub, "app"), "APP")?;
            run.confirm(
                sub,
                &format!("Delete the Git source of app {app}, with its token and webhook?"),
            )?;
            run.call(&async |client| {
                let found = call::app(client, &app).await?;
                client.delete(&path(APP_GIT_PATH, &found.id)?).await
            })?;
            Ok(run.deleted(&format!("the Git source of app {app}")))
        }
        "token" => token(&mut run, sub),
        "webhook" => webhook(&mut run, sub),
        _ => {
            let app: AppName = parse(text(sub, "app"), "APP")?;
            let raw = run.call(&async |client| {
                let found = call::app(client, &app).await?;
                client.get_raw(&path(APP_GIT_PATH, &found.id)?).await
            })?;
            if run.options.json {
                return Ok(json_line(&raw));
            }
            let source: GitSourceInfo = decode(&raw)?;
            let token = match (source.has_token, source.username) {
                (true, Some(username)) => format!("set, sent as {username}"),
                (true, None) => "set".to_owned(),
                (false, _) => "none".to_owned(),
            };
            let set = |yes: bool| if yes { "set" } else { "none" };
            let mut table = Table::new(&["url", &source.url]);
            table.row(["branch", &source.branch]);
            table.row(["token".to_owned(), token]);
            table.row(["webhook", set(source.has_webhook)]);
            table.row(["updated (UTC)".to_owned(), utc(source.updated_at_unix_ms)]);
            Ok(table.render().into_bytes())
        }
    }
}

/// `--branch`, or [`DEFAULT_BRANCH`].
pub(crate) fn branch_of(matches: &ArgMatches) -> Result<GitBranch, Failure> {
    let text = matches
        .get_one::<String>("branch")
        .map_or(DEFAULT_BRANCH, String::as_str);
    parse(text, "--branch")
}

/// `PUT` the Git source of the app with `id`.
pub(crate) async fn set_source(
    client: &mut rakitra_client::Client,
    id: &str,
    url: &GitUrl,
    branch: &GitBranch,
) -> Result<rakitra_client::Bytes, rakitra_client::Error> {
    client
        .put_raw(
            &path(APP_GIT_PATH, id)?,
            &GitSourceRequest {
                url: url.to_string(),
                branch: branch.to_string(),
            },
        )
        .await
}

/// `rakitra git token ...`.
fn token(run: &mut Run<'_, '_, '_>, matches: &ArgMatches) -> Result<Vec<u8>, Failure> {
    // clap requires a subcommand.
    let (action, sub) = matches.subcommand().unwrap_or(("set", matches));
    let app: AppName = parse(text(sub, "app"), "APP")?;
    if action == "delete" {
        run.confirm(sub, &format!("Delete the Git token of app {app}?"))?;
        run.call(&async |client| {
            let found = call::app(client, &app).await?;
            client.delete(&path(APP_GIT_TOKEN_PATH, &found.id)?).await
        })?;
        return Ok(run.deleted(&format!("the Git token of app {app}")));
    }
    let username = sub
        .get_one::<String>("username")
        .map(|text| parse::<GitUsername>(text, "--username"))
        .transpose()?;
    let url = if let Some(text) = sub.get_one::<String>("url") {
        parse::<GitUrl>(text, "--url")?.to_string()
    } else {
        let raw = run.call(&async |client| {
            let found = call::app(client, &app).await?;
            client.get_raw(&path(APP_GIT_PATH, &found.id)?).await
        })?;
        let kept = decode::<GitSourceInfo>(&raw)?.url;
        parse::<GitUrl>(&kept, "the source's URL")?.to_string()
    };
    let typed = match sub.get_one::<PathBuf>("from-file") {
        Some(file) => read_file(file, MAX_GIT_TOKEN_LEN, true)?,
        None => run.input().secret_text(
            &format!("Token for {}: ", sanitize(&url)),
            "the token",
            MAX_GIT_TOKEN_LEN,
        )?,
    };
    let token: GitToken = parse(typed.expose_secret(), "the token")?;
    run.call(&async |client| {
        let found = call::app(client, &app).await?;
        let body = GitTokenRequest {
            url: url.clone(),
            token: Secret::new(token.expose_secret().to_owned()),
            username: username.as_ref().map(ToString::to_string),
        };
        client
            .put(&path(APP_GIT_TOKEN_PATH, &found.id)?, &body)
            .await
    })?;
    Ok(if run.options.json {
        Vec::new()
    } else {
        format!("Set the Git token of app {app}.\n").into_bytes()
    })
}

/// `rakitra git webhook ...`.
fn webhook(run: &mut Run<'_, '_, '_>, matches: &ArgMatches) -> Result<Vec<u8>, Failure> {
    // clap requires a subcommand.
    let (action, sub) = matches.subcommand().unwrap_or(("create", matches));
    let app: AppName = parse(text(sub, "app"), "APP")?;
    if action == "delete" {
        run.confirm(sub, &format!("Delete the webhook of app {app}?"))?;
        run.call(&async |client| {
            let found = call::app(client, &app).await?;
            client.delete(&path(APP_GIT_WEBHOOK_PATH, &found.id)?).await
        })?;
        return Ok(run.deleted(&format!("the webhook of app {app}")));
    }
    let (raw, github, gitlab) = run.call(&async |client| {
        let found = call::app(client, &app).await?;
        let raw = client
            .post_empty_raw(&path(APP_GIT_WEBHOOK_PATH, &found.id)?)
            .await?;
        let github = path(GITHUB_HOOK_PATH, &found.id)?;
        let gitlab = path(GITLAB_HOOK_PATH, &found.id)?;
        Ok((raw, github, gitlab))
    })?;
    if run.options.json {
        return Ok(json_line(&raw));
    }
    let shown: GitWebhookSecret = decode(&raw)?;
    Ok(format!(
        "The webhook secret of app {app}, shown only this once:\n\n  {}\n\n\
         Deliveries go to the panel's address, at this path:\n  \
         GitHub: {github}  (content type application/json)\n  \
         GitLab: {gitlab}\n",
        sanitize(&shown.secret.expose())
    )
    .into_bytes())
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
