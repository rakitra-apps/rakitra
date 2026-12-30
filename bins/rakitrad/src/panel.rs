//! The panel's mode (ADR 0022). Private unless the setting says `public`,
//! so a missing or unknown value never opens the panel.

use std::time::Duration;

use rakitra_db::{Actor, Database, DbError, PanelRevert, Role};

use crate::access::{Authorized, ops};
use crate::proxy_routes::RoutesChanged;

/// The setting that holds the mode, for tests that set it directly.
#[cfg(test)]
pub(crate) const MODE_KEY: &str = "panel.mode";

/// Whether the panel domain reaches the API.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    /// Only the local socket does.
    Private,
    /// `panel.sock`, and so the panel domain, does too.
    Public,
}

/// The mode stored in `database`.
///
/// # Errors
///
/// The errors of reading.
pub(crate) async fn mode(database: &Database) -> Result<Mode, DbError> {
    Ok(if database.panel_is_public().await? {
        Mode::Public
    } else {
        Mode::Private
    })
}

/// How long a switch of the mode waits to be confirmed (ADR 0022).
pub(crate) const CONFIRM_WITHIN_MS: i64 = 5 * 60 * 1000;

/// How often a due revert is looked for.
pub(crate) const REVERT_CHECK_EVERY: Duration = Duration::from_secs(5);

/// Why the mode was not switched or confirmed.
#[derive(Debug)]
pub(crate) enum PanelError {
    /// Going public needs a domain with a valid certificate, and an owner
    /// with a second factor.
    NotReady,
    /// The request came through the wrong path for this.
    WrongPath,
    /// No switch waits to be confirmed.
    NothingPending,
    /// Sudo mode ended before the change was written.
    SudoEnded,
    /// The database failed.
    Internal(anyhow::Error),
}

impl From<DbError> for PanelError {
    fn from(error: DbError) -> Self {
        match error {
            DbError::SudoEnded => Self::SudoEnded,
            other => Self::Internal(other.into()),
        }
    }
}

/// The panel's mode as it stands.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Status {
    /// Whether the panel is public.
    pub(crate) public: bool,
    /// The panel's domain, if one is set.
    pub(crate) domain: Option<String>,
    /// The switch that waits to be confirmed.
    pub(crate) pending: Option<PanelRevert>,
}

/// Where the request came from, and who made it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Via {
    /// It came through `panel.sock`.
    pub(crate) on_panel: bool,
    /// It is root on the server's socket without a session.
    pub(crate) root: bool,
}

/// The mode, the panel's domain and what waits.
///
/// # Errors
///
/// [`PanelError::Internal`] when the database fails.
pub(crate) async fn status(
    database: &Database,
    _permit: Authorized<'_, ops::Read>,
) -> Result<Status, PanelError> {
    current(database).await
}

async fn current(database: &Database) -> Result<Status, PanelError> {
    Ok(Status {
        public: database.panel_is_public().await?,
        domain: database
            .panel_domain()
            .await?
            .map(|domain| domain.host.to_string()),
        pending: database.panel_revert().await?,
    })
}

/// Whether the panel may go public: a domain with a certificate that has
/// not ended, and an owner who signs in with a second factor, since the
/// panel serves no one else.
async fn ready(database: &Database, now: i64) -> Result<bool, DbError> {
    let Some(domain) = database.panel_domain().await? else {
        return Ok(false);
    };
    let valid = database
        .domain_certificate(domain.id)
        .await?
        .and_then(|found| found.not_after_unix_ms)
        .is_some_and(|end| end > now);
    if !valid {
        return Ok(false);
    }
    let host = domain.host.to_string();
    for user in database.users().await? {
        // A passkey serves only the domain it was made for (ADR 0060).
        if user.role == Role::Owner
            && (database.has_totp(user.id).await?
                || database
                    .passkeys(user.id)
                    .await?
                    .iter()
                    .any(|passkey| passkey.relying_party == host))
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Switches the mode to public or private. A user's switch waits to be
/// confirmed through the new path; root's on the server's socket stands at
/// once and needs only the domain.
///
/// # Errors
///
/// [`PanelError::WrongPath`] for going private through the panel,
/// [`PanelError::NotReady`], [`PanelError::SudoEnded`] and
/// [`PanelError::Internal`].
pub(crate) async fn set_mode(
    database: &Database,
    permit: Authorized<'_, ops::SetPanelMode>,
    via: Via,
    public: bool,
    now: i64,
) -> Result<Status, PanelError> {
    if !public && via.on_panel {
        return Err(PanelError::WrongPath);
    }
    if public && !via.root && !ready(database, now).await? {
        return Err(PanelError::NotReady);
    }
    let revert_at = (!via.root).then(|| now.saturating_add(CONFIRM_WITHIN_MS));
    database
        .set_panel_mode(permit.actor(), public, revert_at)
        .await
        .map_err(|error| match error {
            DbError::NotFound { .. } => PanelError::NotReady,
            other => other.into(),
        })?;
    current(database).await
}

/// Confirms the switch that waits. It must come through the path the new
/// mode is reached by, which proves the owner can still get in.
///
/// # Errors
///
/// [`PanelError::NothingPending`], [`PanelError::WrongPath`],
/// [`PanelError::SudoEnded`] and [`PanelError::Internal`].
pub(crate) async fn confirm(
    database: &Database,
    permit: Authorized<'_, ops::Change>,
    via: Via,
) -> Result<Status, PanelError> {
    if database.panel_revert().await?.is_none() {
        return Err(PanelError::NothingPending);
    }
    if database.panel_is_public().await? != via.on_panel {
        return Err(PanelError::WrongPath);
    }
    database
        .confirm_panel_mode(permit.actor())
        .await
        .map_err(|error| match error {
            DbError::NotFound { .. } => PanelError::NothingPending,
            other => other.into(),
        })?;
    current(database).await
}

/// Undoes a switch whose deadline has passed. Returns whether it did.
///
/// # Errors
///
/// The errors of writing.
pub(crate) async fn revert_if_due(database: &Database, now: i64) -> Result<bool, DbError> {
    let actor = Actor::new("rakitrad", "timer")?;
    // Fitness only matters while a switch is pending; the database decides
    // whether it is due and which way it goes.
    let may_be_public = match database.panel_revert().await? {
        Some(_) => ready(database, now).await?,
        None => true,
    };
    database
        .revert_panel_mode_if_due(&actor, now, may_be_public)
        .await
}

/// Looks for a due revert every `period` until cancelled, and tells the
/// proxy when the mode changed back.
pub(crate) async fn keep_to_the_deadline(
    database: Database,
    routes: RoutesChanged,
    clock: impl Fn() -> i64,
    period: Duration,
) {
    let mut ticker = tokio::time::interval(period);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        ticker.tick().await;
        match revert_if_due(&database, clock()).await {
            Ok(true) => {
                tracing::warn!("the panel mode change was not confirmed in time and is undone");
                routes.notify();
            }
            Ok(false) => {}
            Err(error) => tracing::warn!(%error, "could not look for a panel mode revert"),
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn a_switch_waits_five_minutes_for_its_confirmation() {
        rakitra_testkit::log::init();
        assert_eq!(CONFIRM_WITHIN_MS, 300_000);
    }

    #[test]
    fn a_database_error_becomes_what_the_caller_can_act_on() {
        rakitra_testkit::log::init();
        assert!(matches!(
            PanelError::from(DbError::SudoEnded),
            PanelError::SudoEnded
        ));
        assert!(matches!(
            PanelError::from(DbError::WriterStopped),
            PanelError::Internal(_)
        ));
    }
}
