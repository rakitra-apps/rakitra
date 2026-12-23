//! The audit trail of changes to the host itself (step 6.4, ADR 0025): the
//! firewall and the hardening steps.

use crate::database::now_unix_ms;
use crate::repository::change;
use crate::{Actor, Database, DbError};

impl Database {
    /// Records that `actor` did `action` to the host (for example
    /// `host.firewall` or `host.harden`), with `target` as what it was
    /// done to.
    ///
    /// # Errors
    ///
    /// The errors of writing.
    pub async fn record_host_change(
        &self,
        actor: &Actor,
        action: &str,
        target: &str,
    ) -> Result<(), DbError> {
        let (actor, action, target) = (actor.clone(), action.to_owned(), target.to_owned());
        self.write(move |conn| change(conn, &actor, &action, now_unix_ms(), |_| Ok(((), target))))
            .await
    }
}
