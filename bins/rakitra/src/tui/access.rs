//! Users, who holds a role in a project, and your own API tokens and
//! passkeys: what the pages show and the changes their keys ask for. A
//! passkey is registered in the web panel only.

use rakitra_api::{
    ACCOUNT_PASSKEY_PATH, ACCOUNT_TOKEN_PATH, ACCOUNT_TOKENS_PATH, ApiTokens,
    ENVIRONMENT_GRANT_PATH, ENVIRONMENT_GRANTS_PATH, GrantRole, Grants, NewApiTokenRequest,
    PROJECT_GRANT_PATH, PROJECT_GRANTS_PATH, Passkeys, Role, SetGrantRequest, TokenAccess,
    USER_PATH, USER_SECOND_FACTOR_PATH, USER_SESSIONS_PATH, USERS_PATH, Users,
};
use rakitra_core::{TokenName, Username};
use secrecy::SecretString;

use super::act::{Action, Verb};
use super::screen::{Content, Item, Row, Tone};
use crate::call::{parse, path};
use crate::table::utc;

/// A project or environment by name and id.
pub(super) type Named = (String, String);

/// The longest a token may live, as for `rakitra token create`.
const MAX_TOKEN_DAYS: u16 = 365;

const fn role_word(role: Role) -> &'static str {
    match role {
        Role::Owner => "owner",
        Role::Member => "member",
        _ => "unknown",
    }
}

const fn grant_word(role: GrantRole) -> &'static str {
    match role {
        GrantRole::Viewer => "viewer",
        GrantRole::Developer => "developer",
        GrantRole::Admin => "admin",
        _ => "unknown",
    }
}

const fn access_word(access: TokenAccess) -> &'static str {
    match access {
        TokenAccess::Read => "read",
        TokenAccess::Write => "write",
        _ => "unknown",
    }
}

fn when(at_unix_ms: Option<i64>) -> String {
    at_unix_ms.map_or_else(|| "never".to_owned(), utc)
}

pub(super) fn users(found: &Users) -> Content {
    let rows = found
        .users
        .iter()
        .map(|user| Row {
            cells: vec![
                (user.username.clone(), Tone::Plain),
                (role_word(user.role).to_owned(), Tone::Muted),
            ],
            item: Item::User {
                id: user.id.clone(),
                username: user.username.clone(),
            },
        })
        .collect();
    Content {
        lines: Vec::new(),
        header: &["USERNAME", "ROLE"],
        rows,
    }
}

/// The grants of a project, its environments' among them.
pub(super) fn members(grants: &Grants, environments: &[Named]) -> Content {
    let rows = grants
        .grants
        .iter()
        .map(|grant| {
            let on = grant.environment_id.as_ref().map_or_else(
                || "all".to_owned(),
                |id| {
                    environments
                        .iter()
                        .find(|(_, known)| known == id)
                        .map_or_else(|| id.clone(), |(name, _)| name.clone())
                },
            );
            Row {
                cells: vec![
                    (grant.username.clone(), Tone::Plain),
                    (grant_word(grant.role).to_owned(), Tone::Muted),
                    (on, Tone::Plain),
                ],
                item: Item::Grant {
                    username: grant.username.clone(),
                    environment_id: grant.environment_id.clone(),
                },
            }
        })
        .collect();
    Content {
        lines: Vec::new(),
        header: &["USERNAME", "ROLE", "ENVIRONMENT"],
        rows,
    }
}

pub(super) fn tokens(found: &ApiTokens, projects: &[Named]) -> Content {
    let rows = found
        .tokens
        .iter()
        .map(|token| {
            // A project the user no longer has a role in has no name.
            let project = projects
                .iter()
                .find(|(_, id)| *id == token.project_id)
                .map_or_else(|| token.project_id.clone(), |(name, _)| name.clone());
            Row {
                cells: vec![
                    (token.name.clone(), Tone::Plain),
                    (project, Tone::Plain),
                    (access_word(token.access).to_owned(), Tone::Muted),
                    (utc(token.expires_at_unix_ms), Tone::Muted),
                    (when(token.last_used_at_unix_ms), Tone::Muted),
                ],
                item: Item::Token {
                    id: token.id.clone(),
                    name: token.name.clone(),
                },
            }
        })
        .collect();
    Content {
        lines: Vec::new(),
        header: &[
            "NAME",
            "PROJECT",
            "ACCESS",
            "EXPIRES (UTC)",
            "LAST USED (UTC)",
        ],
        rows,
    }
}

pub(super) fn passkeys(found: &Passkeys) -> Content {
    let rows = found
        .passkeys
        .iter()
        .map(|passkey| Row {
            cells: vec![
                (passkey.name.clone(), Tone::Plain),
                (passkey.relying_party.clone(), Tone::Plain),
                (utc(passkey.created_at_unix_ms), Tone::Muted),
                (when(passkey.last_used_at_unix_ms), Tone::Muted),
            ],
            item: Item::Passkey {
                id: passkey.id.clone(),
                name: passkey.name.clone(),
            },
        })
        .collect();
    Content {
        lines: vec![(
            "A passkey is added in the web panel.".to_owned(),
            Tone::Muted,
        )],
        header: &["NAME", "DOMAIN", "ADDED (UTC)", "LAST USED (UTC)"],
        rows,
    }
}

fn at(template: &str, id: &str) -> Result<String, String> {
    path(template, id).map_err(|error| error.to_string())
}

fn username_of(text: &str) -> Result<Username, String> {
    parse(text.trim(), "username").map_err(|failure| failure.message)
}

fn delete(template: &str, id: &str, done: String) -> Result<Action, String> {
    Ok(Action::new(Verb::Delete, at(template, id)?, done))
}

pub(super) fn add_user(
    username: &str,
    password: SecretString,
    role: &str,
) -> Result<Action, String> {
    let username = username_of(username)?;
    let role = match role.trim() {
        "" | "member" => Role::Member,
        "owner" => Role::Owner,
        _ => return Err("the role is member or owner".to_owned()),
    };
    Ok(Action::new(
        Verb::NewUser {
            username: username.to_string(),
            password,
            role,
        },
        USERS_PATH.to_owned(),
        format!("Added {username}."),
    ))
}

pub(super) fn remove_user(id: &str, username: &str) -> Result<(String, Action), String> {
    let action = delete(USER_PATH, id, format!("Removed {username}."))?;
    Ok((format!("Remove the user {username}?"), action))
}

pub(super) fn sign_out_user(id: &str, username: &str) -> Result<(String, Action), String> {
    let action = delete(
        USER_SESSIONS_PATH,
        id,
        format!("Signed {username} out everywhere."),
    )?;
    Ok((format!("Sign {username} out everywhere?"), action))
}

pub(super) fn reset_second_factor(id: &str, username: &str) -> Result<(String, Action), String> {
    let action = delete(
        USER_SECOND_FACTOR_PATH,
        id,
        format!("Removed the second factor of {username}."),
    )?;
    Ok((
        format!("Remove the second factor of {username}? They are signed out everywhere."),
        action,
    ))
}

/// Gives a role on the project, or on one environment of it when
/// `environment` names one.
pub(super) fn add_grant(
    project_id: &str,
    username: &str,
    role: &str,
    environment: &str,
    environments: &[Named],
) -> Result<Action, String> {
    let username = username_of(username)?;
    let role = match role.trim() {
        "viewer" => GrantRole::Viewer,
        "developer" => GrantRole::Developer,
        "admin" => GrantRole::Admin,
        _ => return Err("the role is viewer, developer or admin".to_owned()),
    };
    let path = match environment.trim() {
        "" => at(PROJECT_GRANTS_PATH, project_id)?,
        wanted => {
            let (_, id) = environments
                .iter()
                .find(|(name, _)| name == wanted)
                .ok_or_else(|| "no environment of that name".to_owned())?;
            at(ENVIRONMENT_GRANTS_PATH, id)?
        }
    };
    let body = SetGrantRequest {
        username: username.to_string(),
        role,
    };
    Action::put(
        path,
        &body,
        format!("{username} is now {}.", grant_word(role)),
    )
    .map_err(|error| error.to_string())
}

pub(super) fn remove_grant(
    project_id: &str,
    environment_id: Option<&str>,
    username: &str,
) -> Result<(String, Action), String> {
    // A username holds only letters, digits and hyphens, so it cannot
    // steer the path.
    let username = username_of(username)?;
    let path = match environment_id {
        Some(id) => at(ENVIRONMENT_GRANT_PATH, id)?,
        None => at(PROJECT_GRANT_PATH, project_id)?,
    };
    let action = Action::new(
        Verb::Delete,
        path.replacen("{username}", username.as_str(), 1),
        format!("Removed the role of {username}."),
    );
    Ok((format!("Take the role of {username} back?"), action))
}

pub(super) fn add_token(
    name: &str,
    project: &str,
    access: &str,
    days: &str,
    projects: &[Named],
) -> Result<Action, String> {
    let name: TokenName = parse(name.trim(), "name").map_err(|failure| failure.message)?;
    let (_, project_id) = projects
        .iter()
        .find(|(known, _)| known == project.trim())
        .ok_or_else(|| "no project of that name".to_owned())?;
    let access = match access.trim() {
        "" | "read" => TokenAccess::Read,
        "write" => TokenAccess::Write,
        _ => return Err("the access is read or write".to_owned()),
    };
    let expires_in_days = match days.trim() {
        "" => None,
        text => Some(
            text.parse::<u16>()
                .ok()
                .filter(|days| (1..=MAX_TOKEN_DAYS).contains(days))
                .ok_or_else(|| format!("the days are 1 to {MAX_TOKEN_DAYS}"))?,
        ),
    };
    let body = NewApiTokenRequest {
        name: name.to_string(),
        project_id: project_id.clone(),
        access,
        expires_in_days,
    };
    Ok(Action::new(
        Verb::NewToken(serde_json::to_value(body).map_err(|error| error.to_string())?),
        ACCOUNT_TOKENS_PATH.to_owned(),
        format!("Made the token {name}."),
    ))
}

pub(super) fn remove_token(id: &str, name: &str) -> Result<(String, Action), String> {
    let action = delete(ACCOUNT_TOKEN_PATH, id, format!("Deleted the token {name}."))?;
    Ok((
        format!("Delete the token {name}? It stops working at once."),
        action,
    ))
}

pub(super) fn remove_passkey(id: &str, name: &str) -> Result<(String, Action), String> {
    let action = delete(
        ACCOUNT_PASSKEY_PATH,
        id,
        format!("Removed the passkey {name}."),
    )?;
    Ok((
        format!("Remove the passkey {name}? You are signed out everywhere else."),
        action,
    ))
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use secrecy::SecretString;

    use super::*;

    const ID: &str = "0190b0e0-0000-7000-8000-000000000001";
    const OTHER: &str = "0190b0e0-0000-7000-8000-000000000002";

    fn named(name: &str, id: &str) -> Vec<Named> {
        vec![(name.to_owned(), id.to_owned())]
    }

    #[test]
    fn a_new_user_is_a_member_unless_said_and_keeps_the_password_hidden() {
        let password = || SecretString::from("correct horse battery");
        let action = add_user(" ana ", password(), "").unwrap();
        assert!(matches!(
            action.verb,
            Verb::NewUser {
                role: Role::Member,
                ..
            }
        ));
        assert!(!format!("{action:?}").contains("correct horse"));
        assert!(add_user("ana", password(), "owner").is_ok());
        assert!(add_user("ana", password(), "admin").is_err());
        assert!(add_user("Ana!", password(), "").is_err());
    }

    #[test]
    fn a_role_goes_to_the_project_or_one_environment() {
        let environments = named("production", OTHER);
        let whole = add_grant(ID, "ana", "viewer", "", &environments).unwrap();
        assert!(whole.path.contains(ID), "{}", whole.path);
        let one = add_grant(ID, "ana", "admin", "production", &environments).unwrap();
        assert!(one.path.contains(OTHER), "{}", one.path);
        assert!(add_grant(ID, "ana", "viewer", "staging", &environments).is_err());
        assert!(add_grant(ID, "ana", "owner", "", &environments).is_err());
        let (_, taken) = remove_grant(ID, Some(OTHER), "ana").unwrap();
        assert!(taken.path.ends_with("/grants/ana"), "{}", taken.path);
        assert!(remove_grant(ID, None, "../x").is_err());
    }

    #[test]
    fn a_token_is_checked_before_it_is_asked_for() {
        let projects = named("shop", ID);
        assert!(add_token("ci", "shop", "", "", &projects).is_ok());
        assert!(add_token("ci", "shop", "write", "1", &projects).is_ok());
        assert!(add_token("ci", "shop", "write", "365", &projects).is_ok());
        for days in ["0", "366", "soon", "-1"] {
            assert!(
                add_token("ci", "shop", "", days, &projects).is_err(),
                "{days}"
            );
        }
        assert!(add_token("ci", "other", "", "", &projects).is_err());
        assert!(add_token("ci", "shop", "admin", "", &projects).is_err());
    }
}
