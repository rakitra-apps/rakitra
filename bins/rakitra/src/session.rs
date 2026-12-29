//! `rakitra login`, `rakitra logout` and `rakitra remote` ([ADR 0016]).
//!
//! [ADR 0016]: https://github.com/rakitra-apps/rakitra/blob/develop/docs/adr/0016-cli.md#sesi-dan-file-config

use std::fmt::Write as _;
use std::io::Read;
use std::path::PathBuf;

use clap::ArgMatches;
use rakitra_api::{
    REAUTH_PATH, ReauthRequest, SESSION_PATH, SecondFactor, Secret, SignInRequest, SignedIn,
    Transport,
};
use rakitra_client::Client;
use rakitra_client::SessionToken;
use secrecy::zeroize::Zeroizing;
use secrecy::{ExposeSecret, SecretString};
use serde::Serialize;

use crate::config::{self, Config, LOCAL, Remote};
use crate::prompt::{self, Answer};
use crate::remote::{Address, RemoteName};
use crate::{
    Context, EXIT_FAILURE, EXIT_FORBIDDEN, EXIT_INTERRUPTED, EXIT_UNAUTHENTICATED, Failure, Io,
    Options, Target, config_failure, find, json_line, report, request, sanitize, target, usage,
};

/// `rakitra login`: signs in with a username, a password and, when the
/// account has one, a second factor, and keeps the session's token. With
/// an `ssh://` address, the remote is kept too.
pub(crate) fn login(
    context: &Context,
    options: &Options,
    matches: &ArgMatches,
    io: &mut Io<'_>,
) -> Result<Vec<u8>, Failure> {
    let path = config_path(context)?;
    let _lock = lock(&path, context, true)?;
    // A config that cannot be used fails before a password is asked.
    let mut config = load(&path)?;
    let Target { name, remote } = login_target(&config, options, matches)?;
    let mut input = Input {
        io,
        no_input: options.no_input,
    };
    let username = match matches.get_one::<String>("username") {
        Some(username) => username.clone(),
        None => input.visible("Username: ", "--username")?,
    };
    let password = input.secret("Password: ", "the password")?;
    let first = request(context, &remote.address, None, async |client| {
        client
            .post_raw(SESSION_PATH, &sign_in(&username, &password, None))
            .await
    });
    let raw = match first {
        Err(failure) if failure.code == "second_factor_required" => {
            let code = input.secret("TOTP code or recovery code: ", "the second factor")?;
            request(context, &remote.address, None, async |client| {
                client
                    .post_raw(SESSION_PATH, &sign_in(&username, &password, Some(&code)))
                    .await
            })?
        }
        other => other?,
    };
    let (signed, token) = session_of(&raw)?;
    // `local` always exists, so only a new remote is ever added here.
    if config.remote(name.as_str()).is_none() {
        config.add(name.clone(), remote.address.clone());
    }
    config.set_token(name.as_str(), Some(token));
    config::save(&path, &config).map_err(|error| config_failure(&error))?;
    if let Some(previous) = remote.token {
        end_previous(context, &remote.address, previous, options.json, input.io);
    }
    if options.json {
        return Ok(without_token(&raw));
    }
    let mut text = format!(
        "Signed in to {name} as {}.\n",
        sanitize(&signed.session.user.username)
    );
    if config.current() != name {
        // A String always takes more text.
        let _ = writeln!(
            text,
            "Use it with --remote {name}, or make it the default with: rakitra remote use {name}"
        );
    }
    Ok(text.into_bytes())
}

/// The answer of a sign-in or a re-authentication, and the token in it.
pub(crate) fn session_of(raw: &[u8]) -> Result<(SignedIn, SessionToken), Failure> {
    let mut signed: SignedIn = serde_json::from_slice(raw)
        .map_err(|error| Failure::from(&rakitra_client::Error::Decode(error)))?;
    let token = signed
        .token
        .take()
        .and_then(|token| SessionToken::new(SecretString::from(token.expose())).ok())
        .ok_or_else(|| Failure {
            exit: EXIT_FAILURE,
            code: "transport_failed".to_owned(),
            message: "rakitrad signed in without a session token this client can keep".to_owned(),
        })?;
    Ok((signed, token))
}

/// Proves the password, and the second factor when the account has one,
/// again for sudo mode ([ADR 0009]), after rakitrad answered
/// `reauth_required`. rakitrad hands out a new token in place of the old
/// one, which is kept in the config before it is returned.
///
/// Only at a terminal: a script gets exit code 4, as for the refusal.
///
/// [ADR 0009]: https://github.com/rakitra-apps/rakitra/blob/develop/docs/adr/0009-api-authentication.md
pub(crate) fn reauth(
    context: &Context,
    target: &Target,
    input: &mut Input<'_, '_>,
) -> Result<SessionToken, Failure> {
    let refused = |message: &str| Failure {
        exit: EXIT_FORBIDDEN,
        code: "reauth_required".to_owned(),
        message: message.to_owned(),
    };
    // Sudo mode belongs to a session: without a token there is none.
    let Some(old) = target.remote.token.clone() else {
        return Err(refused(&format!(
            "this needs a session in sudo mode; sign in with: rakitra login --remote {}",
            target.name
        )));
    };
    if !input.can_ask() {
        return Err(refused(
            "this needs the password again (sudo mode), which is asked only at a terminal \
             without --no-input",
        ));
    }
    // Reauth replaces the token: the config is locked before it is sent,
    // so the new one can always be kept.
    let path = config_path(context)?;
    let _lock = lock(&path, context, false)?;
    let mut config = load(&path)?;
    // stderr is the terminal the prompt writes to: a failed write shows
    // in the prompt's own.
    let _ = writeln!(input.io.stderr, "This needs your password again.");
    let password = input.secret("Password: ", "the password")?;
    let address = &target.remote.address;
    let send = |code: Option<&SecretString>| {
        let body = ReauthRequest {
            password: Secret::new(password.expose_secret().to_owned()),
            second_factor: code.map(|code| second_factor(code.expose_secret())),
        };
        request(context, address, Some(old.clone()), async |client| {
            client.post_raw(REAUTH_PATH, &body).await
        })
    };
    let raw = match send(None) {
        Err(failure) if failure.code == "second_factor_required" => {
            let code = input.secret("TOTP code or recovery code: ", "the second factor")?;
            send(Some(&code))?
        }
        other => other?,
    };
    let (_, token) = session_of(&raw)?;
    if keep_reauthed(&mut config, target, &token) {
        config::save(&path, &config).map_err(|error| config_failure(&error))?;
    }
    Ok(token)
}

/// [`reauth`] for the terminal UI, over the client it already has: it
/// asked for the password and second factor itself. The client goes on
/// with the new token.
pub(crate) async fn reauth_over(
    client: &mut Client,
    context: &Context,
    target: &Target,
    password: &SecretString,
    code: Option<&SecretString>,
) -> Result<(), Failure> {
    let path = config_path(context)?;
    // A lock on the config file, not one other tasks wait on: the terminal
    // UI is one task.
    let _lock = lock(&path, context, false)?;
    let mut config = load(&path)?;
    let body = ReauthRequest {
        password: Secret::new(password.expose_secret().to_owned()),
        second_factor: code.map(|code| second_factor(code.expose_secret())),
    };
    let raw = client
        .post_raw(REAUTH_PATH, &body)
        .await
        .map_err(|error| Failure::from(&error))?;
    let (_, token) = session_of(&raw)?;
    client.set_token(token.clone());
    if keep_reauthed(&mut config, target, &token) {
        config::save(&path, &config).map_err(|error| config_failure(&error))?;
    }
    Ok(())
}

/// Keeps `token` for `target` in `config`, unless the remote was removed
/// or pointed elsewhere since the command read it; says whether it did. The old token no
/// longer works, so the new one takes its place even after a `logout`
/// meanwhile: dropped, it would be a session nobody can sign out of.
fn keep_reauthed(config: &mut Config, target: &Target, token: &SessionToken) -> bool {
    let same = config
        .remote(target.name.as_str())
        .is_some_and(|remote| remote.address == target.remote.address);
    if same {
        config.set_token(target.name.as_str(), Some(token.clone()));
    }
    same
}

/// Forgets the token kept for `target`, whose session rakitrad ended,
/// unless the remote was removed or pointed elsewhere, or another token
/// was kept for it, since the command read it: a sign-in meanwhile is a
/// session still alive.
pub(crate) fn forget(context: &Context, target: &Target) -> Result<(), Failure> {
    let path = config_path(context)?;
    let _lock = lock(&path, context, false)?;
    let mut config = load(&path)?;
    let ended = target.remote.token.as_ref().map(SessionToken::expose);
    let same = config.remote(target.name.as_str()).is_some_and(|remote| {
        remote.address == target.remote.address
            && remote.token.as_ref().map(SessionToken::expose) == ended
    });
    if same {
        config.set_token(target.name.as_str(), None);
        config::save(&path, &config).map_err(|error| config_failure(&error))?;
    }
    Ok(())
}

/// The remote `login` signs in to.
fn login_target(
    config: &Config,
    options: &Options,
    matches: &ArgMatches,
) -> Result<Target, Failure> {
    let Some(text) = matches.get_one::<String>("address") else {
        return target(config, options.remote.as_deref());
    };
    if options.remote.is_some() {
        return Err(usage("give an address or --remote, not both".to_owned()));
    }
    let named = matches.get_one::<String>("as");
    let address = match text.parse::<Address>() {
        Ok(address @ (Address::Ssh(_) | Address::Https(_))) => address,
        Ok(Address::Local) if named.is_none() => return target(config, Some(LOCAL)),
        Ok(Address::Local) => {
            return Err(usage(format!(
                "--as names an ssh:// or https:// remote; `{LOCAL}` keeps its name"
            )));
        }
        Err(error) => return Err(usage(error.to_string())),
    };
    let name = match named {
        Some(name) => name
            .parse::<RemoteName>()
            .map_err(|error| usage(format!("--as: {error}")))?,
        None => address.default_name().ok_or_else(|| {
            usage("this address needs a name for the remote: add --as <name>".to_owned())
        })?,
    };
    if name.is_local() {
        return Err(usage(format!(
            "`{LOCAL}` is this machine's socket; give the remote another name with --as"
        )));
    }
    match config.remote(name.as_str()) {
        // Signing in again: the session it had is ended after the new one.
        Some(remote) if remote.address == address => Ok(Target { name, remote }),
        Some(remote) => Err(usage(format!(
            "the remote `{name}` is at {}; remove it first with `rakitra remote remove {name}`, \
             or give this one another name with --as",
            remote.address
        ))),
        None => Ok(Target {
            name,
            remote: Remote {
                address,
                token: None,
            },
        }),
    }
}

/// `rakitra logout`: ends the session on rakitrad and forgets its token,
/// even when rakitrad cannot be reached.
pub(crate) fn logout(context: &Context, options: &Options) -> Result<Vec<u8>, Failure> {
    let path = config_path(context)?;
    let _lock = lock(&path, context, false)?;
    let mut config = load(&path)?;
    let Target { name, remote } = target(&config, options.remote.as_deref())?;
    let Some(token) = remote.token else {
        return Ok(if options.json {
            Vec::new()
        } else {
            format!("Not signed in to {name}.\n").into_bytes()
        });
    };
    let ended = end_session(context, &remote.address, token);
    config.set_token(name.as_str(), None);
    config::save(&path, &config).map_err(|error| config_failure(&error))?;
    ended.map_err(|failure| Failure {
        message: format!(
            "signed out here, but rakitrad did not end the session, which may still be alive: {}",
            failure.message
        ),
        ..failure
    })?;
    Ok(if options.json {
        Vec::new()
    } else {
        format!("Signed out of {name}.\n").into_bytes()
    })
}

/// `rakitra remote list|use|remove`.
pub(crate) fn remote(
    context: &Context,
    options: &Options,
    matches: &ArgMatches,
) -> Result<Vec<u8>, Failure> {
    match matches.subcommand() {
        Some(("use", sub)) => remote_use(context, options, sub),
        Some(("remove", sub)) => remote_remove(context, options, sub),
        _ => remote_list(context, options),
    }
}

/// One remote in `rakitra remote list --json`.
#[derive(Serialize)]
struct ListedRemote {
    name: String,
    address: String,
    signed_in: bool,
}

/// `rakitra remote list --json`.
#[derive(Serialize)]
struct RemoteList {
    current: String,
    remotes: Vec<ListedRemote>,
}

/// `rakitra remote list`: every remote, the default one marked.
fn remote_list(context: &Context, options: &Options) -> Result<Vec<u8>, Failure> {
    let config = match &context.config {
        Some(path) => load(path)?,
        None => Config::default(),
    };
    let current = config.current();
    let remotes: Vec<ListedRemote> = config
        .remotes()
        .into_iter()
        .map(|(name, remote)| ListedRemote {
            name: name.to_string(),
            address: remote.address.to_string(),
            signed_in: remote.token.is_some(),
        })
        .collect();
    if options.json {
        let list = RemoteList {
            current: current.to_string(),
            remotes,
        };
        // Strings and booleans always serialize.
        return Ok(json_line(&serde_json::to_vec(&list).unwrap_or_default()));
    }
    let name_width = remotes
        .iter()
        .map(|remote| remote.name.len())
        .fold("NAME".len(), usize::max);
    let address_width = remotes
        .iter()
        .map(|remote| remote.address.len())
        .fold("ADDRESS".len(), usize::max);
    let mut text = format!(
        "  {:name_width$}  {:address_width$}  SIGNED IN\n",
        "NAME", "ADDRESS"
    );
    for remote in &remotes {
        let marker = if remote.name == current.as_str() {
            '*'
        } else {
            ' '
        };
        let signed_in = if remote.signed_in { "yes" } else { "no" };
        // A String always takes more text.
        let _ = writeln!(
            text,
            "{marker} {:name_width$}  {:address_width$}  {signed_in}",
            remote.name, remote.address
        );
    }
    Ok(text.into_bytes())
}

/// `rakitra remote use <name>`: the remote used without `--remote`.
fn remote_use(
    context: &Context,
    options: &Options,
    matches: &ArgMatches,
) -> Result<Vec<u8>, Failure> {
    let path = config_path(context)?;
    let _lock = lock(&path, context, true)?;
    let mut config = load(&path)?;
    let Target { name, .. } = named(&config, matches)?;
    config.set_current(name.clone());
    config::save(&path, &config).map_err(|error| config_failure(&error))?;
    Ok(if options.json {
        Vec::new()
    } else {
        format!("The default remote is now {name}.\n").into_bytes()
    })
}

/// `rakitra remote remove <name>`: ends the remote's session, then forgets
/// the remote, even when its server cannot be reached.
fn remote_remove(
    context: &Context,
    options: &Options,
    matches: &ArgMatches,
) -> Result<Vec<u8>, Failure> {
    let path = config_path(context)?;
    let _lock = lock(&path, context, false)?;
    let mut config = load(&path)?;
    let Target { name, remote } = named(&config, matches)?;
    if name.is_local() {
        return Err(usage(format!(
            "`{LOCAL}` cannot be removed; sign out of it with: rakitra logout --remote {LOCAL}"
        )));
    }
    let ended = remote
        .token
        .map_or(Ok(()), |token| end_session(context, &remote.address, token));
    config.remove(name.as_str());
    config::save(&path, &config).map_err(|error| config_failure(&error))?;
    ended.map_err(|failure| Failure {
        message: format!(
            "removed {name} here, but rakitrad did not end its session, which may still be alive: {}",
            failure.message
        ),
        ..failure
    })?;
    Ok(if options.json {
        Vec::new()
    } else {
        format!("Removed {name}.\n").into_bytes()
    })
}

/// The remote named by the `name` argument.
fn named(config: &Config, matches: &ArgMatches) -> Result<Target, Failure> {
    let text = matches.get_one::<String>("name").map_or("", String::as_str);
    find(config, text, "")
}

/// Ends the session of `token` on rakitrad at `address`. `401` means it
/// had already ended.
fn end_session(context: &Context, address: &Address, token: SessionToken) -> Result<(), Failure> {
    match request(context, address, Some(token), async |client| {
        client.delete(SESSION_PATH).await
    }) {
        Err(failure) if failure.exit != EXIT_UNAUTHENTICATED => Err(failure),
        _ => Ok(()),
    }
}

/// Ends the session a new sign-in replaced, so its token, forgotten here,
/// does not stay alive on rakitrad. The sign-in has succeeded either way:
/// a failure is only a warning, on stderr in the shape of an error.
fn end_previous(
    context: &Context,
    address: &Address,
    previous: SessionToken,
    json: bool,
    io: &mut Io<'_>,
) {
    if let Err(failure) = end_session(context, address, previous) {
        let warning = Failure {
            message: format!(
                "warning: the previous session was not ended and may still be alive: {}",
                failure.message
            ),
            ..failure
        };
        report(&warning, json, io.stderr);
    }
}

/// The body of a sign-in.
pub(crate) fn sign_in(
    username: &str,
    password: &SecretString,
    code: Option<&SecretString>,
) -> SignInRequest {
    SignInRequest {
        username: username.to_owned(),
        password: Secret::new(password.expose_secret().to_owned()),
        second_factor: code.map(|code| second_factor(code.expose_secret())),
        transport: Transport::Bearer,
    }
}

/// Six digits, with whitespace anywhere as authenticator apps show them
/// (`123 456`), are a TOTP code, sent as the digits alone; anything else
/// is tried as a recovery code, as typed.
fn second_factor(code: &str) -> SecondFactor {
    let digits: String = code
        .chars()
        .filter(|character| !character.is_whitespace())
        .take(7)
        .collect();
    if digits.len() == 6 && digits.bytes().all(|byte| byte.is_ascii_digit()) {
        SecondFactor::Totp(Secret::new(digits))
    } else {
        SecondFactor::RecoveryCode(Secret::new(code.to_owned()))
    }
}

/// The sign-in answer for `--json`: as sent, without the token, which
/// stays in the config file only.
fn without_token(raw: &[u8]) -> Vec<u8> {
    let mut answer: serde_json::Value = serde_json::from_slice(raw).unwrap_or_default();
    if let Some(fields) = answer.as_object_mut() {
        fields.remove("token");
    }
    // A JSON value always serializes.
    json_line(&serde_json::to_vec(&answer).unwrap_or_default())
}

/// Where the config file is.
fn config_path(context: &Context) -> Result<PathBuf, Failure> {
    context.config.clone().ok_or_else(|| Failure {
        exit: EXIT_FAILURE,
        code: "config_invalid".to_owned(),
        message: "cannot tell where the config file goes: set HOME or XDG_CONFIG_HOME".to_owned(),
    })
}

/// The lock on the config, for a run that changes it; see [`config::lock`]
/// for `create`.
fn lock(
    path: &std::path::Path,
    context: &Context,
    create: bool,
) -> Result<config::ConfigLock, Failure> {
    match config::lock(path, context.config_wait, create) {
        Ok(Some(lock)) => Ok(lock),
        Ok(None) => Err(Failure {
            exit: EXIT_FAILURE,
            code: "config_busy".to_owned(),
            message: format!(
                "another rakitra is changing {}; try again when it is done",
                path.display()
            ),
        }),
        Err(error) => Err(config_failure(&error)),
    }
}

fn load(path: &std::path::Path) -> Result<Config, Failure> {
    config::load(path).map_err(|error| config_failure(&error))
}

/// Where answers come from: the prompt, when there is a terminal and
/// `--no-input` is not set, else stdin for secrets.
pub(crate) struct Input<'a, 'io> {
    pub(crate) io: &'a mut Io<'io>,
    pub(crate) no_input: bool,
}

impl Input<'_, '_> {
    /// Whether a question can be asked at the terminal.
    pub(crate) const fn can_ask(&self) -> bool {
        !self.no_input && self.io.prompt.is_some()
    }

    /// A visible answer: only from the prompt, else `flag` is required.
    pub(crate) fn visible(&mut self, label: &str, flag: &str) -> Result<String, Failure> {
        if self.no_input {
            return Err(usage(format!("{flag} is required with --no-input")));
        }
        match self.io.prompt.as_deref_mut() {
            Some(prompt) => answer(prompt.ask(label, false)),
            None => Err(usage(format!("{flag} is required without a terminal"))),
        }
    }

    /// A secret: from the prompt without echo, else a line of stdin.
    pub(crate) fn secret(&mut self, label: &str, what: &str) -> Result<SecretString, Failure> {
        let line = match (
            self.no_input,
            self.io.prompt.as_deref_mut(),
            self.io.stdin.as_deref_mut(),
        ) {
            (false, Some(prompt), _) => prompt.ask(label, true),
            (_, _, Some(stdin)) => prompt::read_line(stdin),
            (true, _, None) => {
                return Err(usage(format!(
                    "{what} is read from stdin with --no-input, and stdin is a terminal"
                )));
            }
            // stdin is a terminal but stderr is not: no place to ask.
            (false, _, None) => {
                return Err(usage(format!(
                    "{what} cannot be asked without a terminal on stderr; pipe it to stdin"
                )));
            }
        };
        answer(line).map(SecretString::from)
    }

    /// A secret that may span lines, such as an env var's value: from the
    /// prompt without echo (one line), else the whole of stdin less one
    /// final newline. More than `max` bytes is refused.
    pub(crate) fn secret_text(
        &mut self,
        label: &str,
        what: &str,
        max: usize,
    ) -> Result<SecretString, Failure> {
        if !self.no_input
            && let Some(prompt) = self.io.prompt.as_deref_mut()
        {
            return answer(prompt.ask(label, true)).map(SecretString::from);
        }
        match self.io.stdin.as_deref_mut() {
            Some(stdin) => read_all(stdin, what, max, true),
            None if self.no_input => Err(usage(format!(
                "{what} is read from stdin with --no-input, and stdin is a terminal"
            ))),
            // stdin is a terminal but stderr is not: no place to ask.
            None => Err(usage(format!(
                "{what} cannot be asked without a terminal on stderr; pipe it to stdin"
            ))),
        }
    }
}

/// All of `input` as UTF-8, less one final newline (`\n` or `\r\n`) when
/// `trim` says so; more than `max` bytes is refused without reading the
/// rest. A failure names `what` and never repeats what was read.
pub(crate) fn read_all<R: Read + ?Sized>(
    input: &mut R,
    what: &str,
    max: usize,
    trim: bool,
) -> Result<SecretString, Failure> {
    // Two bytes more than `max` for the newline that may be trimmed, and
    // one more to tell that there was too much. Read into room made once
    // and wiped after, so no copy of a secret is left behind.
    let room = max.saturating_add(3);
    let mut bytes = Zeroizing::new(Vec::with_capacity(room));
    Read::take(&mut *input, u64::try_from(room).unwrap_or(u64::MAX))
        .read_to_end(&mut bytes)
        .map_err(|error| usage(format!("cannot read {what}: {error}")))?;
    // Input that fills the room is still over `max` once trimmed.
    let mut kept: &[u8] = &bytes;
    if trim && let Some(line) = kept.strip_suffix(b"\n") {
        kept = line.strip_suffix(b"\r").unwrap_or(line);
    }
    if kept.len() > max {
        return Err(usage(format!("{what} is longer than {max} bytes")));
    }
    let text = std::str::from_utf8(kept).map_err(|_| usage(format!("{what} is not UTF-8")))?;
    Ok(SecretString::from(text))
}

/// The text of an answer, or why there is none.
fn answer(read: std::io::Result<Answer>) -> Result<String, Failure> {
    match read {
        Ok(Answer::Line(line)) => Ok(line),
        Ok(Answer::End) => Err(usage("the input ended before the answer".to_owned())),
        Ok(Answer::Interrupted) => Err(Failure {
            exit: EXIT_INTERRUPTED,
            code: "interrupted".to_owned(),
            message: "interrupted".to_owned(),
        }),
        Err(error) => Err(usage(format!("cannot read the answer: {error}"))),
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
