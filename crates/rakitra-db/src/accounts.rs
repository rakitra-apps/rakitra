//! User accounts and their credentials (migration 0005, step 2.1c).
//!
//! A password is stored as its version 1 hash, a TOTP secret sealed by
//! `rakitra-crypto` for its user (ADR 0008, amendment 2.1b), and each
//! recovery code as its SHA-256. Every change to an account is stored in
//! one transaction with its audit event, which names the user but never a
//! credential; so is spending a recovery code. Taking a TOTP step is part
//! of a sign-in, which is audited where the sign-in is (step 2.1d).
//!
//! A TOTP step and a recovery code are each good once. That is held here,
//! where it can be: [`Database::sign_in_with`] and
//! [`Database::use_recovery_code`] change a row only if it still allows the
//! use, so of two sign-ins with one code exactly one gets `true`.

use rakitra_auth::{
    PASSWORD_HASH_LEN, PasswordHash, RECOVERY_CODE_COUNT, RecoveryHash, TotpSecret,
};
use rakitra_core::{AuditEventId, PasskeyId, SessionId, UserId, Username};
use rakitra_crypto::{KeyId, Keyring};
use rusqlite::params;
use secrecy::ExposeSecret;

use crate::database::now_unix_ms;
use crate::env::Rekeyed;
use crate::model::Actor;
use crate::panel_mode;
use crate::passkeys;
use crate::repository::{change, find, one, refuse_if, rows};
use crate::sessions::{
    Keep, NewSession, Reauthentication, Session, UserAgent, find_session, open_session,
};
use crate::workload::{parse, target};
use crate::{Database, DbError, sql};

// rakitra-auth makes TOTP secrets and rakitra-crypto seals them: one length.
const _: () = assert!(rakitra_auth::TOTP_SECRET_LEN == rakitra_crypto::TOTP_SECRET_LEN);

/// TOTP secrets re-sealed in one rotation transaction.
const REKEY_BATCH: i64 = 100;

/// The most rotation batches in one call: far more users than an
/// installation has.
const MAX_REKEY_BATCHES: usize = 1_000;

/// What a user may do on the whole server (ADR 0058).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Role {
    /// Everything.
    Owner,
    /// Only what their grants say, inside the projects and environments
    /// they name.
    Member,
}

impl Role {
    /// The stored spelling.
    const fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Member => "member",
        }
    }
}

/// A user account, without its credentials.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct User {
    /// Its id.
    pub id: UserId,
    /// The name it signs in with.
    pub username: Username,
    /// What it may do.
    pub role: Role,
    /// When it was created, in Unix milliseconds.
    pub created_at_unix_ms: i64,
}

/// A user's TOTP secret and the last step a code was taken for.
#[derive(Debug)]
pub struct Totp {
    /// The secret, opened.
    pub secret: TotpSecret,
    /// The last step taken, if any: no code for it or an earlier step is
    /// taken again.
    pub last_step: Option<u64>,
    /// The secret's serial: [`Database::sign_in_with`] takes a step only
    /// while the stored secret is still this one. Rotation keeps it.
    serial: i64,
}

impl Totp {
    /// The secret's serial, for [`SignInProof::TotpStep`].
    #[must_use]
    pub fn serial(&self) -> i64 {
        self.serial
    }
}

/// What completes a sign-in once the password is right: nothing more, a
/// TOTP step, or a recovery code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignInProof {
    /// The account has no second factor: the password is enough.
    Password,
    /// A passkey of the user's whose signature verified, with or without a
    /// password.
    Passkey {
        /// The stored passkey.
        id: PasskeyId,
    },
    /// A TOTP step, taken from the secret read with `serial`.
    TotpStep {
        /// The secret's serial, from [`Totp::serial`].
        serial: i64,
        /// The step the code is good for.
        step: u64,
    },
    /// The recovery code in `slot` whose hash is `hash`.
    Recovery {
        /// Its slot.
        slot: u8,
        /// Its SHA-256.
        hash: [u8; 32],
    },
}

/// A stored recovery code: its slot and its hash.
#[derive(Debug, Clone)]
pub struct StoredRecoveryCode {
    /// Its slot, 0 to 9.
    pub slot: u8,
    /// The SHA-256 of the code.
    pub hash: RecoveryHash,
}

/// The columns of `SELECT id, username, role, created_at FROM users`.
type UserRow = (String, String, String, i64);

/// Decodes a stored user.
pub(crate) fn user((id, username, role, created): UserRow) -> Result<User, DbError> {
    let role = match role.as_str() {
        "owner" => Role::Owner,
        "member" => Role::Member,
        _ => return Err(DbError::Corrupt { what: "user role" }),
    };
    Ok(User {
        id: parse(&id, "user id")?,
        username: parse(&username, "username")?,
        role,
        created_at_unix_ms: created,
    })
}

/// The audit target of a user: `username (id)`.
pub(crate) fn user_target(user: &User) -> String {
    target(user.username.as_str(), &user.id)
}

/// The user with `id`, or [`DbError::NotFound`].
pub(crate) fn find_user(conn: &rusqlite::Connection, id: UserId) -> Result<User, DbError> {
    find(conn, sql::USER, [id.to_string()], user, "user")
}

/// A stored key id: 1 to 4294967295.
fn stored_key_id(stored: i64) -> Result<KeyId, DbError> {
    u32::try_from(stored)
        .ok()
        .and_then(KeyId::new)
        .ok_or(DbError::Corrupt {
            what: "credential key id",
        })
}

/// A stored step: never negative.
fn stored_step(stored: Option<i64>) -> Result<Option<u64>, DbError> {
    stored
        .map(|step| u64::try_from(step).map_err(|_| DbError::Corrupt { what: "TOTP step" }))
        .transpose()
}

/// A TOTP step as stored: it must fit in 63 bits.
fn stored_as(step: u64) -> Result<i64, DbError> {
    i64::try_from(step).map_err(|_| DbError::Invalid {
        what: "TOTP step",
        rule: "a step fits in 63 bits",
    })
}

/// Recovery code hashes as stored, refused unless every one differs: one
/// code in two slots could be spent twice.
pub(crate) fn distinct(
    hashes: &[RecoveryHash; RECOVERY_CODE_COUNT],
) -> Result<Vec<[u8; 32]>, DbError> {
    let hashes: Vec<[u8; 32]> = hashes.iter().map(|hash| *hash.as_bytes()).collect();
    let mut sorted = hashes.clone();
    sorted.sort_unstable();
    sorted.dedup();
    if sorted.len() == hashes.len() {
        Ok(hashes)
    } else {
        Err(DbError::Invalid {
            what: "recovery codes",
            rule: "every code differs",
        })
    }
}

/// Replaces user `key`'s recovery codes with `hashes`, inside `tx`.
pub(crate) fn replace_recovery(
    tx: &rusqlite::Connection,
    key: &str,
    hashes: &[[u8; 32]],
    now: i64,
) -> Result<(), DbError> {
    tx.execute(sql::DELETE_KIND, params![key, "recovery"])?;
    for (slot, hash) in (0_i64..).zip(hashes) {
        tx.execute(sql::INSERT_RECOVERY, params![key, slot, hash, now])?;
    }
    Ok(())
}

/// Whether user `key` has a second factor the panel domain accepts.
pub(crate) fn has_panel_factor(tx: &rusqlite::Connection, key: &str) -> Result<bool, DbError> {
    Ok(tx.query_row(sql::HAS_PANEL_FACTOR, [key], |row| row.get(0))?)
}

/// Refuses a removal that took the last factor the panel accepts from an
/// owner or admin while the panel is public (ADR 0061). `had` is what
/// [`has_panel_factor`] said before it.
pub(crate) fn keep_panel_factor(
    tx: &rusqlite::Connection,
    key: &str,
    had: bool,
) -> Result<(), DbError> {
    let privileged = || tx.query_row(sql::IS_OWNER_OR_ADMIN, [key], |row| row.get(0));
    if had && !has_panel_factor(tx, key)? && panel_mode::is_public(tx)? && privileged()? {
        return Err(DbError::SecondFactorKept);
    }
    Ok(())
}

/// Refuses unless `keep` is a session of user `key` in sudo mode.
pub(crate) fn check_sudo(tx: &rusqlite::Connection, key: &str, keep: &Keep) -> Result<(), DbError> {
    let now = (keep.clock)();
    let held = rows(
        tx,
        sql::SUDO_SESSION,
        params![keep.session.to_string(), key, now],
        |(held,): (bool,)| Ok(held),
    )?;
    if held != [true] {
        return Err(DbError::SudoEnded);
    }
    Ok(())
}

/// Revokes every session of user `key` but `keep`, inside `tx`: a stolen
/// session does not outlive the credential it was opened with. A `keep`
/// that is not the user's session in sudo mode refuses the change.
pub(crate) fn revoke_others(
    tx: &rusqlite::Connection,
    key: &str,
    keep: Option<Keep>,
) -> Result<(), DbError> {
    let kept = match keep {
        Some(keep) => {
            check_sudo(tx, key, &keep)?;
            Some(keep.session.to_string())
        }
        None => None,
    };
    tx.execute(sql::DELETE_SESSIONS_OF, params![key, kept])?;
    tx.execute(sql::DELETE_API_TOKENS_OF, [key])?;
    Ok(())
}

/// Appends one audit event inside `tx`.
pub(crate) fn audit(
    tx: &rusqlite::Connection,
    actor: &Actor,
    action: &str,
    target: &str,
    now: i64,
) -> Result<(), DbError> {
    let event = AuditEventId::generate().to_string();
    let row = params![event, now, actor.name, action, target, actor.source];
    tx.execute(sql::APPEND_AUDIT, row)?;
    Ok(())
}

/// Takes `proof` for `user` inside `tx`: whether it still holds, and
/// `password`, the hash the typed password was checked against, is still
/// the stored one. Only a passkey signs in without a password. A recovery code is spent (`user.recovery.use`) and a
/// TOTP step taken only here, by a compare-and-set.
fn take_proof(
    tx: &rusqlite::Connection,
    actor: &Actor,
    user: &User,
    password: Option<&PasswordHash>,
    proof: SignInProof,
    now: i64,
) -> Result<bool, DbError> {
    let key = user.id.to_string();
    // The password may have been set again while it was checked: the change
    // revoked every other session, and this one must not slip in after it.
    match password {
        Some(password) => {
            let current = one(
                tx,
                sql::PASSWORD_IS,
                params![key, password.as_bytes()],
                |(current,): (bool,)| Ok(current),
            )?;
            if current != Some(true) {
                return Ok(false);
            }
        }
        None if matches!(proof, SignInProof::Passkey { .. }) => {}
        None => return Ok(false),
    }
    Ok(match proof {
        // A second factor may have been added while the password was
        // checked: then the password alone no longer signs in.
        SignInProof::Password => !passkeys::second_factor(tx, &key)?,
        // Removed while its signature was checked, it no longer signs in.
        SignInProof::Passkey { id } => {
            rows(
                tx,
                sql::PASSKEY_OWNED,
                params![id.to_string(), key],
                |(owned,): (bool,)| Ok(owned),
            )? == [true]
        }
        SignInProof::TotpStep { serial, step } => match i64::try_from(step) {
            Ok(step) => tx.execute(sql::USE_TOTP_STEP, params![key, step, serial])? == 1,
            Err(_) => false,
        },
        SignInProof::Recovery { slot, hash } => {
            let spent = tx.execute(sql::USE_RECOVERY, params![key, slot, hash])? == 1;
            if spent {
                audit(tx, actor, "user.recovery.use", &user_target(user), now)?;
            }
            spent
        }
    })
}

impl Database {
    /// Creates a user with its password.
    ///
    /// # Errors
    ///
    /// [`DbError::Duplicate`] when the username is taken, and the errors of
    /// writing.
    pub async fn create_user(
        &self,
        actor: &Actor,
        username: &Username,
        role: Role,
        password: &PasswordHash,
    ) -> Result<User, DbError> {
        self.insert_user(actor, username, role, password, false)
            .await
    }

    /// Creates the first user, an owner, only while there is no user at
    /// all: the check and the insert are one transaction, so two tries at
    /// once make one owner. Root's emergency path (ADR 0009).
    ///
    /// # Errors
    ///
    /// [`DbError::Invalid`] once any user exists, and the errors of
    /// writing.
    pub async fn create_first_owner(
        &self,
        actor: &Actor,
        username: &Username,
        password: &PasswordHash,
    ) -> Result<User, DbError> {
        self.insert_user(actor, username, Role::Owner, password, true)
            .await
    }

    async fn insert_user(
        &self,
        actor: &Actor,
        username: &Username,
        role: Role,
        password: &PasswordHash,
        first: bool,
    ) -> Result<User, DbError> {
        let user = User {
            id: UserId::generate(),
            username: username.clone(),
            role,
            created_at_unix_ms: now_unix_ms(),
        };
        let (actor, hash) = (actor.clone(), password.as_bytes().to_vec());
        self.write(move |conn| {
            let now = user.created_at_unix_ms;
            change(conn, &actor, "user.create", now, |tx| {
                if first {
                    let some = DbError::Invalid {
                        what: "first owner",
                        rule: "only while there is no user",
                    };
                    refuse_if(tx, sql::ANY_USER, [], some)?;
                }
                let name = user.username.as_str();
                let taken = DbError::Duplicate { what: "username" };
                refuse_if(tx, sql::USERNAME_TAKEN, [name], taken)?;
                let id = user.id.to_string();
                tx.execute(sql::INSERT_USER, params![id, name, role.as_str(), now])?;
                let row = params![id, "password", hash, None::<i64>, now];
                tx.execute(sql::SET_CREDENTIAL, row)?;
                let target = user_target(&user);
                Ok((user, target))
            })
        })
        .await
    }

    /// The user with `id`.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`], [`DbError::Corrupt`] for a row that does not
    /// decode, and the errors of reading.
    pub async fn user(&self, id: UserId) -> Result<User, DbError> {
        self.read(move |conn| find_user(conn, id)).await
    }

    /// The user named `username`, if there is one.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] for a row that does not decode, and the errors
    /// of reading.
    pub async fn user_by_name(&self, username: &Username) -> Result<Option<User>, DbError> {
        let name = username.to_string();
        self.read(move |conn| one(conn, sql::USER_BY_NAME, [name], user))
            .await
    }

    /// The user named `name` and their password hash, in one read, so a
    /// sign-in costs the same whether the name is an account or not (or
    /// not even a username). The hash is `None` when it is missing or does
    /// not decode.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] for a user row that does not decode, and the
    /// errors of reading.
    pub async fn sign_in_record(
        &self,
        name: &str,
    ) -> Result<Option<(User, Option<PasswordHash>)>, DbError> {
        let name = name.to_owned();
        self.read(move |conn| {
            one(
                conn,
                sql::SIGN_IN,
                [name],
                |(id, username, role, created, hash): (
                    String,
                    String,
                    String,
                    i64,
                    Option<Vec<u8>>,
                )| {
                    let user = user((id, username, role, created))?;
                    let hash = hash.and_then(|bytes| PasswordHash::from_bytes(&bytes).ok());
                    Ok((user, hash))
                },
            )
        })
        .await
    }

    /// Damages a user's credentials as an editor outside Rakitra could, for
    /// other crates' tests: `kind`'s value becomes 49 zero bytes (a
    /// password hash of no version, a TOTP secret too short to open).
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub async fn damage_credential(&self, id: UserId, kind: &'static str) -> Result<(), DbError> {
        self.write(move |conn| {
            conn.execute_batch("PRAGMA ignore_check_constraints = ON")?;
            let changed = conn.execute(
                "UPDATE credentials SET value = zeroblob(49) WHERE user_id = ?1 AND kind = ?2",
                params![id.to_string(), kind],
            );
            conn.execute_batch("PRAGMA ignore_check_constraints = OFF")?;
            changed?;
            Ok(())
        })
        .await
    }

    /// Damages a user's row as an editor outside Rakitra could, for other
    /// crates' tests: its role becomes one Rakitra does not know, so the
    /// row no longer decodes.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub async fn damage_user(&self, id: UserId) -> Result<(), DbError> {
        self.write(move |conn| {
            conn.execute_batch("PRAGMA ignore_check_constraints = ON")?;
            let changed = conn.execute(
                "UPDATE users SET role = 'nobody' WHERE id = ?1",
                params![id.to_string()],
            );
            conn.execute_batch("PRAGMA ignore_check_constraints = OFF")?;
            changed?;
            Ok(())
        })
        .await
    }

    /// Every user, by username.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] for a row that does not decode, and the errors
    /// of reading.
    pub async fn users(&self) -> Result<Vec<User>, DbError> {
        self.read(|conn| rows(conn, sql::USERS, [], user)).await
    }

    /// Deletes a user and every credential of theirs. The last owner stays:
    /// without one nobody could sign in again.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown user, [`DbError::InUse`] for the
    /// last owner, and the errors of writing.
    pub async fn delete_user(&self, actor: &Actor, id: UserId) -> Result<(), DbError> {
        let (actor, now) = (actor.clone(), now_unix_ms());
        self.write(move |conn| {
            change(conn, &actor, "user.delete", now, |tx| {
                let user = find_user(tx, id)?;
                let key = id.to_string();
                let last = DbError::InUse {
                    what: "user",
                    by: "the last owner",
                };
                refuse_if(tx, sql::LAST_OWNER, [&key], last)?;
                tx.execute(sql::DELETE_SESSIONS_OF, params![key, None::<String>])?;
                tx.execute(sql::DELETE_CREDENTIALS, [&key])?;
                tx.execute(sql::DELETE_USER, [&key])?;
                Ok(((), user_target(&user)))
            })
        })
        .await
    }

    /// Completes a sign-in with `proof`, records it (`user.sign_in`) and
    /// opens `session`, in one transaction: a TOTP step or a recovery code
    /// is taken only with the sign-in it opens, never for one that fails
    /// afterwards. `password` is the hash the typed password was checked
    /// against. `None` means the proof no longer holds (the password set
    /// again since; TOTP turned on since, for a password alone; a step
    /// taken; a code spent; the user gone): the sign-in fails and nothing
    /// is written.
    ///
    /// The session comes from the actor's source. The user's sessions that
    /// are no longer good go first; when the user still has
    /// [`crate::MAX_SESSIONS_PER_USER`], the one used longest ago goes too.
    ///
    /// # Errors
    ///
    /// [`DbError::Invalid`] for a session that ends before it starts, or
    /// whose sudo window is outside it, and the errors of writing.
    pub async fn sign_in_with(
        &self,
        actor: &Actor,
        id: UserId,
        password: &PasswordHash,
        proof: SignInProof,
        session: NewSession,
    ) -> Result<Option<Session>, DbError> {
        self.open_proven(actor, id, Some(password.clone()), proof, session)
            .await
    }

    /// Signs in with `passkey` alone, as [`Self::sign_in_with`].
    ///
    /// # Errors
    ///
    /// Those of [`Self::sign_in_with`].
    pub async fn sign_in_with_passkey(
        &self,
        actor: &Actor,
        id: UserId,
        passkey: PasskeyId,
        session: NewSession,
    ) -> Result<Option<Session>, DbError> {
        let proof = SignInProof::Passkey { id: passkey };
        self.open_proven(actor, id, None, proof, session).await
    }

    async fn open_proven(
        &self,
        actor: &Actor,
        id: UserId,
        password: Option<PasswordHash>,
        proof: SignInProof,
        session: NewSession,
    ) -> Result<Option<Session>, DbError> {
        let actor = actor.clone();
        self.write(move |conn| {
            let tx = conn.transaction()?;
            // The audit log keeps the database's clock, like every other
            // event; the session keeps the caller's.
            let now = now_unix_ms();
            let Some(user) = one(&tx, sql::USER, [id.to_string()], user)? else {
                return Ok(None);
            };
            if !take_proof(&tx, &actor, &user, password.as_ref(), proof, now)? {
                return Ok(None);
            }
            audit(&tx, &actor, "user.sign_in", &user_target(&user), now)?;
            let opened = open_session(&tx, &user, &actor.source, &session)?;
            tx.commit()?;
            Ok(Some(opened))
        })
        .await
    }

    /// Re-authenticates a session with `password` and `proof`, as in
    /// [`Self::sign_in_with`] (`user.reauth`), and rotates
    /// it: the session continues under a new id and the token hashing to
    /// `to.token`, so a copy of the old token taken earlier never gains the
    /// sudo window. The window runs until `to.sudo_until_unix_ms`, though
    /// never past the session's end, and never ends sooner than it already
    /// did. `None` when the proof no longer holds, or the session is no
    /// longer good at `to.time` or is not `to.user`'s; nothing is written
    /// then. The caller acts with the returned session from then on: the
    /// old id is gone, so keeping it in, say, [`Database::revoke_sessions`]
    /// would revoke this one too.
    ///
    /// # Errors
    ///
    /// [`DbError::Invalid`] for a window that ends by `to.time` or by the
    /// session's start (a clock that went back), before any proof is
    /// taken, and the errors of writing.
    pub async fn reauth_with(
        &self,
        actor: &Actor,
        password: &PasswordHash,
        proof: SignInProof,
        to: Reauthentication,
    ) -> Result<Option<Session>, DbError> {
        self.raise(actor, Some(password.clone()), proof, to).await
    }

    /// Re-authenticates a session with `passkey` alone, as
    /// [`Self::reauth_with`].
    ///
    /// # Errors
    ///
    /// Those of [`Self::reauth_with`].
    pub async fn reauth_with_passkey(
        &self,
        actor: &Actor,
        passkey: PasskeyId,
        to: Reauthentication,
    ) -> Result<Option<Session>, DbError> {
        let proof = SignInProof::Passkey { id: passkey };
        self.raise(actor, None, proof, to).await
    }

    async fn raise(
        &self,
        actor: &Actor,
        password: Option<PasswordHash>,
        proof: SignInProof,
        to: Reauthentication,
    ) -> Result<Option<Session>, DbError> {
        let Reauthentication {
            user,
            session,
            time,
            sudo_until_unix_ms,
            token,
        } = to;
        if sudo_until_unix_ms <= time.now_unix_ms {
            return Err(DbError::Invalid {
                what: "sudo window",
                rule: "must end after now",
            });
        }
        let actor = actor.clone();
        self.write(move |conn| {
            let tx = conn.transaction()?;
            let found = find_session(&tx, session, time)?;
            let Some(found) = found.filter(|found| found.user.id == user) else {
                return Ok(None);
            };
            let sudo = found
                .sudo_until_unix_ms
                .map_or(sudo_until_unix_ms, |open| open.max(sudo_until_unix_ms))
                .min(found.expires_at_unix_ms);
            if sudo <= found.created_at_unix_ms {
                return Err(DbError::Invalid {
                    what: "sudo window",
                    rule: "must end after the session began",
                });
            }
            // The audit log keeps the database's clock; the session, the
            // caller's.
            let at = now_unix_ms();
            if !take_proof(&tx, &actor, &found.user, password.as_ref(), proof, at)? {
                return Ok(None);
            }
            audit(&tx, &actor, "user.reauth", &user_target(&found.user), at)?;
            let rotated = Session {
                id: SessionId::generate(),
                last_seen_at_unix_ms: found.last_seen_at_unix_ms.max(time.now_unix_ms),
                sudo_until_unix_ms: Some(sudo),
                ..found
            };
            let user = rotated.user.id.to_string();
            tx.execute(sql::DELETE_SESSION, [session.to_string(), user.clone()])?;
            tx.execute(
                sql::INSERT_ROTATED_SESSION,
                params![
                    rotated.id.to_string(),
                    user,
                    token.as_bytes().as_slice(),
                    rotated.created_at_unix_ms,
                    rotated.last_seen_at_unix_ms,
                    rotated.expires_at_unix_ms,
                    sudo,
                    rotated.source,
                    rotated.user_agent.as_ref().map(UserAgent::as_str),
                ],
            )?;
            tx.commit()?;
            Ok(Some(rotated))
        })
        .await
    }

    /// A user's password hash.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown user or one without a password,
    /// [`DbError::Corrupt`] for stored bytes that are not a hash, and the
    /// errors of reading.
    pub async fn password_hash(&self, id: UserId) -> Result<PasswordHash, DbError> {
        let key = id.to_string();
        let stored = self
            .read(move |conn| {
                find(
                    conn,
                    sql::CREDENTIAL,
                    params![key, "password"],
                    |(value, _, _): (Vec<u8>, Option<i64>, Option<i64>)| Ok(value),
                    "password",
                )
            })
            .await?;
        PasswordHash::from_bytes(&stored).map_err(|_| DbError::Corrupt {
            what: "password hash",
        })
    }

    /// Replaces a user's password and revokes every session of theirs but
    /// `keep` (the one changing it), in one transaction: a stolen session
    /// does not outlive the password it was opened with.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown user, [`DbError::SudoEnded`] for
    /// a `keep` no longer in sudo mode, and the errors of writing.
    pub async fn set_password(
        &self,
        actor: &Actor,
        id: UserId,
        password: &PasswordHash,
        keep: Option<Keep>,
    ) -> Result<(), DbError> {
        let (actor, now) = (actor.clone(), now_unix_ms());
        let hash = password.as_bytes().to_vec();
        debug_assert_eq!(hash.len(), PASSWORD_HASH_LEN);
        self.write(move |conn| {
            change(conn, &actor, "user.password", now, |tx| {
                let user = find_user(tx, id)?;
                let row = params![id.to_string(), "password", hash, None::<i64>, now];
                tx.execute(sql::SET_CREDENTIAL, row)?;
                // Set by someone else: a passkey signs in without the
                // password, so it goes too.
                if keep.is_none() {
                    tx.execute(sql::DELETE_PASSKEYS_OF, [id.to_string()])?;
                }
                revoke_others(tx, &id.to_string(), keep)?;
                Ok(((), user_target(&user)))
            })
        })
        .await
    }

    /// Sets a user's TOTP secret, sealed with the keyring's active key,
    /// replacing any earlier one. `confirmed` is the step of the code that
    /// confirmed the secret, if one did: it counts as taken, so that code
    /// cannot be used again to sign in. Every session of the user's but
    /// `keep` is revoked in the same transaction.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown user, [`DbError::Invalid`] for
    /// a step above 63 bits, [`DbError::Crypto`] when sealing fails,
    /// [`DbError::SudoEnded`] for a `keep` no longer in sudo mode, and the
    /// errors of writing.
    pub async fn set_totp(
        &self,
        actor: &Actor,
        keyring: &Keyring,
        id: UserId,
        secret: &TotpSecret,
        confirmed: Option<u64>,
        keep: Option<Keep>,
    ) -> Result<(), DbError> {
        let confirmed = confirmed.map(stored_as).transpose()?;
        let sealed = keyring.seal_totp(id, secret.expose_secret())?;
        let key_id = i64::from(keyring.active().get());
        let (actor, now) = (actor.clone(), now_unix_ms());
        self.write(move |conn| {
            change(conn, &actor, "user.totp.set", now, |tx| {
                let user = find_user(tx, id)?;
                let key = id.to_string();
                revoke_others(tx, &key, keep)?;
                tx.execute(sql::SET_TOTP, params![key, sealed, key_id, confirmed, now])?;
                Ok(((), user_target(&user)))
            })
        })
        .await
    }

    /// Turns TOTP on for a user from `keep`, one of their sessions: the
    /// secret of `confirmed`, with the step of the code that confirmed it
    /// (which counts as taken), and new recovery codes `hashes`, in one transaction
    /// (`user.recovery.set`, `user.totp.set`) that revokes every other
    /// session of theirs. Either both are stored or neither.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown user, [`DbError::Invalid`] for
    /// a step above 63 bits or two equal hashes, [`DbError::Crypto`] when
    /// sealing fails, [`DbError::SudoEnded`] for a `keep` no longer in sudo
    /// mode, and the errors of writing.
    pub async fn enroll_totp(
        &self,
        actor: &Actor,
        keyring: &Keyring,
        id: UserId,
        confirmed: (&TotpSecret, u64),
        hashes: &[RecoveryHash; RECOVERY_CODE_COUNT],
        keep: Keep,
    ) -> Result<(), DbError> {
        let (secret, step) = confirmed;
        let confirmed = stored_as(step)?;
        let hashes = distinct(hashes)?;
        let sealed = keyring.seal_totp(id, secret.expose_secret())?;
        let key_id = i64::from(keyring.active().get());
        let (actor, now) = (actor.clone(), now_unix_ms());
        self.write(move |conn| {
            change(conn, &actor, "user.totp.set", now, |tx| {
                let user = find_user(tx, id)?;
                let key = id.to_string();
                revoke_others(tx, &key, Some(keep))?;
                tx.execute(sql::SET_TOTP, params![key, sealed, key_id, confirmed, now])?;
                replace_recovery(tx, &key, &hashes, now)?;
                audit(tx, &actor, "user.recovery.set", &user_target(&user), now)?;
                Ok(((), user_target(&user)))
            })
        })
        .await
    }

    /// Removes a user's TOTP secret, and revokes every session of theirs
    /// but `keep`.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown user or one without TOTP,
    /// [`DbError::SecondFactorKept`] for an owner or admin's last factor
    /// while the panel is public, [`DbError::SudoEnded`] for a `keep` no
    /// longer in sudo mode, and the errors of writing.
    pub async fn remove_totp(
        &self,
        actor: &Actor,
        id: UserId,
        keep: Option<Keep>,
    ) -> Result<(), DbError> {
        let (actor, now) = (actor.clone(), now_unix_ms());
        self.write(move |conn| {
            change(conn, &actor, "user.totp.remove", now, |tx| {
                let user = find_user(tx, id)?;
                let key = id.to_string();
                revoke_others(tx, &key, keep)?;
                let had = has_panel_factor(tx, &key)?;
                let removed = tx.execute(sql::DELETE_KIND, params![key, "totp"])?;
                if removed == 0 {
                    return Err(DbError::NotFound {
                        what: "TOTP secret",
                    });
                }
                keep_panel_factor(tx, &key, had)?;
                Ok(((), user_target(&user)))
            })
        })
        .await
    }

    /// Removes a user's TOTP secret and recovery codes, whichever they
    /// have, and revokes every session of theirs
    /// (`user.second_factor.reset`): root's emergency path for a user who
    /// lost both, or whose secret no longer opens (ADR 0009). They enroll
    /// again after signing in.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown user, and the errors of
    /// writing.
    pub async fn reset_second_factor(&self, actor: &Actor, id: UserId) -> Result<(), DbError> {
        let (actor, now) = (actor.clone(), now_unix_ms());
        self.write(move |conn| {
            change(conn, &actor, "user.second_factor.reset", now, |tx| {
                let user = find_user(tx, id)?;
                let key = id.to_string();
                tx.execute(sql::DELETE_KIND, params![key, "totp"])?;
                tx.execute(sql::DELETE_KIND, params![key, "recovery"])?;
                tx.execute(sql::DELETE_PASSKEYS_OF, [&key])?;
                revoke_others(tx, &key, None)?;
                Ok(((), user_target(&user)))
            })
        })
        .await
    }

    /// A user's TOTP secret, opened, and the last step taken; `None` when
    /// they have none.
    ///
    /// # Errors
    ///
    /// [`DbError::Crypto`] when the secret does not open (its key is not
    /// held, or it was changed), [`DbError::Corrupt`] for a row that does
    /// not decode, and the errors of reading.
    pub async fn totp(&self, keyring: &Keyring, id: UserId) -> Result<Option<Totp>, DbError> {
        let key = id.to_string();
        let stored = self
            .read(move |conn| {
                one(
                    conn,
                    sql::CREDENTIAL,
                    params![key, "totp"],
                    |(value, serial, step): (Vec<u8>, Option<i64>, Option<i64>)| {
                        let serial = serial.ok_or(DbError::Corrupt {
                            what: "TOTP serial",
                        })?;
                        Ok((value, serial, stored_step(step)?))
                    },
                )
            })
            .await?;
        let Some((sealed, serial, last_step)) = stored else {
            return Ok(None);
        };
        let opened = keyring.open_totp(id, &sealed)?;
        let secret =
            TotpSecret::from_bytes(opened.expose_secret()).map_err(|_| DbError::Corrupt {
                what: "TOTP secret",
            })?;
        Ok(Some(Totp {
            secret,
            last_step,
            serial,
        }))
    }

    /// Whether a user has a TOTP secret, without opening it.
    ///
    /// # Errors
    ///
    /// The errors of reading.
    pub async fn has_totp(&self, id: UserId) -> Result<bool, DbError> {
        let key = id.to_string();
        self.read(move |conn| {
            one(
                conn,
                sql::CREDENTIAL,
                params![key, "totp"],
                |(_, _, _): (Vec<u8>, Option<i64>, Option<i64>)| Ok(()),
            )
        })
        .await
        .map(|found| found.is_some())
    }

    /// Takes TOTP step `step` for a user, if it is later than the last one
    /// taken and the stored secret is still the one in `totp`, the one the
    /// code was checked against. `false` means the step was taken already,
    /// the secret was replaced or removed meanwhile, or the step cannot be
    /// stored. Only tests take a step on its own: a sign-in takes it with
    /// [`Database::sign_in_with`], so a step is never spent on a sign-in
    /// that fails afterwards.
    ///
    /// # Errors
    ///
    /// The errors of writing.
    #[cfg(test)]
    pub(crate) async fn use_totp_step(
        &self,
        id: UserId,
        totp: &Totp,
        step: u64,
    ) -> Result<bool, DbError> {
        // A step is a Unix time over 30: far below i64::MAX. One that is
        // not would lock the secret out for good if stored.
        let Ok(step) = i64::try_from(step) else {
            return Ok(false);
        };
        let serial = totp.serial;
        self.write(move |conn| {
            let row = params![id.to_string(), step, serial];
            let changed = conn.execute(sql::USE_TOTP_STEP, row)?;
            Ok(changed == 1)
        })
        .await
    }

    /// Replaces a user's recovery codes with `hashes`, which must all
    /// differ: one code in two slots could be spent twice. Every session of
    /// the user's but `keep` is revoked in the same transaction.
    ///
    /// # Errors
    ///
    /// [`DbError::Invalid`] for two equal hashes, [`DbError::NotFound`] for
    /// an unknown user, [`DbError::SudoEnded`] for a
    /// `keep` no longer in sudo mode, and the errors of writing.
    pub async fn set_recovery_codes(
        &self,
        actor: &Actor,
        id: UserId,
        hashes: &[RecoveryHash; RECOVERY_CODE_COUNT],
        keep: Option<Keep>,
    ) -> Result<(), DbError> {
        self.store_recovery(actor, id, hashes, keep, false).await
    }

    /// Replaces the recovery codes of a user with a second factor from `keep`, one of
    /// their sessions, as [`Database::set_recovery_codes`] does. Recovery
    /// codes stand in for a second factor, so a user without one gets none; the
    /// check is in the same transaction, so a factor removed meanwhile
    /// leaves no codes behind.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown user or one without a second
    /// factor, and those of [`Database::set_recovery_codes`].
    pub async fn renew_recovery_codes(
        &self,
        actor: &Actor,
        id: UserId,
        hashes: &[RecoveryHash; RECOVERY_CODE_COUNT],
        keep: Keep,
    ) -> Result<(), DbError> {
        self.store_recovery(actor, id, hashes, Some(keep), true)
            .await
    }

    /// Stores `hashes` as a user's recovery codes, if they have a factor when
    /// `with_factor`.
    async fn store_recovery(
        &self,
        actor: &Actor,
        id: UserId,
        hashes: &[RecoveryHash; RECOVERY_CODE_COUNT],
        keep: Option<Keep>,
        with_factor: bool,
    ) -> Result<(), DbError> {
        let (actor, now) = (actor.clone(), now_unix_ms());
        let hashes = distinct(hashes)?;
        self.write(move |conn| {
            change(conn, &actor, "user.recovery.set", now, |tx| {
                let user = find_user(tx, id)?;
                let key = id.to_string();
                revoke_others(tx, &key, keep)?;
                if with_factor && !passkeys::second_factor(tx, &key)? {
                    return Err(DbError::NotFound {
                        what: "second factor",
                    });
                }
                replace_recovery(tx, &key, &hashes, now)?;
                Ok(((), user_target(&user)))
            })
        })
        .await
    }

    /// A user's recovery codes left, by slot.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] for a row that does not decode, and the errors
    /// of reading.
    pub async fn recovery_codes(&self, id: UserId) -> Result<Vec<StoredRecoveryCode>, DbError> {
        let key = id.to_string();
        self.read(move |conn| {
            rows(
                conn,
                sql::RECOVERY_CODES,
                [key],
                |(slot, value): (i64, Vec<u8>)| {
                    let corrupt = || DbError::Corrupt {
                        what: "recovery code",
                    };
                    let slot = u8::try_from(slot).map_err(|_| corrupt())?;
                    let hash = <[u8; 32]>::try_from(value).map_err(|_| corrupt())?;
                    Ok(StoredRecoveryCode {
                        slot,
                        hash: RecoveryHash::from_bytes(hash),
                    })
                },
            )
        })
        .await
    }

    /// Spends the recovery code in `slot` if it is still `hash`, recording
    /// the use in the audit log. `false` means it was spent already, or the
    /// user is gone: the sign-in fails, as for a TOTP step.
    ///
    /// # Errors
    ///
    /// The errors of writing.
    pub async fn use_recovery_code(
        &self,
        actor: &Actor,
        id: UserId,
        slot: u8,
        hash: &RecoveryHash,
    ) -> Result<bool, DbError> {
        let (actor, now, hash) = (actor.clone(), now_unix_ms(), *hash.as_bytes());
        self.write(move |conn| {
            let tx = conn.transaction()?;
            let Some(user) = one(&tx, sql::USER, [id.to_string()], user)? else {
                return Ok(false);
            };
            let key = id.to_string();
            let spent = tx.execute(sql::USE_RECOVERY, params![key, slot, hash])?;
            if spent == 1 {
                let event = AuditEventId::generate().to_string();
                let row = params![
                    event,
                    now,
                    actor.name,
                    "user.recovery.use",
                    user_target(&user),
                    actor.source
                ];
                tx.execute(sql::APPEND_AUDIT, row)?;
            }
            tx.commit()?;
            Ok(spent == 1)
        })
        .await
    }

    /// How many TOTP secrets each key seals, lowest key id first.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] for a key id that does not decode, and the
    /// errors of reading.
    pub async fn totp_key_counts(&self) -> Result<Vec<(KeyId, u64)>, DbError> {
        self.read(|conn| {
            rows(
                conn,
                sql::TOTP_KEY_COUNTS,
                [],
                |(key_id, count): (i64, i64)| Ok((stored_key_id(key_id)?, count.unsigned_abs())),
            )
        })
        .await
    }

    /// How many users have a TOTP secret sealed with `key` and no recovery
    /// code left: they cannot sign in if that key is lost.
    ///
    /// # Errors
    ///
    /// The errors of reading.
    pub async fn totp_users_without_recovery(&self, key: KeyId) -> Result<u64, DbError> {
        let key = i64::from(key.get());
        self.read(move |conn| {
            rows(
                conn,
                sql::TOTP_WITHOUT_RECOVERY,
                [key],
                |(count,): (i64,)| Ok(count.unsigned_abs()),
            )
        })
        .await
        .map(|counts| counts.into_iter().sum())
    }

    /// The keys, lowest id first, that open none of up to three TOTP
    /// secrets sealed with them, as [`Self::env_keys_that_fail`] does for
    /// env vars.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] for a key id out of range, and the errors of
    /// reading. A row whose user id does not decode counts as one that
    /// does not open.
    pub async fn totp_keys_that_fail(&self, keyring: &Keyring) -> Result<Vec<KeyId>, DbError> {
        let samples = self
            .read(|conn| {
                rows(
                    conn,
                    sql::TOTP_KEY_SAMPLES,
                    [],
                    |(user, key_id, value): (String, i64, Vec<u8>)| {
                        Ok((stored_key_id(key_id)?, user, value))
                    },
                )
            })
            .await?;
        let mut keys: Vec<(KeyId, bool)> = Vec::new();
        for (key, user, sealed) in samples {
            let opened = user
                .parse::<UserId>()
                .is_ok_and(|user| keyring.open_totp(user, &sealed).is_ok());
            match keys.last_mut() {
                Some((last, any)) if *last == key => *any |= opened,
                _ => keys.push((key, opened)),
            }
        }
        Ok(keys
            .into_iter()
            .filter_map(|(key, any)| (!any).then_some(key))
            .collect())
    }

    /// Re-seals with the keyring's active key every TOTP secret sealed with
    /// another key, in batches of 100, each one transaction with a
    /// `user.totp.rekey` event (actor `rakitrad`, source `rotation`). A
    /// secret that does not open is left as it is and counted in
    /// [`Rekeyed::unopened`]; one set again meanwhile is not overwritten.
    ///
    /// # Errors
    ///
    /// [`DbError::Crypto`] when a secret cannot be sealed again, and the
    /// errors of reading and writing; batches already done stay done.
    pub async fn rekey_totp(&self, keyring: &Keyring) -> Result<Rekeyed, DbError> {
        self.rekey_totp_in(keyring, REKEY_BATCH, MAX_REKEY_BATCHES)
            .await
    }

    /// [`Self::rekey_totp`] with batches of `batch` rows, at most
    /// `max_batches` of them.
    pub(crate) async fn rekey_totp_in(
        &self,
        keyring: &Keyring,
        batch: i64,
        max_batches: usize,
    ) -> Result<Rekeyed, DbError> {
        let active = keyring.active();
        let (mut resealed, mut unopened): (usize, usize) = (0, 0);
        let mut after = String::new();
        for _ in 0..max_batches {
            let cursor = after.clone();
            let found = self
                .read(move |conn| {
                    rows(
                        conn,
                        sql::TOTP_STALE,
                        params![active.get(), cursor, batch],
                        |(user, value): (String, Vec<u8>)| Ok((user, value)),
                    )
                })
                .await?;
            let Some((last, _)) = found.last() else {
                return Ok(Rekeyed {
                    resealed,
                    unopened,
                    complete: true,
                });
            };
            after.clone_from(last);
            let mut resealing = Vec::with_capacity(found.len());
            for (user, old) in found {
                let opened = user
                    .parse::<UserId>()
                    .ok()
                    .and_then(|id| Some((id, keyring.open_totp(id, &old).ok()?)));
                let Some((id, secret)) = opened else {
                    unopened = unopened.saturating_add(1);
                    continue;
                };
                let new = keyring.seal_totp(id, secret.expose_secret())?;
                resealing.push((user, old, new));
            }
            if resealing.is_empty() {
                continue;
            }
            let now = now_unix_ms();
            let changed = self
                .write(move |conn| {
                    let tx = conn.transaction()?;
                    let changed = resealing
                        .iter()
                        .map(|(user, old, new)| {
                            tx.execute(sql::REKEY_TOTP, params![user, old, active.get(), new])
                        })
                        .sum::<Result<usize, _>>()?;
                    if changed != 0 {
                        let id = AuditEventId::generate().to_string();
                        let target = format!("{changed} TOTP secrets to key {active}");
                        let event =
                            params![id, now, "rakitrad", "user.totp.rekey", target, "rotation"];
                        tx.execute(sql::APPEND_AUDIT, event)?;
                    }
                    tx.commit()?;
                    Ok(changed)
                })
                .await?;
            resealed = resealed.saturating_add(changed);
        }
        let left = self
            .read(move |conn| {
                rows(
                    conn,
                    sql::TOTP_STALE,
                    params![active.get(), after, 1],
                    |(user, _): (String, Vec<u8>)| Ok(user),
                )
            })
            .await?;
        Ok(Rekeyed {
            resealed,
            unopened,
            complete: left.is_empty(),
        })
    }
}
