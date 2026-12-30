//! Passkeys (ADR 0060). The table holds public keys only.

use rakitra_auth::{RECOVERY_CODE_COUNT, RecoveryHash};
use rakitra_core::{PasskeyId, PasskeyName, UserId};
use rusqlite::{Connection, params};

use crate::accounts::{self, find_user, user_target};
use crate::database::now_unix_ms;
use crate::model::Actor;
use crate::repository::{change, find, refuse_if, rows};
use crate::sessions::Keep;
use crate::workload::{parse, target};
use crate::{Database, DbError, sql};

/// The most passkeys one user may have.
pub const MAX_PASSKEYS: usize = 16;

/// A stored passkey.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PasskeyRecord {
    /// Its id.
    pub id: PasskeyId,
    /// Whose it is.
    pub user: UserId,
    /// The name the user gave it.
    pub name: PasskeyName,
    /// The domain it works on.
    pub relying_party: String,
    /// The public key and counter, as the WebAuthn library writes them.
    pub data: String,
    /// When it was registered, in Unix milliseconds.
    pub created_at_unix_ms: i64,
    /// When it last signed in.
    pub last_used_at_unix_ms: Option<i64>,
}

/// A passkey to store.
#[derive(Debug, Clone)]
pub struct NewPasskey {
    /// Whose it is.
    pub user: UserId,
    /// The name the user gave it.
    pub name: PasskeyName,
    /// The domain it works on.
    pub relying_party: String,
    /// The authenticator's id of the credential.
    pub credential_id: Vec<u8>,
    /// The public key and counter.
    pub data: String,
}

/// The columns of a `PASSKEY*` statement.
type PasskeyRow = (String, String, String, String, String, i64, Option<i64>);

fn record(
    (id, user, name, relying_party, data, created, last_use): PasskeyRow,
) -> Result<PasskeyRecord, DbError> {
    Ok(PasskeyRecord {
        id: parse(&id, "passkey id")?,
        user: parse(&user, "user id")?,
        name: parse(&name, "passkey name")?,
        relying_party,
        data,
        created_at_unix_ms: created,
        last_used_at_unix_ms: last_use,
    })
}

/// The audit target of a passkey.
fn passkey_target(passkey: &PasskeyRecord) -> String {
    target(passkey.name.as_str(), &passkey.id)
}

/// Whether user `key` has a second factor: TOTP or any passkey.
pub(crate) fn second_factor(conn: &Connection, key: &str) -> Result<bool, DbError> {
    let found = rows(conn, sql::HAS_SECOND_FACTOR, [key], |(has,): (bool,)| {
        Ok(has)
    })?;
    Ok(found == [true])
}

impl Database {
    /// The passkeys of `user`, by name.
    ///
    /// # Errors
    ///
    /// The errors of reading.
    pub async fn passkeys(&self, user: UserId) -> Result<Vec<PasskeyRecord>, DbError> {
        self.read(move |conn| rows(conn, sql::PASSKEYS_OF, [user.to_string()], record))
            .await
    }

    /// The passkey with the authenticator's id `credential_id`.
    ///
    /// # Errors
    ///
    /// The errors of reading.
    pub async fn passkey_by_credential(
        &self,
        credential_id: Vec<u8>,
    ) -> Result<Option<PasskeyRecord>, DbError> {
        self.read(move |conn| {
            let found = rows(conn, sql::PASSKEY_BY_CREDENTIAL, [credential_id], record)?;
            Ok(found.into_iter().next())
        })
        .await
    }

    /// Whether a user has a second factor: TOTP or a passkey.
    ///
    /// # Errors
    ///
    /// The errors of reading.
    pub async fn has_second_factor(&self, user: UserId) -> Result<bool, DbError> {
        self.read(move |conn| second_factor(conn, &user.to_string()))
            .await
    }

    /// Stores a passkey (`user.passkey.add`) from `keep`, one of the user's
    /// sessions. When it is the user's first second factor, `hashes` become
    /// their recovery codes and every other session and API token of theirs
    /// is revoked; the answer says so.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown user, [`DbError::Duplicate`] for
    /// a name or credential already stored, [`DbError::Full`] past
    /// [`MAX_PASSKEYS`], [`DbError::Invalid`] for two equal hashes,
    /// [`DbError::SudoEnded`], and the errors of writing.
    pub async fn add_passkey(
        &self,
        actor: &Actor,
        new: NewPasskey,
        hashes: &[RecoveryHash; RECOVERY_CODE_COUNT],
        keep: Keep,
    ) -> Result<(PasskeyRecord, bool), DbError> {
        let (actor, now) = (actor.clone(), now_unix_ms());
        let hashes = accounts::distinct(hashes)?;
        self.write(move |conn| {
            change(conn, &actor, "user.passkey.add", now, |tx| {
                let user = find_user(tx, new.user)?;
                let key = new.user.to_string();
                accounts::check_sudo(tx, &key, &keep)?;
                refuse_if(
                    tx,
                    sql::PASSKEY_NAMED,
                    params![key, new.name.as_str()],
                    DbError::Duplicate {
                        what: "passkey name",
                    },
                )?;
                refuse_if(
                    tx,
                    sql::PASSKEY_STORED,
                    params![new.credential_id],
                    DbError::Duplicate { what: "passkey" },
                )?;
                if rows(tx, sql::PASSKEYS_OF, [&key], record)?.len() >= MAX_PASSKEYS {
                    return Err(DbError::Full {
                        what: "user",
                        of: "passkeys",
                        max: MAX_PASSKEYS,
                    });
                }
                let first = !second_factor(tx, &key)?;
                if first {
                    accounts::revoke_others(tx, &key, Some(keep))?;
                    accounts::replace_recovery(tx, &key, &hashes, now)?;
                    accounts::audit(tx, &actor, "user.recovery.set", &user_target(&user), now)?;
                }
                let made = PasskeyRecord {
                    id: PasskeyId::generate(),
                    user: new.user,
                    name: new.name.clone(),
                    relying_party: new.relying_party.clone(),
                    data: new.data.clone(),
                    created_at_unix_ms: now,
                    last_used_at_unix_ms: None,
                };
                tx.execute(
                    sql::INSERT_PASSKEY,
                    params![
                        made.id.to_string(),
                        key,
                        made.name.as_str(),
                        made.relying_party,
                        new.credential_id,
                        made.data,
                        now
                    ],
                )?;
                let target = passkey_target(&made);
                Ok(((made, first), target))
            })
        })
        .await
    }

    /// Removes passkey `id` of `user` (`user.passkey.remove`) and revokes
    /// every session of theirs but `keep`, and their API tokens.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] when `user` has no such passkey,
    /// [`DbError::SecondFactorKept`], [`DbError::SudoEnded`], and the errors
    /// of writing.
    pub async fn remove_passkey(
        &self,
        actor: &Actor,
        user: UserId,
        id: PasskeyId,
        keep: Option<Keep>,
    ) -> Result<(), DbError> {
        let (actor, now) = (actor.clone(), now_unix_ms());
        self.write(move |conn| {
            change(conn, &actor, "user.passkey.remove", now, |tx| {
                let found = find(
                    tx,
                    sql::PASSKEY,
                    [id.to_string(), user.to_string()],
                    record,
                    "passkey",
                )?;
                let key = user.to_string();
                accounts::revoke_others(tx, &key, keep)?;
                let had = accounts::has_panel_factor(tx, &key)?;
                tx.execute(sql::DELETE_PASSKEY, [id.to_string()])?;
                accounts::keep_panel_factor(tx, &key, had)?;
                Ok(((), passkey_target(&found)))
            })
        })
        .await
    }

    /// Keeps the counter a passkey reported in a signature that verified.
    ///
    /// # Errors
    ///
    /// The errors of writing.
    pub async fn update_passkey(&self, id: PasskeyId, data: String) -> Result<(), DbError> {
        let now = now_unix_ms();
        self.write(move |conn| {
            conn.execute(sql::USE_PASSKEY, params![id.to_string(), data, now])?;
            Ok(())
        })
        .await
    }
}
