//! The panel's mode (ADR 0022). Private unless the setting says `public`,
//! so a missing or unknown value never opens the panel.

use rakitra_db::{Database, DbError, SettingKey};

/// The setting that holds the mode.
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
    let key: SettingKey = MODE_KEY.parse()?;
    Ok(match database.setting(&key).await?.as_deref() {
        Some("public") => Mode::Public,
        _ => Mode::Private,
    })
}
