//! Servers, projects, environments, apps and domains as stored, and how a
//! row turns back into them.
//!
//! A row only fails to decode when the file was changed outside Rakitra:
//! the CHECKs of migration 0002 hold every column to the rules the
//! `rakitra_core` types parse with. Such a row is reported as
//! [`DbError::Corrupt`], never passed on.

use std::collections::BTreeSet;
use std::str::FromStr;

use rakitra_core::{
    AppId, AppName, AppRuntime, Capability, Container, ContainerOptions, ContainerPort, CpuQuota,
    DomainHost, DomainId, EnvironmentId, EnvironmentName, Hostname, MemorySize, ProjectId,
    ProjectName, ServerId, ServerName, WildcardHost,
};

use crate::DbError;
use crate::model::MAX_AUDIT_TEXT_LEN;

/// What a server does in the installation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ServerRole {
    /// The server that runs the control plane. There is at most one.
    Main,
    /// A server that only runs apps.
    Worker,
}

impl ServerRole {
    /// The role as stored: `main` or `worker`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Main => "main",
            Self::Worker => "worker",
        }
    }
}

/// A server apps can run on.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Server {
    /// Its id.
    pub id: ServerId,
    /// Its name, unique in the installation.
    pub name: ServerName,
    /// What it does.
    pub role: ServerRole,
    /// When it was added, in Unix milliseconds.
    pub created_at_unix_ms: i64,
}

/// A project: a group of environments.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Project {
    /// Its id.
    pub id: ProjectId,
    /// Its name, unique in the installation.
    pub name: ProjectName,
    /// When it was created, in Unix milliseconds.
    pub created_at_unix_ms: i64,
}

/// An environment of a project, such as `production`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Environment {
    /// Its id.
    pub id: EnvironmentId,
    /// The project it belongs to.
    pub project_id: ProjectId,
    /// Its name, unique in its project.
    pub name: EnvironmentName,
    /// When it was created, in Unix milliseconds.
    pub created_at_unix_ms: i64,
}

/// An app to create: where it lives, where it runs, and its own limits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewApp {
    /// The environment it belongs to.
    pub environment_id: EnvironmentId,
    /// The server it runs on.
    pub server_id: ServerId,
    /// Its name, unique in the installation.
    pub name: AppName,
    /// Its memory limit; `None` for no limit of its own.
    pub memory: Option<MemorySize>,
    /// Its CPU limit; `None` for no limit of its own.
    pub cpu: Option<CpuQuota>,
    /// How it runs; it never changes.
    pub runtime: AppRuntime,
}

/// An app.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct App {
    /// Its id.
    pub id: AppId,
    /// The environment it belongs to.
    pub environment_id: EnvironmentId,
    /// The server it runs on.
    pub server_id: ServerId,
    /// Its name, unique in the installation: it names the app's Linux user.
    pub name: AppName,
    /// Its memory limit; `None` for no limit of its own.
    pub memory: Option<MemorySize>,
    /// Its CPU limit; `None` for no limit of its own.
    pub cpu: Option<CpuQuota>,
    /// How it runs, as chosen when it was created.
    pub runtime: AppRuntime,
    /// When it was created, in Unix milliseconds.
    pub created_at_unix_ms: i64,
}

/// An app with the names of the project and environment it lives in.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct AppListing {
    /// The app.
    pub app: App,
    /// Its project's id.
    pub project_id: ProjectId,
    /// Its project's name.
    pub project_name: ProjectName,
    /// Its environment's name; the id is the app's `environment_id`.
    pub environment_name: EnvironmentName,
}

/// A domain an app answers for.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Domain {
    /// Its id.
    pub id: DomainId,
    /// The app it belongs to; `None` for the panel's own domain.
    pub app_id: Option<AppId>,
    /// The hostname or wildcard, unique in the installation.
    pub host: DomainHost,
    /// The domain of the same app its visitors are sent to, when it only
    /// redirects. That one does not redirect itself.
    pub redirect_to: Option<Hostname>,
    /// When it was added, in Unix milliseconds.
    pub created_at_unix_ms: i64,
}

/// The columns of `SELECT id, name, role, created_at FROM servers`.
pub(crate) type ServerRow = (String, String, String, i64);

/// The columns of `SELECT id, name, created_at FROM projects`.
pub(crate) type ProjectRow = (String, String, i64);

/// The columns of `SELECT id, project_id, name, created_at FROM
/// environments`.
pub(crate) type EnvironmentRow = (String, String, String, i64);

/// The columns of `SELECT id, environment_id, server_id, name,
/// memory_bytes, cpu_percent, created_at, runtime, image, container_port,
/// writable_root, capabilities, compose FROM apps`.
pub(crate) type AppRow = (
    String,
    String,
    String,
    String,
    Option<i64>,
    Option<i64>,
    i64,
    String,
    Option<String>,
    Option<i64>,
    bool,
    String,
    bool,
);

/// The columns of an [`AppRow`] followed by the project's id and name and
/// the environment's name.
pub(crate) type AppListingRow = (
    String,
    String,
    String,
    String,
    Option<i64>,
    Option<i64>,
    i64,
    String,
    Option<String>,
    Option<i64>,
    bool,
    String,
    bool,
    String,
    String,
    String,
);

/// A domain's id, app, host, whether it is a wildcard, the host it
/// redirects to, and when it was added.
pub(crate) type DomainRow = (String, Option<String>, String, i64, Option<String>, i64);

/// Parses a stored text, reporting one that does not parse as
/// [`DbError::Corrupt`].
pub(crate) fn parse<T: FromStr>(text: &str, what: &'static str) -> Result<T, DbError> {
    text.parse().map_err(|_| DbError::Corrupt { what })
}

/// Decodes a stored server.
pub(crate) fn server((id, name, role, created): ServerRow) -> Result<Server, DbError> {
    let role = match role.as_str() {
        "main" => ServerRole::Main,
        "worker" => ServerRole::Worker,
        _ => {
            return Err(DbError::Corrupt {
                what: "server role",
            });
        }
    };
    Ok(Server {
        id: parse(&id, "server id")?,
        name: parse(&name, "server name")?,
        role,
        created_at_unix_ms: created,
    })
}

/// Decodes a stored project.
pub(crate) fn project((id, name, created): ProjectRow) -> Result<Project, DbError> {
    Ok(Project {
        id: parse(&id, "project id")?,
        name: parse(&name, "project name")?,
        created_at_unix_ms: created,
    })
}

/// Decodes a stored environment.
pub(crate) fn environment(
    (id, project_id, name, created): EnvironmentRow,
) -> Result<Environment, DbError> {
    Ok(Environment {
        id: parse(&id, "environment id")?,
        project_id: parse(&project_id, "environment project id")?,
        name: parse(&name, "environment name")?,
        created_at_unix_ms: created,
    })
}

/// Decodes a stored app.
pub(crate) fn app(
    (
        id,
        environment_id,
        server_id,
        name,
        memory,
        cpu,
        created,
        runtime,
        image,
        container_port,
        writable_root,
        capabilities,
        compose,
    ): AppRow,
) -> Result<App, DbError> {
    let memory = memory
        .map(|bytes| {
            u64::try_from(bytes)
                .ok()
                .and_then(|bytes| MemorySize::try_from(bytes).ok())
                .ok_or(DbError::Corrupt { what: "app memory" })
        })
        .transpose()?;
    let cpu = cpu
        .map(|percent| {
            u16::try_from(percent)
                .ok()
                .and_then(|percent| CpuQuota::try_from(percent).ok())
                .ok_or(DbError::Corrupt { what: "app cpu" })
        })
        .transpose()?;
    Ok(App {
        id: parse(&id, "app id")?,
        environment_id: parse(&environment_id, "app environment id")?,
        server_id: parse(&server_id, "app server id")?,
        name: parse(&name, "app name")?,
        memory,
        cpu,
        runtime: app_runtime(
            &runtime,
            image,
            container_port,
            writable_root,
            &capabilities,
            compose,
        )?,
        created_at_unix_ms: created,
    })
}

/// Decodes how a stored app runs.
fn app_runtime(
    runtime: &str,
    image: Option<String>,
    port: Option<i64>,
    writable_root: bool,
    capabilities: &str,
    compose: bool,
) -> Result<AppRuntime, DbError> {
    let corrupt = || DbError::Corrupt {
        what: "app runtime",
    };
    if runtime == "native" {
        return match (image, port, writable_root, capabilities, compose) {
            (None, None, false, "", false) => Ok(AppRuntime::Native),
            _ => Err(corrupt()),
        };
    }
    let Some(port) = port else {
        return Err(corrupt());
    };
    if compose && image.is_some() {
        return Err(corrupt());
    }
    Ok(AppRuntime::Container(Container {
        compose,
        engine: parse(runtime, "app runtime")?,
        image: image
            .as_deref()
            .map(|image| parse(image, "app image"))
            .transpose()?,
        port: u16::try_from(port)
            .ok()
            .and_then(|port| ContainerPort::try_from(port).ok())
            .ok_or(DbError::Corrupt {
                what: "app container port",
            })?,
        options: ContainerOptions {
            writable_root,
            capabilities: capability_set(capabilities)?,
        },
    }))
}

/// The capabilities as they are stored: their names separated by commas,
/// each once and in order.
fn capability_set(stored: &str) -> Result<BTreeSet<Capability>, DbError> {
    let corrupt = || DbError::Corrupt {
        what: "app capabilities",
    };
    if stored.is_empty() {
        return Ok(BTreeSet::new());
    }
    let set = stored
        .split(',')
        .map(str::parse)
        .collect::<Result<BTreeSet<Capability>, _>>()
        .map_err(|_| corrupt())?;
    if capability_list(&set) == stored {
        Ok(set)
    } else {
        Err(corrupt())
    }
}

/// [`capability_set`] the other way.
pub(crate) fn capability_list(set: &BTreeSet<Capability>) -> String {
    let names: Vec<&str> = set.iter().map(|capability| capability.as_str()).collect();
    names.join(",")
}

/// Decodes an app and the names of where it lives.
pub(crate) fn app_listing(
    (
        id,
        environment_id,
        server_id,
        name,
        memory,
        cpu,
        created,
        runtime,
        image,
        container_port,
        writable_root,
        capabilities,
        compose,
        project_id,
        project_name,
        environment_name,
    ): AppListingRow,
) -> Result<AppListing, DbError> {
    Ok(AppListing {
        app: app((
            id,
            environment_id,
            server_id,
            name,
            memory,
            cpu,
            created,
            runtime,
            image,
            container_port,
            writable_root,
            capabilities,
            compose,
        ))?,
        project_id: parse(&project_id, "project id")?,
        project_name: parse(&project_name, "project name")?,
        environment_name: parse(&environment_name, "environment name")?,
    })
}

/// Decodes the hostname of a stored domain.
fn hostname(host: &str) -> Result<Hostname, DbError> {
    let corrupt = || DbError::Corrupt {
        what: "domain host",
    };
    let hostname: Hostname = host.parse().map_err(|_| corrupt())?;
    // Parsing folds case and drops a trailing dot; what is stored must
    // already be the canonical form, or two rows could name one host.
    if hostname.as_str() == host {
        Ok(hostname)
    } else {
        Err(corrupt())
    }
}

/// Decodes a stored domain host: the hostname and whether it is a wildcard.
pub(crate) fn domain_host(host: &str, wildcard: i64) -> Result<DomainHost, DbError> {
    let corrupt = || DbError::Corrupt {
        what: "domain host",
    };
    let hostname = hostname(host)?;
    match wildcard {
        0 => Ok(DomainHost::Exact(hostname)),
        1 => WildcardHost::try_from(hostname)
            .map(DomainHost::Wildcard)
            .map_err(|_| corrupt()),
        _ => Err(corrupt()),
    }
}

/// Decodes a stored domain.
pub(crate) fn domain(
    (id, app_id, host, wildcard, target, created): DomainRow,
) -> Result<Domain, DbError> {
    Ok(Domain {
        id: parse(&id, "domain id")?,
        app_id: app_id
            .as_deref()
            .map(|id| parse(id, "domain app id"))
            .transpose()?,
        host: domain_host(&host, wildcard)?,
        redirect_to: target.as_deref().map(hostname).transpose()?,
        created_at_unix_ms: created,
    })
}

/// The audit target of a domain: `host (app)`. A host too long to fit
/// beside the app name in [`MAX_AUDIT_TEXT_LEN`] bytes loses its leftmost
/// characters to `…`; the app and the end of the host, which names the
/// zone it belongs to, always stay.
pub(crate) fn domain_target(host: &DomainHost, app: &impl std::fmt::Display) -> String {
    let host = host.to_string();
    let app = format!(" ({app})");
    let room = MAX_AUDIT_TEXT_LEN.saturating_sub(app.len());
    if host.len() <= room {
        return format!("{host}{app}");
    }
    // Hosts are ASCII, so every byte offset is a character boundary.
    let keep = room.saturating_sub('…'.len_utf8());
    let tail = host
        .get(host.len().saturating_sub(keep)..)
        .unwrap_or_default();
    format!("…{tail}{app}")
}

/// The text of an audit target for a named row: `name (id)`.
pub(crate) fn target(name: &str, id: &impl std::fmt::Display) -> String {
    format!("{name} ({id})")
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn roles_are_stored_as_lowercase_words() {
        assert_eq!(ServerRole::Main.as_str(), "main");
        assert_eq!(ServerRole::Worker.as_str(), "worker");
    }

    #[test]
    fn domain_targets_name_the_app_and_fit_the_audit_limit() {
        let web: AppName = "web".parse().unwrap();
        let host: DomainHost = "*.example.com".parse().unwrap();
        assert_eq!(domain_target(&host, &web), "*.example.com (web)");

        let longest: AppName = "a".repeat(AppName::MAX_LEN).parse().unwrap();
        let suffix = format!(" ({longest})");
        // The longest host that still fits whole, and one character more.
        let labels = format!("{}.{}.{}", "a".repeat(63), "b".repeat(63), "c".repeat(63));
        let fits: DomainHost = format!("{labels}.{}", "d".repeat(32)).parse().unwrap();
        assert_eq!(fits.to_string().len(), 224);
        assert_eq!(domain_target(&fits, &longest), format!("{fits}{suffix}"));
        let over: DomainHost = format!("{labels}.{}", "d".repeat(33)).parse().unwrap();
        let target = domain_target(&over, &longest);
        assert_eq!(target.len(), MAX_AUDIT_TEXT_LEN);
        assert!(target.starts_with('…'));
        assert!(target.ends_with(&format!(".{}{suffix}", "d".repeat(33))));

        let widest: DomainHost = format!("*.{labels}.{}", "d".repeat(59)).parse().unwrap();
        let target = domain_target(&widest, &longest);
        assert_eq!(target.len(), MAX_AUDIT_TEXT_LEN);
        assert_eq!(
            target,
            format!("…{}{suffix}", widest.to_string().get(32..).unwrap())
        );
    }

    #[test]
    fn targets_name_the_row_and_its_id() {
        let id: ProjectId = "0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e01".parse().unwrap();
        assert_eq!(
            target("web", &id),
            "web (0190f3c4-7a1b-7c2d-8e3f-4a5b6c7d8e01)"
        );
    }
}
