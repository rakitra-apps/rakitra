//! The panel's mode and its pending revert (ADR 0022): a switch can be
//! written with a deadline, and unless it is confirmed by then, it is
//! undone. The deadline lives in the database, so a restart of the daemon
//! does not cancel the revert.

use rusqlite::{OptionalExtension, params};

use crate::database::now_unix_ms;
use crate::repository::change;
use crate::sql;
use crate::{Actor, Database, DbError};

/// The setting that holds the mode: `public`, or anything else for private.
const MODE_KEY: &str = "panel.mode";
/// The setting that holds a pending revert, as `<mode to go back to>@<ms>`.
const REVERT_KEY: &str = "panel.revert";

/// A switch of the panel's mode that is waiting to be confirmed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PanelRevert {
    /// Whether the mode before the switch was public.
    pub back_to_public: bool,
    /// When the switch is undone, in Unix milliseconds.
    pub deadline_unix_ms: i64,
}

fn word(public: bool) -> &'static str {
    if public { "public" } else { "private" }
}

fn encode(revert: PanelRevert) -> String {
    format!(
        "{}@{}",
        word(revert.back_to_public),
        revert.deadline_unix_ms
    )
}

/// Reads a stored revert; a value that does not parse is no revert, so a
/// damaged row can never keep the mode from being switched.
fn decode(value: &str) -> Option<PanelRevert> {
    let (mode, deadline) = value.split_once('@')?;
    let back_to_public = match mode {
        "public" => true,
        "private" => false,
        _ => return None,
    };
    Some(PanelRevert {
        back_to_public,
        deadline_unix_ms: deadline.parse().ok()?,
    })
}

fn get(conn: &rusqlite::Connection, key: &str) -> Result<Option<String>, DbError> {
    Ok(conn
        .query_row(sql::GET_SETTING, [key], |row| row.get(0))
        .optional()?)
}

fn put(conn: &rusqlite::Connection, key: &str, value: &str, now: i64) -> Result<(), DbError> {
    conn.execute(sql::SET_SETTING, params![key, value, now])?;
    Ok(())
}

/// Whether the stored mode is public.
pub(crate) fn is_public(conn: &rusqlite::Connection) -> Result<bool, DbError> {
    Ok(get(conn, MODE_KEY)?.as_deref() == Some("public"))
}

impl Database {
    /// Whether the panel is public, as stored. Missing and unknown values
    /// are private, so nothing but the word `public` opens the panel.
    ///
    /// # Errors
    ///
    /// The errors of reading.
    pub async fn panel_is_public(&self) -> Result<bool, DbError> {
        self.read(is_public).await
    }

    /// The switch waiting to be confirmed, if any.
    ///
    /// # Errors
    ///
    /// The errors of reading.
    pub async fn panel_revert(&self) -> Result<Option<PanelRevert>, DbError> {
        self.read(|conn| Ok(get(conn, REVERT_KEY)?.as_deref().and_then(decode)))
            .await
    }

    /// Sets the mode. With `revert_at`, the switch is undone at that time
    /// unless it is confirmed first; without, it stands, and a switch still
    /// waiting is dropped. The previous mode is the one to go back to, so a
    /// second switch before the first is confirmed keeps the earlier
    /// pending revert.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] when the panel is to become public and has no
    /// domain, and the errors of writing.
    pub async fn set_panel_mode(
        &self,
        actor: &Actor,
        public: bool,
        revert_at: Option<i64>,
    ) -> Result<(), DbError> {
        let actor = actor.clone();
        self.write(move |conn| {
            let now = now_unix_ms();
            change(conn, &actor, "panel.mode", now, |tx| {
                if public
                    && tx.query_row(sql::PANEL_DOMAIN_COUNT, [], |row| row.get::<_, i64>(0))? == 0
                {
                    return Err(DbError::NotFound {
                        what: "panel domain",
                    });
                }
                let before = is_public(tx)?;
                let waiting = get(tx, REVERT_KEY)?.as_deref().and_then(decode);
                put(tx, MODE_KEY, word(public), now)?;
                match revert_at {
                    Some(deadline_unix_ms) => {
                        let back_to_public = waiting.map_or(before, |w| w.back_to_public);
                        // Asking again for the mode already set must not push
                        // the deadline out: the switch would never be proven.
                        let deadline_unix_ms = match waiting {
                            Some(w) if before == public => w.deadline_unix_ms,
                            _ => deadline_unix_ms,
                        };
                        let revert = PanelRevert {
                            back_to_public,
                            deadline_unix_ms,
                        };
                        put(tx, REVERT_KEY, &encode(revert), now)?;
                    }
                    None => {
                        tx.execute(sql::DELETE_SETTING, [REVERT_KEY])?;
                    }
                }
                Ok(((), word(public).to_owned()))
            })
        })
        .await
    }

    /// Confirms the switch that is waiting, so it stands.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] when no switch is waiting, and the errors of
    /// writing.
    pub async fn confirm_panel_mode(&self, actor: &Actor) -> Result<(), DbError> {
        let actor = actor.clone();
        self.write(move |conn| {
            change(conn, &actor, "panel.confirm", now_unix_ms(), |tx| {
                let waiting = get(tx, REVERT_KEY)?.as_deref().and_then(decode);
                if waiting.is_none() {
                    return Err(DbError::NotFound {
                        what: "pending panel mode change",
                    });
                }
                tx.execute(sql::DELETE_SETTING, [REVERT_KEY])?;
                let mode = word(is_public(tx)?);
                Ok(((), mode.to_owned()))
            })
        })
        .await
    }

    /// Undoes the waiting switch when its deadline is `now` or past.
    /// Returns whether it did. A way back to public is taken only when
    /// `may_be_public`; otherwise the panel stays private and the switch is
    /// dropped, so a panel that is no longer fit to be public never opens
    /// by itself.
    ///
    /// # Errors
    ///
    /// The errors of writing.
    pub async fn revert_panel_mode_if_due(
        &self,
        actor: &Actor,
        now: i64,
        may_be_public: bool,
    ) -> Result<bool, DbError> {
        let actor = actor.clone();
        self.write(move |conn| {
            let due = get(conn, REVERT_KEY)?
                .as_deref()
                .and_then(decode)
                .filter(|revert| revert.deadline_unix_ms <= now);
            let Some(revert) = due else {
                return Ok(false);
            };
            change(conn, &actor, "panel.revert", now, |tx| {
                let public = revert.back_to_public && may_be_public;
                put(tx, MODE_KEY, word(public), now)?;
                tx.execute(sql::DELETE_SETTING, [REVERT_KEY])?;
                Ok(((), word(public).to_owned()))
            })?;
            Ok(true)
        })
        .await
    }
}
