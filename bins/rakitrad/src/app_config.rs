//! An app's domains and env vars (step 2.5e), and its Git source (step
//! 3.5c) with a private repository's token (step 3.5d) and its webhook
//! (step 3.6b): what the API reads, adds, sets and removes of them.
//!
//! Every operation takes the permit for itself, so its audit actor comes
//! from it. Revealing an env var's value needs sudo mode, which the
//! database checks again when it writes the `env.reveal` audit event in
//! the same transaction that reads the value. Input arrives as text and
//! is parsed here, once, into the `rakitra_core` types.

use std::sync::Arc;

use rakitra_auth::WebhookSecret;
use rakitra_core::{
    AppId, DomainHost, DomainId, EnvVarName, GitBranch, GitToken, GitUrl, GitUsername, Hostname,
};
use rakitra_crypto::{Keyring, MAX_ENV_VALUE_LEN};
use rakitra_db::{Database, DbError, Domain, DomainCertificate, EnvVar, GitSource};
use secrecy::{ExposeSecret, SecretString};

use crate::access::{Authorized, ops};

/// Why an operation on domains or env vars did not go through.
#[derive(Debug)]
#[non_exhaustive]
pub enum ConfigError {
    /// The domain is neither a hostname nor a wildcard.
    DomainInvalid,
    /// The app cannot redirect to the hostname given.
    RedirectInvalid,
    /// The env var name breaks the rules for env var names.
    EnvNameInvalid,
    /// The env var value is not one rakitrad can store.
    EnvValueInvalid,
    /// The Git source's URL or branch breaks the rules for them.
    GitSourceInvalid,
    /// The Git token or its username breaks the rules for them.
    GitTokenInvalid,
    /// What the request names does not exist.
    NotFound,
    /// A Git source for an app that runs in a container.
    ContainerApp,
    /// A token for an app with no Git source.
    NoGitSource,
    /// A token given for a Git source that now points to another server.
    GitSourceChanged,
    /// Another app has the domain.
    DomainTaken,
    /// The server holds as many domains as it may.
    TooManyDomains,
    /// Another domain redirects to the one to remove.
    DomainRedirectTarget,
    /// The domain's certificate is not due for renewal yet.
    CertificateNotDue,
    /// The server cannot order a certificate for the domain.
    CertificateNotOrderable,
    /// The app has as many env vars as it may.
    TooManyEnvVars,
    /// The app's env vars would take more than 1 MiB.
    EnvTooLarge,
    /// The panel is public, where its domain stays as it is.
    PanelIsPublic,
    /// Sudo mode ended before the change was written.
    SudoEnded,
    /// The database or the keys failed.
    Internal(anyhow::Error),
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::DomainInvalid => "the domain is neither a hostname nor a wildcard",
            Self::RedirectInvalid => "the app cannot redirect to that hostname",
            Self::EnvNameInvalid => "the env var name breaks the rules",
            Self::EnvValueInvalid => "the env var value cannot be stored",
            Self::GitSourceInvalid => "the Git source's URL or branch breaks the rules",
            Self::GitTokenInvalid => "the Git token or its username breaks the rules",
            Self::NotFound => "there is no such thing",
            Self::ContainerApp => "a container app with an image takes no Git source",
            Self::NoGitSource => "the app has no Git source",
            Self::GitSourceChanged => "the Git source now points to another server",
            Self::DomainTaken => "another app has the domain",
            Self::TooManyDomains => "the server holds as many domains as it may",
            Self::DomainRedirectTarget => "another domain redirects to this one",
            Self::CertificateNotDue => "the certificate is not due for renewal yet",
            Self::CertificateNotOrderable => "no certificate can be ordered for the domain",
            Self::TooManyEnvVars => "the app has as many env vars as it may",
            Self::EnvTooLarge => "the app's env vars would take more than 1 MiB",
            Self::PanelIsPublic => "the panel is public, so its domain cannot change",
            Self::SudoEnded => "sudo mode ended before the change was written",
            Self::Internal(_) => "the database or the keys failed",
        })
    }
}

impl std::error::Error for ConfigError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Internal(error) => Some(error.as_ref()),
            _ => None,
        }
    }
}

impl From<DbError> for ConfigError {
    fn from(error: DbError) -> Self {
        match error {
            DbError::NotFound { .. } => Self::NotFound,
            DbError::Duplicate { .. } => Self::DomainTaken,
            DbError::Full { .. } => Self::TooManyEnvVars,
            DbError::TooLarge { .. } => Self::EnvTooLarge,
            DbError::SudoEnded => Self::SudoEnded,
            DbError::InUse {
                what: "panel domain",
                ..
            } => Self::PanelIsPublic,
            DbError::GitOriginChanged => Self::GitSourceChanged,
            DbError::ContainerApp => Self::ContainerApp,
            other => Self::Internal(other.into()),
        }
    }
}

/// `found`, or [`ConfigError::NotFound`] when there is none.
fn found<T>(found: Option<T>) -> Result<T, ConfigError> {
    found.ok_or(ConfigError::NotFound)
}

/// `text` as the name of an env var that may exist: one that breaks the
/// rules names none.
fn existing(text: &str) -> Result<EnvVarName, ConfigError> {
    text.parse().map_err(|_| ConfigError::NotFound)
}

/// The domain `id` of an app. The panel's own domain has none, so it is
/// not found here: `rakitra panel domain` is its only way in.
async fn app_domain(database: &Database, id: DomainId) -> Result<Domain, ConfigError> {
    found(
        database
            .domain(id)
            .await?
            .filter(|domain| domain.app_id.is_some()),
    )
}

/// Every domain of the app `app`.
///
/// # Errors
///
/// [`ConfigError::NotFound`] for an unknown app, and
/// [`ConfigError::Internal`] when the database fails.
pub async fn domains(
    database: &Database,
    _permit: Authorized<'_, ops::Read>,
    app: AppId,
) -> Result<Vec<(Domain, Option<DomainCertificate>)>, ConfigError> {
    let domains = database.domains(app).await?;
    let mut certificates = database.app_certificates(app).await?;
    Ok(domains
        .into_iter()
        .map(|domain| {
            let at = certificates
                .iter()
                .position(|shown| shown.domain_id == domain.id);
            let certificate = at.map(|at| certificates.swap_remove(at));
            (domain, certificate)
        })
        .collect())
}

/// The domain `id`.
///
/// # Errors
///
/// [`ConfigError::NotFound`] when there is none, and
/// [`ConfigError::Internal`] when the database fails.
pub async fn domain(
    database: &Database,
    _permit: Authorized<'_, ops::Read>,
    id: DomainId,
) -> Result<(Domain, Option<DomainCertificate>), ConfigError> {
    let domain = app_domain(database, id).await?;
    let certificate = database.domain_certificate(id).await?;
    Ok((domain, certificate))
}

/// Checks that a certificate may be ordered for the domain `id` now, and
/// gives the domain with its certificate.
///
/// A domain may be ordered when the server orders certificates, the domain
/// is not a wildcard, and it has no certificate or one in its last
/// `renew_before_ms`.
///
/// # Errors
///
/// [`ConfigError::NotFound`], [`ConfigError::CertificateNotOrderable`],
/// [`ConfigError::CertificateNotDue`], and [`ConfigError::Internal`] when
/// the database fails.
pub async fn renewable(
    database: &Database,
    _permit: &Authorized<'_, ops::Change>,
    id: DomainId,
    ordering: bool,
    now_unix_ms: i64,
    renew_before_ms: i64,
) -> Result<(Domain, Option<DomainCertificate>), ConfigError> {
    let domain = app_domain(database, id).await?;
    let certificate = database.domain_certificate(id).await?;
    if !ordering || domain.host.is_wildcard() {
        return Err(ConfigError::CertificateNotOrderable);
    }
    let ends = certificate
        .as_ref()
        .and_then(|shown| shown.not_after_unix_ms);
    if ends.is_some_and(|end| end > now_unix_ms.saturating_add(renew_before_ms)) {
        return Err(ConfigError::CertificateNotDue);
    }
    Ok((domain, certificate))
}

/// Ends the wait after the last failed order of `domain`, so the next
/// round orders for it, and audits it. The failures stay counted, so the
/// next failure waits as long as it would have anyway.
///
/// # Errors
///
/// [`ConfigError::Internal`] when the database fails.
pub async fn end_the_wait(
    database: &Database,
    permit: Authorized<'_, ops::Change>,
    domain: DomainId,
    now_unix_ms: i64,
) -> Result<(), ConfigError> {
    Ok(database
        .end_certificate_wait(permit.actor(), domain, now_unix_ms)
        .await?)
}

/// Adds the domain `typed` to the app `app`; with `redirect_to`, one that
/// sends its visitors to that hostname of the app.
///
/// # Errors
///
/// [`ConfigError::DomainInvalid`], [`ConfigError::RedirectInvalid`] when
/// `redirect_to` is not a hostname the app has or redirects itself,
/// [`ConfigError::NotFound`] for an unknown app, [`ConfigError::DomainTaken`],
/// [`ConfigError::TooManyDomains`] when the server holds
/// [`rakitra_db::MAX_DOMAINS`], and [`ConfigError::Internal`] when the
/// database fails.
pub async fn add_domain(
    database: &Database,
    permit: Authorized<'_, ops::Change>,
    app: AppId,
    typed: &str,
    redirect_to: Option<&str>,
) -> Result<Domain, ConfigError> {
    let host: DomainHost = typed.parse().map_err(|_| ConfigError::DomainInvalid)?;
    let target: Option<Hostname> = redirect_to
        .map(str::parse)
        .transpose()
        .map_err(|_| ConfigError::RedirectInvalid)?;
    let added = match target {
        Some(target) => {
            database
                .add_redirect(permit.actor(), app, &host, &target)
                .await
        }
        None => database.add_domain(permit.actor(), app, &host).await,
    };
    added.map_err(|error| match error {
        DbError::Full { .. } => ConfigError::TooManyDomains,
        DbError::Invalid { .. } => ConfigError::RedirectInvalid,
        other => other.into(),
    })
}

/// Removes the domain `id`.
///
/// # Errors
///
/// [`ConfigError::NotFound`], [`ConfigError::DomainRedirectTarget`] while
/// another domain redirects to it, and [`ConfigError::Internal`] when the
/// database fails.
pub async fn remove_domain(
    database: &Database,
    permit: Authorized<'_, ops::Change>,
    id: DomainId,
) -> Result<(), ConfigError> {
    app_domain(database, id).await?;
    database
        .remove_domain(permit.actor(), id)
        .await
        .map_err(|error| match error {
            DbError::InUse { .. } => ConfigError::DomainRedirectTarget,
            other => other.into(),
        })
}

/// The panel's domain with its certificate, if it has one.
///
/// # Errors
///
/// [`ConfigError::NotFound`] when the panel has no domain, and
/// [`ConfigError::Internal`] when the database fails.
pub async fn panel_domain(
    database: &Database,
    _permit: Authorized<'_, ops::Read>,
) -> Result<(Domain, Option<DomainCertificate>), ConfigError> {
    let domain = found(database.panel_domain().await?)?;
    let certificate = database.domain_certificate(domain.id).await?;
    Ok((domain, certificate))
}

/// Sets the panel's domain to the exact host `typed`. Only while the panel
/// is private: a public panel keeps the address it is reached at.
///
/// # Errors
///
/// [`ConfigError::DomainInvalid`] for anything but one exact hostname,
/// [`ConfigError::PanelIsPublic`], [`ConfigError::DomainTaken`] when an app
/// has the host, [`ConfigError::TooManyDomains`] when the server holds
/// [`rakitra_db::MAX_DOMAINS`], and [`ConfigError::Internal`] when the
/// database fails.
pub async fn set_panel_domain(
    database: &Database,
    permit: Authorized<'_, ops::SetPanelDomain>,
    typed: &str,
) -> Result<Domain, ConfigError> {
    let host: Hostname = typed.parse().map_err(|_| ConfigError::DomainInvalid)?;
    database
        .set_panel_domain(permit.actor(), &host)
        .await
        .map_err(|error| match error {
            DbError::Full { .. } => ConfigError::TooManyDomains,
            other => other.into(),
        })
}

/// Every env var of the app `app`, by name, without values.
///
/// # Errors
///
/// [`ConfigError::NotFound`] for an unknown app, and
/// [`ConfigError::Internal`] when the database fails.
pub async fn env_vars(
    database: &Database,
    _permit: Authorized<'_, ops::Read>,
    app: AppId,
) -> Result<Vec<EnvVar>, ConfigError> {
    Ok(database.env_vars(app).await?)
}

/// Sets the env var `typed` of the app `app` to `value`, sealed with the
/// active key of `keyring`.
///
/// # Errors
///
/// [`ConfigError::EnvNameInvalid`], [`ConfigError::EnvValueInvalid`] for
/// a value with NUL or over [`MAX_ENV_VALUE_LEN`] bytes,
/// [`ConfigError::NotFound`] for an unknown app,
/// [`ConfigError::TooManyEnvVars`], [`ConfigError::EnvTooLarge`], and
/// [`ConfigError::Internal`] when the database or the keys fail.
pub async fn set_env_var(
    database: &Database,
    keyring: &Keyring,
    permit: Authorized<'_, ops::Change>,
    app: AppId,
    (typed, value): (&str, &SecretString),
) -> Result<EnvVar, ConfigError> {
    let name: EnvVarName = typed.parse().map_err(|_| ConfigError::EnvNameInvalid)?;
    let plain = value.expose_secret();
    if plain.len() > MAX_ENV_VALUE_LEN || plain.contains('\0') {
        return Err(ConfigError::EnvValueInvalid);
    }
    Ok(database
        .set_env_var(permit.actor(), keyring, app, &name, value)
        .await?)
}

/// The value of the env var `typed` of the app `app`, for a person to
/// see. One database transaction checks that the caller is still in sudo
/// mode, reads and opens the value, and writes it to the audit log.
///
/// # Errors
///
/// [`ConfigError::NotFound`] for an unknown app or env var, a name that
/// breaks the rules included, [`ConfigError::SudoEnded`], and
/// [`ConfigError::Internal`] when the database or the keys fail.
pub async fn reveal_env_var(
    database: &Database,
    keyring: &Arc<Keyring>,
    permit: Authorized<'_, ops::ViewSecret>,
    app: AppId,
    typed: &str,
) -> Result<(EnvVarName, SecretString), ConfigError> {
    let name = existing(typed)?;
    let value = database
        .reveal_env_var(permit.actor(), keyring, app, &name)
        .await?;
    Ok((name, value))
}

/// Deletes the env var `typed` of the app `app`.
///
/// # Errors
///
/// [`ConfigError::NotFound`] for an unknown app or env var, a name that
/// breaks the rules included, and [`ConfigError::Internal`] when the
/// database fails.
pub async fn delete_env_var(
    database: &Database,
    permit: Authorized<'_, ops::Change>,
    app: AppId,
    typed: &str,
) -> Result<(), ConfigError> {
    let name = existing(typed)?;
    Ok(database.delete_env_var(permit.actor(), app, &name).await?)
}

/// The Git source of the app `app`.
///
/// # Errors
///
/// [`ConfigError::NotFound`] for an unknown app or one with no Git
/// source, and [`ConfigError::Internal`] when the database fails.
pub async fn git_source(
    database: &Database,
    _permit: Authorized<'_, ops::Read>,
    app: AppId,
) -> Result<GitSource, ConfigError> {
    found(database.git_source(app).await?)
}

/// Sets the Git source of the app `app` to the repository `url` and its
/// branch `branch`.
///
/// # Errors
///
/// [`ConfigError::GitSourceInvalid`], [`ConfigError::NotFound`] for an
/// unknown app, and [`ConfigError::Internal`] when the database fails.
pub async fn set_git_source(
    database: &Database,
    permit: Authorized<'_, ops::Change>,
    app: AppId,
    (url, branch): (&str, &str),
) -> Result<GitSource, ConfigError> {
    let url: GitUrl = url.parse().map_err(|_| ConfigError::GitSourceInvalid)?;
    let branch: GitBranch = branch.parse().map_err(|_| ConfigError::GitSourceInvalid)?;
    Ok(database
        .set_git_source(permit.actor(), app, &url, &branch)
        .await?)
}

/// Deletes the Git source of the app `app`.
///
/// # Errors
///
/// [`ConfigError::NotFound`] for an unknown app or one with no Git
/// source, and [`ConfigError::Internal`] when the database fails.
pub async fn delete_git_source(
    database: &Database,
    permit: Authorized<'_, ops::Change>,
    app: AppId,
) -> Result<(), ConfigError> {
    Ok(database.delete_git_source(permit.actor(), app).await?)
}

/// Sets the token the app `app`'s private repository takes, sealed with
/// the active key of `keyring`. `url` is the Git source as the token was
/// given for it: the token is stored only while the source still points
/// to the same server. `username` defaults to
/// [`rakitra_core::DEFAULT_GIT_USERNAME`].
///
/// # Errors
///
/// [`ConfigError::GitSourceInvalid`] for a `url` that is not a Git
/// source, [`ConfigError::GitTokenInvalid`], [`ConfigError::NotFound`] for
/// an unknown app, [`ConfigError::NoGitSource`],
/// [`ConfigError::GitSourceChanged`], and [`ConfigError::Internal`] when
/// the database or the keys fail. None of them repeats the token.
pub async fn set_git_token(
    database: &Database,
    keyring: &Keyring,
    permit: Authorized<'_, ops::Change>,
    app: AppId,
    (url, token, username): (&str, &SecretString, Option<&str>),
) -> Result<(), ConfigError> {
    let url: GitUrl = url.parse().map_err(|_| ConfigError::GitSourceInvalid)?;
    let token: GitToken = token
        .expose_secret()
        .parse()
        .map_err(|_| ConfigError::GitTokenInvalid)?;
    let username: GitUsername = match username {
        Some(typed) => typed.parse().map_err(|_| ConfigError::GitTokenInvalid)?,
        None => GitUsername::default(),
    };
    database
        .set_git_token(permit.actor(), keyring, app, &url, &username, &token)
        .await
        .map_err(|error| match error {
            DbError::NotFound { what: "git source" } => ConfigError::NoGitSource,
            other => other.into(),
        })
}

/// Deletes the token of the app `app`'s private repository.
///
/// # Errors
///
/// [`ConfigError::NotFound`] for an unknown app or one with no token, and
/// [`ConfigError::Internal`] when the database fails.
pub async fn delete_git_token(
    database: &Database,
    permit: Authorized<'_, ops::Change>,
    app: AppId,
) -> Result<(), ConfigError> {
    Ok(database.delete_git_token(permit.actor(), app).await?)
}

/// Creates the webhook of the app `app`'s Git source, or gives it a new
/// secret in place of the old one, sealed with the active key of
/// `keyring`. The secret is returned to be shown this once.
///
/// # Errors
///
/// [`ConfigError::NotFound`] for an unknown app,
/// [`ConfigError::NoGitSource`], and [`ConfigError::Internal`] when no
/// secret can be drawn, or the database or the keys fail.
pub async fn create_git_webhook(
    database: &Database,
    keyring: &Keyring,
    permit: Authorized<'_, ops::Change>,
    app: AppId,
) -> Result<WebhookSecret, ConfigError> {
    let secret = WebhookSecret::generate().map_err(|error| ConfigError::Internal(error.into()))?;
    database
        .set_git_webhook(permit.actor(), keyring, app, &secret)
        .await
        .map_err(|error| match error {
            DbError::NotFound { what: "git source" } => ConfigError::NoGitSource,
            other => other.into(),
        })?;
    Ok(secret)
}

/// Deletes the webhook of the app `app`'s Git source.
///
/// # Errors
///
/// [`ConfigError::NotFound`] for an unknown app or one with no webhook,
/// and [`ConfigError::Internal`] when the database fails.
pub async fn delete_git_webhook(
    database: &Database,
    permit: Authorized<'_, ops::Change>,
    app: AppId,
) -> Result<(), ConfigError> {
    Ok(database.delete_git_webhook(permit.actor(), app).await?)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn every_error_says_what_went_wrong() {
        rakitra_testkit::log::init();
        let all = [
            (
                ConfigError::DomainInvalid,
                "the domain is neither a hostname nor a wildcard",
            ),
            (
                ConfigError::RedirectInvalid,
                "the app cannot redirect to that hostname",
            ),
            (
                ConfigError::EnvNameInvalid,
                "the env var name breaks the rules",
            ),
            (
                ConfigError::EnvValueInvalid,
                "the env var value cannot be stored",
            ),
            (
                ConfigError::GitSourceInvalid,
                "the Git source's URL or branch breaks the rules",
            ),
            (
                ConfigError::GitTokenInvalid,
                "the Git token or its username breaks the rules",
            ),
            (ConfigError::NotFound, "there is no such thing"),
            (ConfigError::NoGitSource, "the app has no Git source"),
            (
                ConfigError::GitSourceChanged,
                "the Git source now points to another server",
            ),
            (ConfigError::DomainTaken, "another app has the domain"),
            (
                ConfigError::TooManyDomains,
                "the server holds as many domains as it may",
            ),
            (
                ConfigError::DomainRedirectTarget,
                "another domain redirects to this one",
            ),
            (
                ConfigError::CertificateNotDue,
                "the certificate is not due for renewal yet",
            ),
            (
                ConfigError::CertificateNotOrderable,
                "no certificate can be ordered for the domain",
            ),
            (
                ConfigError::PanelIsPublic,
                "the panel is public, so its domain cannot change",
            ),
            (
                ConfigError::TooManyEnvVars,
                "the app has as many env vars as it may",
            ),
            (
                ConfigError::EnvTooLarge,
                "the app's env vars would take more than 1 MiB",
            ),
            (
                ConfigError::SudoEnded,
                "sudo mode ended before the change was written",
            ),
            (
                ConfigError::Internal(anyhow::anyhow!("disk on fire")),
                "the database or the keys failed",
            ),
        ];

        for (error, text) in all {
            assert_eq!(error.to_string(), text);
            let has_source = std::error::Error::source(&error).is_some();
            assert_eq!(has_source, matches!(error, ConfigError::Internal(_)));
        }
    }

    #[test]
    fn database_errors_become_what_the_caller_can_act_on() {
        rakitra_testkit::log::init();
        let mapped = [
            DbError::NotFound { what: "app" },
            DbError::Duplicate { what: "domain" },
            DbError::Full {
                what: "app",
                of: "env vars",
                max: 256,
            },
            DbError::TooLarge {
                what: "app",
                of: "env vars",
                max: 1 << 20,
            },
            DbError::SudoEnded,
            DbError::GitOriginChanged,
            DbError::Corrupt {
                what: "env var value",
            },
        ]
        .map(ConfigError::from);

        assert!(matches!(
            mapped,
            [
                ConfigError::NotFound,
                ConfigError::DomainTaken,
                ConfigError::TooManyEnvVars,
                ConfigError::EnvTooLarge,
                ConfigError::SudoEnded,
                ConfigError::GitSourceChanged,
                ConfigError::Internal(_),
            ]
        ));
    }
}
