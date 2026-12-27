//! The domains, env vars and connections of an app, and the panel: what
//! they show and the changes their forms ask for. Every name and host is
//! parsed here as rakitrad parses it.

use rakitra_api::{
    APP_CONNECTIONS_PATH, APP_DOMAINS_PATH, APP_ENV_VAR_PATH, APP_STRICT_PATH, AppNetworkInfo,
    DOMAIN_PATH, DOMAIN_RENEW_PATH, DomainInfo, EnvVarInfo, NewConnectionRequest, NewDomainRequest,
    PANEL_CONFIRM_PATH, PANEL_DOMAIN_PATH, PANEL_MODE_PATH, PanelDomainRequest, PanelMode,
    PanelModeRequest, PanelStatus, StrictRequest,
};
use rakitra_core::{ConnectionAddress, ConnectionName, DomainHost, EnvVarName, Hostname};
use secrecy::{ExposeSecret, SecretString};

use super::act::{Action, Verb};
use super::screen::{AppRef, Content, Item, Row, Tone};
use crate::call::{parse, path};
use crate::domains::certificate_cell;
use crate::table::utc;

/// The most bytes of an env var, as for `rakitra env set`.
const MAX_ENV_VALUE: usize = 8 * 1024;

pub(super) fn domains(domains: &[DomainInfo]) -> Content {
    let rows = domains
        .iter()
        .map(|domain| Row {
            cells: vec![
                (domain.host.clone(), Tone::Plain),
                (
                    domain.redirect_to.clone().unwrap_or_else(|| "-".to_owned()),
                    Tone::Muted,
                ),
                (certificate_cell(&domain.certificate), Tone::Plain),
            ],
            item: Item::Domain {
                id: domain.id.clone(),
                host: domain.host.clone(),
            },
        })
        .collect();
    Content {
        lines: Vec::new(),
        header: &["HOST", "REDIRECTS TO", "CERTIFICATE"],
        rows,
    }
}

pub(super) fn vars(vars: &[EnvVarInfo]) -> Content {
    let rows = vars
        .iter()
        .map(|var| Row {
            cells: vec![
                (var.name.clone(), Tone::Plain),
                (utc(var.updated_at_unix_ms), Tone::Muted),
            ],
            item: Item::Var(var.name.clone()),
        })
        .collect();
    Content {
        lines: vec![(
            "A change takes effect at the next deployment.".to_owned(),
            Tone::Muted,
        )],
        header: &["NAME", "UPDATED"],
        rows,
    }
}

pub(super) fn connections(network: &AppNetworkInfo) -> Content {
    let strict = if network.strict {
        (
            "Strict: on. It reaches only the internet, DNS and these.".to_owned(),
            Tone::Good,
        )
    } else {
        ("Strict: off.".to_owned(), Tone::Muted)
    };
    let rows = network
        .connections
        .iter()
        .map(|connection| {
            let target = connection
                .app_name
                .clone()
                .or_else(|| connection.address.clone())
                .unwrap_or_else(|| "(gone)".to_owned());
            Row {
                cells: vec![
                    (connection.name.clone(), Tone::Plain),
                    (connection.port.to_string(), Tone::Muted),
                    (target, Tone::Plain),
                ],
                item: Item::Connection(connection.name.clone()),
            }
        })
        .collect();
    Content {
        lines: vec![strict],
        header: &["NAME", "PORT", "REACHES"],
        rows,
    }
}

const fn mode_word(mode: PanelMode) -> &'static str {
    match mode {
        PanelMode::Public => "public",
        PanelMode::Private => "private",
    }
}

pub(super) fn panel(status: &PanelStatus) -> Content {
    let tone = match status.mode {
        PanelMode::Public => Tone::Warn,
        PanelMode::Private => Tone::Good,
    };
    let mut lines = vec![
        (format!("Mode: {}", mode_word(status.mode)), tone),
        (
            format!("Domain: {}", status.domain.as_deref().unwrap_or("not set")),
            Tone::Plain,
        ),
    ];
    if let Some(pending) = &status.pending {
        lines.push((
            format!(
                "A switch waits: it goes back to {} at {} unless confirmed (c).",
                mode_word(pending.back_to),
                utc(pending.deadline_unix_ms)
            ),
            Tone::Warn,
        ));
    }
    Content {
        lines,
        ..Content::default()
    }
}

/// The path with `{name}` replaced. The name was parsed, so it holds
/// nothing to escape.
fn named(template: &str, app: &AppRef, name: &str) -> Result<String, String> {
    Ok(path(template, &app.id)
        .map_err(|error| error.to_string())?
        .replacen("{name}", name, 1))
}

fn at(template: &str, id: &str) -> Result<String, String> {
    path(template, id).map_err(|error| error.to_string())
}

fn value_of<T: std::str::FromStr>(text: &str, what: &str) -> Result<T, String>
where
    T::Err: std::fmt::Display,
{
    parse(text.trim(), what).map_err(|failure| failure.message)
}

fn encoded(action: Result<Action, serde_json::Error>) -> Result<Action, String> {
    action.map_err(|error| error.to_string())
}

pub(super) fn add_domain(app: &AppRef, host: &str, redirect: &str) -> Result<Action, String> {
    let host: DomainHost = value_of(host, "host")?;
    let redirect_to = match redirect.trim() {
        "" => None,
        target => Some(value_of::<Hostname>(target, "redirect")?.to_string()),
    };
    let body = NewDomainRequest {
        host: host.to_string(),
        redirect_to,
    };
    encoded(Action::post(
        at(APP_DOMAINS_PATH, &app.id)?,
        &body,
        format!("Added {host}."),
    ))
}

/// The question and the change that removes the domain `id`.
pub(super) fn remove_domain(id: &str, host: &str) -> Result<(String, Action), String> {
    let action = Action::new(
        Verb::Delete,
        at(DOMAIN_PATH, id)?,
        format!("Removed {host}."),
    );
    Ok((format!("Remove the domain {host}?"), action))
}

pub(super) fn renew_domain(id: &str, host: &str) -> Result<Action, String> {
    Ok(Action::new(
        Verb::PostEmpty,
        at(DOMAIN_RENEW_PATH, id)?,
        format!("Asked for a new certificate for {host}."),
    ))
}

pub(super) fn set_var(app: &AppRef, name: &str, value: &SecretString) -> Result<Action, String> {
    let name: EnvVarName = value_of(name, "name")?;
    let text = value.expose_secret();
    if text.len() > MAX_ENV_VALUE {
        return Err(format!("the value is longer than {MAX_ENV_VALUE} bytes"));
    }
    if text.contains('\0') {
        return Err("the value may not contain NUL".to_owned());
    }
    Ok(Action::new(
        Verb::PutValue(value.clone()),
        named(APP_ENV_VAR_PATH, app, name.as_str())?,
        format!("Set {name}."),
    ))
}

pub(super) fn remove_var(app: &AppRef, name: &str) -> Result<(String, Action), String> {
    let parsed: EnvVarName = value_of(name, "name")?;
    let action = Action::new(
        Verb::Delete,
        named(APP_ENV_VAR_PATH, app, parsed.as_str())?,
        format!("Removed {parsed}."),
    );
    Ok((format!("Remove the env var {parsed}?"), action))
}

pub(super) fn reveal_var(app: &AppRef, name: &str) -> Result<Action, String> {
    let parsed: EnvVarName = value_of(name, "name")?;
    Ok(Action::new(
        Verb::Reveal(parsed.to_string()),
        named(APP_ENV_VAR_PATH, app, parsed.as_str())?,
        String::new(),
    ))
}

/// A connection to `target`: the name of an app of `apps` (name and id),
/// or an `ip:port`.
pub(super) fn add_connection(
    app: &AppRef,
    name: &str,
    target: &str,
    apps: &[(String, String)],
) -> Result<Action, String> {
    let name: ConnectionName = value_of(name, "name")?;
    let target = target.trim();
    let mut body = NewConnectionRequest {
        name: name.to_string(),
        ..NewConnectionRequest::default()
    };
    if let Some((_, id)) = apps.iter().find(|(known, _)| known == target) {
        body.app_id = Some(id.clone());
    } else if target.contains(':') {
        body.address = Some(value_of::<ConnectionAddress>(target, "address")?.to_string());
    } else {
        return Err("no app of that name; give one, or an ip:port".to_owned());
    }
    encoded(Action::post(
        at(APP_CONNECTIONS_PATH, &app.id)?,
        &body,
        format!("Added {name}. Redeploy the app so it gets the address."),
    ))
}

pub(super) fn remove_connection(app: &AppRef, name: &str) -> Result<(String, Action), String> {
    let parsed: ConnectionName = value_of(name, "name")?;
    let one = format!("{APP_CONNECTIONS_PATH}/{}", parsed.as_str());
    let action = Action::new(
        Verb::Delete,
        at(&one, &app.id)?,
        format!("Removed {parsed}."),
    );
    Ok((format!("Remove the connection {parsed}?"), action))
}

pub(super) fn set_strict(app: &AppRef, strict: bool) -> Result<(String, Action), String> {
    let word = if strict { "on" } else { "off" };
    let action = encoded(Action::put(
        at(APP_STRICT_PATH, &app.id)?,
        &StrictRequest { strict },
        format!("Strict is {word}."),
    ))?;
    let question = if strict {
        "Turn strict on? The app then reaches only the internet, DNS and its connections."
    } else {
        "Turn strict off? The app then reaches the server's other services too."
    };
    Ok((question.to_owned(), action))
}

pub(super) fn switch_panel(status: &PanelStatus) -> Result<(String, Action), String> {
    let (mode, question) = match status.mode {
        PanelMode::Private => (
            PanelMode::Public,
            "Serve the panel to the internet at its domain? It is undone in 5 minutes unless confirmed through that domain.",
        ),
        PanelMode::Public => (
            PanelMode::Private,
            "Close the panel's public address? It is undone in 5 minutes unless confirmed from the server.",
        ),
    };
    let action = encoded(Action::put(
        PANEL_MODE_PATH.to_owned(),
        &PanelModeRequest { mode },
        format!("The panel is {}. Confirm it in time.", mode_word(mode)),
    ))?;
    Ok((question.to_owned(), action))
}

pub(super) fn confirm_panel() -> Action {
    Action::new(
        Verb::PostEmpty,
        PANEL_CONFIRM_PATH.to_owned(),
        "The switch is confirmed.".to_owned(),
    )
}

pub(super) fn panel_domain(host: &str) -> Result<Action, String> {
    let host: Hostname = value_of(host, "host")?;
    let body = PanelDomainRequest {
        host: host.to_string(),
    };
    encoded(Action::put(
        PANEL_DOMAIN_PATH.to_owned(),
        &body,
        format!("The panel's domain is {host}."),
    ))
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    const ID: &str = "0190b0e0-0000-7000-8000-000000000001";

    fn app() -> AppRef {
        AppRef {
            id: ID.to_owned(),
            name: "web".to_owned(),
            runtime: "native".to_owned(),
        }
    }

    fn body(action: &Action) -> &serde_json::Value {
        match &action.verb {
            Verb::Post(body) | Verb::Put(body) => body,
            other => panic!("no body: {other:?}"),
        }
    }

    #[test]
    fn a_domain_takes_an_optional_redirect() {
        let action = add_domain(&app(), " shop.example.com ", "").unwrap();
        assert_eq!(body(&action)["host"], "shop.example.com");
        assert!(
            body(&action)
                .get("redirect_to")
                .is_none_or(serde_json::Value::is_null)
        );
        let action = add_domain(&app(), "old.example.com", "shop.example.com").unwrap();
        assert_eq!(body(&action)["redirect_to"], "shop.example.com");
        assert!(add_domain(&app(), "bad host", "").is_err());
        assert!(add_domain(&app(), "a.example.com", "http://x").is_err());
    }

    #[test]
    fn an_env_var_is_checked_before_it_is_sent() {
        let value = |text: &str| SecretString::from(text);
        let action = set_var(&app(), "TOKEN", &value("s3cret")).unwrap();
        assert!(action.path.ends_with("/env/TOKEN"), "{}", action.path);
        assert!(!format!("{action:?}").contains("s3cret"));
        assert!(set_var(&app(), "bad name", &value("v")).is_err());
        assert!(set_var(&app(), "A", &value("a\0b")).is_err());
        assert!(set_var(&app(), "A", &value(&"x".repeat(MAX_ENV_VALUE))).is_ok());
        assert!(set_var(&app(), "A", &value(&"x".repeat(MAX_ENV_VALUE + 1))).is_err());
        assert!(remove_var(&app(), "../x").is_err());
    }

    #[test]
    fn a_connection_reaches_an_app_by_name_or_an_address() {
        let apps = [("db".to_owned(), "id-of-db".to_owned())];
        let action = add_connection(&app(), "db", "db", &apps).unwrap();
        assert_eq!(body(&action)["app_id"], "id-of-db");
        let action = add_connection(&app(), "cache", "127.0.0.1:6379", &apps).unwrap();
        assert_eq!(body(&action)["address"], "127.0.0.1:6379");
        assert!(add_connection(&app(), "x", "nothing", &apps).is_err());
        assert!(add_connection(&app(), "x", "8.8.8.8:53", &apps).is_err());
        assert!(add_connection(&app(), "Bad Name", "db", &apps).is_err());
    }

    #[test]
    fn the_panel_switches_to_the_other_mode_after_a_question() {
        let status = |mode| PanelStatus {
            mode,
            domain: None,
            pending: None,
        };
        let (question, action) = switch_panel(&status(PanelMode::Private)).unwrap();
        assert!(question.contains("internet"));
        assert_eq!(body(&action)["mode"], "public");
        let (_, action) = switch_panel(&status(PanelMode::Public)).unwrap();
        assert_eq!(body(&action)["mode"], "private");
        assert!(
            panel(&status(PanelMode::Private)).lines[1]
                .0
                .ends_with("not set")
        );
    }
}
