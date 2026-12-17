//! `rakitra user` ([ADR 0016]): the accounts that sign in to rakitrad.
//!
//! - A user is named by username, checked here by the rules rakitrad
//!   uses, so a typo costs no request; the API's id is looked up first.
//! - A new password is asked twice without echo at a terminal, and must
//!   match; without one it is a line of stdin. It is never an argument.
//!   Its rules (length, characters) are rakitrad's to check.
//! - Root on the server, without signing in, has the emergency path of
//!   [ADR 0009]: `list`, `create` (the first owner only, while there is
//!   no user), `reset-password`, `reset-second-factor` and
//!   `revoke-sessions`. Nothing here tells root apart: a request without
//!   a session reaches rakitrad, which knows the caller's uid.
//! - A signed-in user needs sudo mode for everything but `list`; the
//!   password is asked again when rakitrad says so ([`crate::call`]).
//! - A change to the caller's own account ends its session too: the
//!   token kept here is then forgotten. A refused token may be stale, so
//!   root is told how to drop it and take the emergency path.
//!
//! [ADR 0016]: https://github.com/rakitra-apps/rakitra/blob/develop/docs/adr/0016-cli.md
//! [ADR 0009]: https://github.com/rakitra-apps/rakitra/blob/develop/docs/adr/0009-api-authentication.md

use clap::{Arg, ArgAction, ArgMatches, Command};
use rakitra_api::{
    CurrentSession, NewPasswordRequest, NewUserRequest, Role, SESSION_PATH, Secret,
    USER_PASSWORD_PATH, USER_PATH, USER_SECOND_FACTOR_PATH, USER_SESSIONS_PATH, USERS_PATH,
    UserInfo, Users,
};
use rakitra_client::{Client, Error};
use rakitra_core::Username;
use secrecy::{ExposeSecret, SecretString};

use crate::call::{self, parse, path};
use crate::session::Input;
use crate::table::Table;
use crate::workloads::{Run, decode, text};
use crate::{Context, EXIT_UNAUTHENTICATED, Failure, Io, Options, sanitize, usage};

/// What the help says about root's emergency path.
const EMERGENCY: &str = "Root on the server may, without signing in, list users, create the \
                         first owner while there is none, reset a password or a second factor, \
                         and end a user's sessions: run it as root with sudo -i.";

/// The subcommand `user`.
pub(crate) fn command() -> Command {
    let username = || Arg::new("username").value_name("USERNAME").required(true);
    let yes = |what: &'static str| {
        Arg::new("yes")
            .long("yes")
            .short('y')
            .action(ArgAction::SetTrue)
            .help(what)
    };
    Command::new("user")
        .about("List, create and delete users, and reset their credentials")
        .long_about(format!(
            "List, create and delete users, and reset their credentials.\n\n\
             Everything but list needs the password again (sudo mode).\n\n{EMERGENCY}"
        ))
        .subcommand_required(true)
        .subcommand(Command::new("list").about("List the users"))
        .subcommand(
            Command::new("create")
                .about("Create a user, an owner")
                .long_about(
                    "Create a user, an owner.\n\n\
                     The password is asked twice without echo on a terminal; otherwise \
                     it is read from stdin, one line.",
                )
                .arg(username()),
        )
        .subcommand(
            Command::new("delete")
                .about("Delete a user, with their sessions")
                .arg(username())
                .arg(yes("Delete without asking")),
        )
        .subcommand(
            Command::new("reset-password")
                .about("Set a user's password and end their sessions")
                .long_about(
                    "Set a user's password and end their sessions.\n\n\
                     The password is asked twice without echo on a terminal; otherwise \
                     it is read from stdin, one line.",
                )
                .arg(username()),
        )
        .subcommand(
            Command::new("reset-second-factor")
                .about("Remove a user's TOTP and recovery codes, and end their sessions")
                .arg(username())
                .arg(yes("Remove without asking")),
        )
        .subcommand(
            Command::new("revoke-sessions")
                .about("End every session of a user")
                .arg(username()),
        )
}

/// `rakitra user ...`.
pub(crate) fn user(
    context: &Context,
    options: &Options,
    matches: &ArgMatches,
    io: &mut Io<'_>,
) -> Result<Vec<u8>, Failure> {
    // clap requires a subcommand.
    let (action, sub) = matches.subcommand().unwrap_or(("list", matches));
    if action == "list" {
        let mut run = Run::new(context, options, io)?;
        let raw = run
            .call(&async |client| client.get_raw(USERS_PATH).await)
            .map_err(|failure| stale(failure, &run))?;
        return run.list(&raw, |users: Users| {
            let mut table = Table::new(&["USERNAME", "ROLE", "ID"]);
            for user in users.users {
                table.row([user.username, role(user.role).to_owned(), user.id]);
            }
            table
        });
    }
    let username: Username = parse(text(sub, "username"), "USERNAME")?;
    let mut run = Run::new(context, options, io)?;
    match action {
        "create" => {
            let password = new_password(&mut run.input(), &username)?;
            let body = NewUserRequest {
                username: username.to_string(),
                password: Secret::new(password.expose_secret().to_owned()),
            };
            let raw = run
                .call(&async |client| client.post_raw(USERS_PATH, &body).await)
                .map_err(|failure| stale(failure, &run))?;
            if run.options.json {
                return Ok(crate::json_line(&raw));
            }
            let created: UserInfo = decode(&raw)?;
            Ok(format!(
                "Created user {} ({}).\n",
                sanitize(&created.username),
                role(created.role)
            )
            .into_bytes())
        }
        "delete" => {
            run.confirm(
                sub,
                &format!("Delete user {username}, with their sessions?"),
            )?;
            let own = change(&mut run, &username, &async |client, id| {
                client.delete(&path(USER_PATH, id)?).await
            })?;
            let text = run.deleted(&format!("user {username}"));
            Ok(signed_out_if(&mut run, own, text))
        }
        "reset-password" => {
            let password = new_password(&mut run.input(), &username)?;
            let body = NewPasswordRequest {
                password: Secret::new(password.expose_secret().to_owned()),
            };
            let own = change(&mut run, &username, &async |client, id| {
                client.put(&path(USER_PASSWORD_PATH, id)?, &body).await
            })?;
            let text = said(
                &run,
                &format!("Set a new password for {username}; every session of theirs ended.\n"),
            );
            Ok(signed_out_if(&mut run, own, text))
        }
        "reset-second-factor" => {
            run.confirm(
                sub,
                &format!("Remove the TOTP and recovery codes of {username}?"),
            )?;
            let own = change(&mut run, &username, &async |client, id| {
                client.delete(&path(USER_SECOND_FACTOR_PATH, id)?).await
            })?;
            let text = said(
                &run,
                &format!(
                    "Removed the second factor of {username}; every session of theirs ended. \
                     They can set it up again once signed in.\n"
                ),
            );
            Ok(signed_out_if(&mut run, own, text))
        }
        _ => {
            let own = change(&mut run, &username, &async |client, id| {
                client.delete(&path(USER_SESSIONS_PATH, id)?).await
            })?;
            let text = said(&run, &format!("Ended every session of {username}.\n"));
            Ok(signed_out_if(&mut run, own, text))
        }
    }
}

/// Sends `send` with the id of the user called `username`; says whether
/// that user is the one signed in, whose session rakitrad then ended.
fn change(
    run: &mut Run<'_, '_, '_>,
    username: &Username,
    send: &impl AsyncFn(&mut Client, &str) -> Result<(), Error>,
) -> Result<bool, Failure> {
    let signed_in = run.signed_in();
    let outcome = run.call(&async |client| {
        // Root on the emergency path has no session to lose.
        let me = if signed_in {
            let current: CurrentSession = client.get(SESSION_PATH).await?;
            Some(current.session.user.id)
        } else {
            None
        };
        let id = id_of(client, username).await?;
        send(client, &id).await?;
        Ok(me.is_some_and(|me| me == id))
    });
    outcome.map_err(|failure| stale(failure, run))
}

/// `text`, after forgetting the session token when the change was to the
/// account signed in (`own`): rakitrad ended that session. The change is
/// made either way: a token that cannot be forgotten is only a warning.
fn signed_out_if(run: &mut Run<'_, '_, '_>, own: bool, text: Vec<u8>) -> Vec<u8> {
    if !own {
        return text;
    }
    if let Err(failure) = run.forget_session() {
        let warning = Failure {
            message: format!(
                "warning: the change was made and ended your session, but its token is still \
                 kept here: {}; drop it with: rakitra logout --remote {}",
                failure.message,
                run.remote_name()
            ),
            ..failure
        };
        crate::report(&warning, run.options.json, run.io.stderr);
        return text;
    }
    let mut text = text;
    if !run.options.json {
        text.extend_from_slice(
            format!(
                "That was your own account: you are signed out of {}.\n",
                run.remote_name()
            )
            .as_bytes(),
        );
    }
    text
}

/// `failure`, with root's way out when rakitrad refused a session kept
/// here, which may be stale: root on the server acts without one.
fn stale(failure: Failure, run: &Run<'_, '_, '_>) -> Failure {
    if failure.exit != EXIT_UNAUTHENTICATED || !run.signed_in() {
        return failure;
    }
    Failure {
        message: format!(
            "{}; or, as root on the server, sign out with rakitra logout --remote {} to \
             act without a session",
            failure.message,
            run.remote_name()
        ),
        ..failure
    }
}

/// What a change without an answer prints: nothing with `--json`.
fn said(run: &Run<'_, '_, '_>, text: &str) -> Vec<u8> {
    if run.options.json {
        Vec::new()
    } else {
        text.as_bytes().to_vec()
    }
}

/// A role as written for people; one this build does not know is
/// `unknown`.
const fn role(role: Role) -> &'static str {
    match role {
        Role::Owner => "owner",
        _ => "unknown",
    }
}

/// The id of the user called `username`.
async fn id_of(client: &mut Client, username: &Username) -> Result<String, Error> {
    let users: Users = client.get(USERS_PATH).await?;
    users
        .users
        .into_iter()
        .find(|user| user.username == username.as_str())
        .map(|user| user.id)
        .ok_or_else(|| {
            call::missing(format!(
                "there is no user `{username}`; see them with: rakitra user list"
            ))
        })
}

/// A new password for `username`: asked twice at a terminal, where both
/// must match, else one line of stdin. Nothing is sent when they differ.
fn new_password(input: &mut Input<'_, '_>, username: &Username) -> Result<SecretString, Failure> {
    let what = "the new password";
    let password = input.secret(&format!("New password for {username}: "), what)?;
    if input.can_ask() {
        let again = input.secret("Repeat it: ", what)?;
        if again.expose_secret() != password.expose_secret() {
            return Err(usage(
                "the two passwords differ; nothing was changed".to_owned(),
            ));
        }
    }
    Ok(password)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
