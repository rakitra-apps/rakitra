//! `rakitra login` and `rakitra logout` ([ADR 0016]).
//!
//! [ADR 0016]: https://github.com/rakitra-apps/rakitra/blob/develop/docs/adr/0016-cli.md#sesi-dan-file-config

use std::path::PathBuf;

use clap::ArgMatches;
use rakitra_api::{SESSION_PATH, SecondFactor, Secret, SignInRequest, SignedIn, Transport};
use rakitra_client::SessionToken;
use secrecy::{ExposeSecret, SecretString};

use crate::config::{self, Config};
use crate::prompt::{self, Answer};
use crate::{
    Context, EXIT_FAILURE, EXIT_INTERRUPTED, EXIT_UNAUTHENTICATED, EXIT_USAGE, Failure, Io,
    Options, json_line, report, request, sanitize,
};

/// `rakitra login`: signs in with a username, a password and, when the
/// account has one, a second factor, and keeps the session's token.
pub(crate) fn login(
    context: &Context,
    options: &Options,
    matches: &ArgMatches,
    io: &mut Io<'_>,
) -> Result<Vec<u8>, Failure> {
    let path = config_path(context)?;
    // A config that cannot be used fails before a password is asked.
    let mut config = load(&path)?;
    let mut input = Input {
        io,
        no_input: options.no_input,
    };
    let username = match matches.get_one::<String>("username") {
        Some(username) => username.clone(),
        None => input.visible("Username: ", "--username")?,
    };
    let password = input.secret("Password: ", "the password")?;
    let first = request(context, None, async |client| {
        client
            .post_raw(SESSION_PATH, &sign_in(&username, &password, None))
            .await
    });
    let raw = match first {
        Err(failure) if failure.code == "second_factor_required" => {
            let code = input.secret("TOTP code or recovery code: ", "the second factor")?;
            request(context, None, async |client| {
                client
                    .post_raw(SESSION_PATH, &sign_in(&username, &password, Some(&code)))
                    .await
            })?
        }
        other => other?,
    };
    let signed: SignedIn = serde_json::from_slice(&raw)
        .map_err(|error| Failure::from(&rakitra_client::Error::Decode(error)))?;
    let token = signed
        .token
        .and_then(|token| SessionToken::new(SecretString::from(token.expose())).ok())
        .ok_or_else(|| Failure {
            exit: EXIT_FAILURE,
            code: "transport_failed".to_owned(),
            message: "rakitrad signed in without a session token this client can keep".to_owned(),
        })?;
    let previous = config.token(&options.remote).cloned();
    config.set_token(&options.remote, Some(token));
    config::save(&path, &config).map_err(|error| config_failure(&error))?;
    if let Some(previous) = previous {
        end_previous(context, previous, options.json, input.io);
    }
    if options.json {
        return Ok(without_token(&raw));
    }
    Ok(format!(
        "Signed in to {} as {}.\n",
        options.remote,
        sanitize(&signed.session.user.username)
    )
    .into_bytes())
}

/// `rakitra logout`: ends the session on rakitrad and forgets its token,
/// even when rakitrad cannot be reached.
pub(crate) fn logout(context: &Context, options: &Options) -> Result<Vec<u8>, Failure> {
    let path = config_path(context)?;
    let mut config = load(&path)?;
    let Some(token) = config.token(&options.remote).cloned() else {
        return Ok(if options.json {
            Vec::new()
        } else {
            format!("Not signed in to {}.\n", options.remote).into_bytes()
        });
    };
    let ended = request(context, Some(token), async |client| {
        client.delete(SESSION_PATH).await
    });
    config.set_token(&options.remote, None);
    config::save(&path, &config).map_err(|error| config_failure(&error))?;
    match ended {
        // 401: the session had already ended on rakitrad.
        Err(failure) if failure.exit != EXIT_UNAUTHENTICATED => Err(Failure {
            message: format!(
                "signed out here, but rakitrad did not end the session, which may still be alive: {}",
                failure.message
            ),
            ..failure
        }),
        _ if options.json => Ok(Vec::new()),
        _ => Ok(format!("Signed out of {}.\n", options.remote).into_bytes()),
    }
}

/// Ends the session a new sign-in replaced, so its token, forgotten here,
/// does not stay alive on rakitrad. The sign-in has succeeded either way:
/// a failure is only a warning, on stderr in the shape of an error.
fn end_previous(context: &Context, previous: SessionToken, json: bool, io: &mut Io<'_>) {
    let ended = request(context, Some(previous), async |client| {
        client.delete(SESSION_PATH).await
    });
    // 401: the previous session had already ended.
    if let Err(failure) = ended
        && failure.exit != EXIT_UNAUTHENTICATED
    {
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
fn sign_in(username: &str, password: &SecretString, code: Option<&SecretString>) -> SignInRequest {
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

fn load(path: &std::path::Path) -> Result<Config, Failure> {
    config::load(path).map_err(|error| config_failure(&error))
}

fn config_failure(error: &config::ConfigError) -> Failure {
    Failure {
        exit: EXIT_FAILURE,
        code: "config_invalid".to_owned(),
        message: error.to_string(),
    }
}

/// Where answers come from: the prompt, when there is a terminal and
/// `--no-input` is not set, else stdin for secrets.
struct Input<'a, 'io> {
    io: &'a mut Io<'io>,
    no_input: bool,
}

impl Input<'_, '_> {
    /// A visible answer: only from the prompt, else `flag` is required.
    fn visible(&mut self, label: &str, flag: &str) -> Result<String, Failure> {
        if self.no_input {
            return Err(usage(format!("{flag} is required with --no-input")));
        }
        match self.io.prompt.as_deref_mut() {
            Some(prompt) => answer(prompt.ask(label, false)),
            None => Err(usage(format!("{flag} is required without a terminal"))),
        }
    }

    /// A secret: from the prompt without echo, else a line of stdin.
    fn secret(&mut self, label: &str, what: &str) -> Result<SecretString, Failure> {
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

fn usage(message: String) -> Failure {
    Failure {
        exit: EXIT_USAGE,
        code: "invalid_argument".to_owned(),
        message,
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
