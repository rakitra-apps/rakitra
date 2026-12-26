//! The operator's agreement to a CA's terms, which turns certificate
//! ordering on (ADR 0044). It is one setting, so no migration is needed.

use rusqlite::{OptionalExtension, params};

use crate::database::now_unix_ms;
use crate::repository::change;
use crate::{Actor, Database, DbError, sql};

const KEY: &str = "acme.consent";

/// The CA whose terms were agreed to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcmeCa {
    /// Let's Encrypt, whose certificates browsers trust.
    Production,
    /// Let's Encrypt's staging CA, for trying things out.
    Staging,
}

impl AcmeCa {
    /// The name the setting and the audit log use.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Production => "production",
            Self::Staging => "staging",
        }
    }
}

/// What the operator agreed to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcmeConsent {
    /// The CA that certificates are ordered from.
    pub ca: AcmeCa,
    /// The contact address sent to the CA, checked by the caller.
    pub email: Option<String>,
}

/// The stored form: the CA's name, then the address after a space. An
/// unknown CA name is no agreement.
fn decode(stored: &str) -> Option<AcmeConsent> {
    let (ca, email) = match stored.split_once(' ') {
        Some((ca, email)) => (ca, Some(email.to_owned())),
        None => (stored, None),
    };
    let ca = match ca {
        "production" => AcmeCa::Production,
        "staging" => AcmeCa::Staging,
        _ => return None,
    };
    Some(AcmeConsent { ca, email })
}

fn encode(consent: &AcmeConsent) -> String {
    match &consent.email {
        Some(email) => format!("{} {email}", consent.ca.name()),
        None => consent.ca.name().to_owned(),
    }
}

impl Database {
    /// Records that `actor` agreed to the terms of `consent`'s CA,
    /// replacing an earlier agreement. The audit log names the CA, not the
    /// address.
    ///
    /// # Errors
    ///
    /// The errors of writing.
    pub async fn set_acme_consent(
        &self,
        actor: &Actor,
        consent: &AcmeConsent,
    ) -> Result<(), DbError> {
        let (actor, value, ca) = (actor.clone(), encode(consent), consent.ca.name());
        self.write(move |conn| {
            let now = now_unix_ms();
            change(conn, &actor, "acme.agree", now, |tx| {
                tx.execute(sql::SET_SETTING, params![KEY, value, now])?;
                Ok(((), ca.to_owned()))
            })
        })
        .await
    }

    /// The stored agreement, if any.
    ///
    /// # Errors
    ///
    /// The errors of reading.
    pub async fn acme_consent(&self) -> Result<Option<AcmeConsent>, DbError> {
        let stored: Option<String> = self
            .read(|conn| {
                Ok(conn
                    .query_row(sql::GET_SETTING, [KEY], |row| row.get(0))
                    .optional()?)
            })
            .await?;
        Ok(stored.as_deref().and_then(decode))
    }
}
