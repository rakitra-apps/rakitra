//! Server-side sessions (migration 0006, step 2.2).
//!
//! A session is stored by the hash of its token ([`SessionTokenHash`]),
//! never the token. It is good while the time is before its absolute
//! expiry and within the idle timeout of its last use; the caller passes
//! both the time and the idle timeout ([`SessionTime`]), so the policy
//! lives in `rakitrad` and tests can move the clock. A session that is no
//! longer good is never returned, even before [`Database::purge_sessions`]
//! deletes it.
//!
//! A session is created with the sign-in that opens it, in one transaction
//! ([`Database::sign_in_with`]). Revoking one, all of a user's, or one's
//! own (signing out) is audited; dropping the oldest when a user signs in
//! a 17th time, and purging expired ones, are not, since no one decided
//! them.

use std::sync::Arc;

use rakitra_auth::SessionTokenHash;
use rakitra_core::{SessionId, UserId};
use rusqlite::params;

use crate::accounts::{User, find_user, user, user_target};
use crate::model::Actor;
use crate::repository::{change, one, rows};
use crate::workload::{parse, target};
use crate::{Database, DbError, sql};

/// The most sessions a user has at once. Signing in once more drops the
/// one used longest ago. Migration 0006's trigger holds the same number; a
/// test keeps the two equal, and changing it takes a new migration.
pub const MAX_SESSIONS_PER_USER: usize = 16;

/// A session's last use is written at most once in this many milliseconds,
/// so reading with a session does not write on every request.
pub const TOUCH_EVERY_MS: i64 = 60_000;

/// The time a session is checked at, and the idle timeout it is checked
/// against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionTime {
    /// Now, in Unix milliseconds.
    pub now_unix_ms: i64,
    /// How long a session may go unused, in milliseconds.
    pub idle_timeout_ms: i64,
}

/// A clock: now, in Unix milliseconds.
pub type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

/// A session in sudo mode by `clock`, read inside the transaction that
/// needs it: one an actor acts through ([`Actor::in_sudo`]), or the one a
/// user changes their own credentials from. That change keeps it, revokes
/// the user's other sessions, and goes through only if, when it is
/// written, the session is still theirs and in sudo mode: a change that
/// waited (for its body, for Argon2id, or for the writer) past sudo mode,
/// or whose session another change revoked meanwhile, is refused with
/// [`DbError::SudoEnded`].
#[derive(Clone)]
pub struct Keep {
    /// The session.
    pub session: SessionId,
    /// The clock sudo mode was set by.
    pub clock: Clock,
}

impl std::fmt::Debug for Keep {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Keep")
            .field("session", &self.session)
            .finish_non_exhaustive()
    }
}

/// A client's `User-Agent`, kept to tell sessions apart in a list: printable
/// ASCII, at most [`UserAgent::MAX_LEN`] bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserAgent(String);

impl UserAgent {
    /// The most bytes kept.
    pub const MAX_LEN: usize = 256;

    /// `text` made storable: every character outside printable ASCII
    /// becomes `?`, and it is cut to [`Self::MAX_LEN`] characters. `None`
    /// for an empty `text`.
    #[must_use]
    pub fn lossy(text: &str) -> Option<Self> {
        let kept: String = text
            .chars()
            .take(Self::MAX_LEN)
            .map(|c| {
                if c == ' ' || c.is_ascii_graphic() {
                    c
                } else {
                    '?'
                }
            })
            .collect();
        (!kept.is_empty()).then_some(Self(kept))
    }

    /// The text kept.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A session to re-authenticate and rotate ([`Database::reauth_with`]).
#[derive(Debug, Clone, Copy)]
pub struct Reauthentication {
    /// The account the proof was checked for; the session must be its.
    pub user: UserId,
    /// The session.
    pub session: SessionId,
    /// When, and the idle timeout the session must still be within.
    pub time: SessionTime,
    /// The end of the sudo window asked for.
    pub sudo_until_unix_ms: i64,
    /// The hash of the rotated session's token.
    pub token: SessionTokenHash,
}

/// A session to open with a sign-in.
#[derive(Debug, Clone)]
pub struct NewSession {
    /// The hash of its token.
    pub token: SessionTokenHash,
    /// When it starts, in Unix milliseconds.
    pub at_unix_ms: i64,
    /// When it ends however much it is used (the absolute timeout).
    pub expires_at_unix_ms: i64,
    /// The idle timeout the user's other sessions are checked against: the
    /// ones no longer good go before any good one is dropped for room.
    pub idle_timeout_ms: i64,
    /// The end of its sudo window, if it opens with one: a fresh sign-in
    /// counts as having just re-authenticated.
    pub sudo_until_unix_ms: Option<i64>,
    /// The client's `User-Agent`, if it sent one.
    pub user_agent: Option<UserAgent>,
}

impl NewSession {
    /// Whether its times fit: it ends after it starts, and its sudo window
    /// too, though not after the session; and the idle timeout is above
    /// zero, or it would count every other session as ended.
    fn holds(&self) -> bool {
        self.idle_timeout_ms > 0
            && self.expires_at_unix_ms > self.at_unix_ms
            && self
                .sudo_until_unix_ms
                .is_none_or(|until| until > self.at_unix_ms && until <= self.expires_at_unix_ms)
    }
}

/// A session that is still good, with its user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    /// Its id, to list and revoke it.
    pub id: SessionId,
    /// Whose it is.
    pub user: User,
    /// When it started, in Unix milliseconds.
    pub created_at_unix_ms: i64,
    /// When it was last used, to within [`TOUCH_EVERY_MS`].
    pub last_seen_at_unix_ms: i64,
    /// When it ends however much it is used.
    pub expires_at_unix_ms: i64,
    /// The end of its sudo window, if it had one.
    pub sudo_until_unix_ms: Option<i64>,
    /// Where it signed in from.
    pub source: String,
    /// The client's `User-Agent` at sign-in.
    pub user_agent: Option<UserAgent>,
}

impl Session {
    /// Whether sensitive actions are allowed at `now_unix_ms`: within the
    /// sudo window of a recent sign-in or re-authentication.
    #[must_use]
    pub fn in_sudo(&self, now_unix_ms: i64) -> bool {
        self.sudo_until_unix_ms
            .is_some_and(|until| now_unix_ms < until)
    }
}

/// The columns of [`sql::SESSION`] and its siblings.
type SessionRow = (
    String,
    String,
    String,
    String,
    i64,
    i64,
    i64,
    i64,
    Option<i64>,
    String,
    Option<String>,
);

/// Decodes a stored session.
fn session(
    (id, user_id, username, role, user_created, created, seen, expires, sudo, source, agent): SessionRow,
) -> Result<Session, DbError> {
    let user_agent = match agent {
        Some(text) => Some(
            UserAgent::lossy(&text)
                .filter(|kept| kept.0 == text)
                .ok_or(DbError::Corrupt {
                    what: "session user agent",
                })?,
        ),
        None => None,
    };
    Ok(Session {
        id: parse(&id, "session id")?,
        user: user((user_id, username, role, user_created))?,
        created_at_unix_ms: created,
        last_seen_at_unix_ms: seen,
        expires_at_unix_ms: expires,
        sudo_until_unix_ms: sudo,
        source,
        user_agent,
    })
}

/// The good session `id`, if any.
pub(crate) fn find_session(
    conn: &rusqlite::Connection,
    id: SessionId,
    time: SessionTime,
) -> Result<Option<Session>, DbError> {
    let at = params![id.to_string(), time.now_unix_ms, time.idle_timeout_ms];
    one(conn, sql::SESSION, at, session)
}

/// Stores `new` for `user` from `source`, first dropping the user's sessions
/// that are no longer good, then those used longest ago, so the user keeps
/// at most [`MAX_SESSIONS_PER_USER`].
pub(crate) fn open_session(
    tx: &rusqlite::Connection,
    user: &User,
    source: &str,
    new: &NewSession,
) -> Result<Session, DbError> {
    if !new.holds() {
        return Err(DbError::Invalid {
            what: "session",
            rule: "must end after it starts, with any sudo window inside it and an idle timeout",
        });
    }
    let key = user.id.to_string();
    let dead = params![key, new.at_unix_ms, new.idle_timeout_ms];
    tx.execute(sql::DELETE_DEAD_SESSIONS_OF, dead)?;
    let keep = i64::try_from(MAX_SESSIONS_PER_USER.saturating_sub(1)).unwrap_or(i64::MAX);
    tx.execute(sql::EVICT_SESSIONS, params![key, keep])?;
    let created = Session {
        id: SessionId::generate(),
        user: user.clone(),
        created_at_unix_ms: new.at_unix_ms,
        last_seen_at_unix_ms: new.at_unix_ms,
        expires_at_unix_ms: new.expires_at_unix_ms,
        sudo_until_unix_ms: new.sudo_until_unix_ms,
        source: source.to_owned(),
        user_agent: new.user_agent.clone(),
    };
    tx.execute(
        sql::INSERT_SESSION,
        params![
            created.id.to_string(),
            key,
            new.token.as_bytes().as_slice(),
            new.at_unix_ms,
            new.expires_at_unix_ms,
            new.sudo_until_unix_ms,
            source,
            new.user_agent.as_ref().map(UserAgent::as_str),
        ],
    )?;
    Ok(created)
}

/// The audit target of a session: `username (session id)`.
fn session_target(user: &User, id: SessionId) -> String {
    target(user.username.as_str(), &id)
}

impl Database {
    /// The session whose token hashes to `token`, if it is still good at
    /// `time`. Its last use moves to now when it is [`TOUCH_EVERY_MS`] or
    /// more behind.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] for a row that does not decode, and the errors
    /// of reading and writing.
    pub async fn session(
        &self,
        token: SessionTokenHash,
        time: SessionTime,
    ) -> Result<Option<Session>, DbError> {
        let Some(found) = self.session_without_use(token, time).await? else {
            return Ok(None);
        };
        if time.now_unix_ms.saturating_sub(found.last_seen_at_unix_ms) < TOUCH_EVERY_MS {
            return Ok(Some(found));
        }
        // Read again on the writer: a session revoked since is gone.
        self.write(move |conn| {
            let id = found.id.to_string();
            let at = params![id, time.now_unix_ms, time.idle_timeout_ms];
            conn.execute(sql::TOUCH_SESSION, at)?;
            find_session(conn, found.id, time)
        })
        .await
    }

    /// The session whose token hashes to `token`, if it is still good at
    /// `time`, without recording a use: for an answer that runs on after
    /// its request, such as a log stream, which must end when the session
    /// idles out rather than keep it going.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] for a row that does not decode, and the errors
    /// of reading.
    pub async fn session_without_use(
        &self,
        token: SessionTokenHash,
        time: SessionTime,
    ) -> Result<Option<Session>, DbError> {
        self.read(move |conn| {
            let at = params![
                token.as_bytes().as_slice(),
                time.now_unix_ms,
                time.idle_timeout_ms
            ];
            one(conn, sql::SESSION_BY_TOKEN, at, session)
        })
        .await
    }

    /// `user`'s sessions still good at `time`, the one used last first.
    ///
    /// # Errors
    ///
    /// [`DbError::Corrupt`] for a row that does not decode, and the errors
    /// of reading.
    pub async fn sessions(&self, user: UserId, time: SessionTime) -> Result<Vec<Session>, DbError> {
        self.read(move |conn| {
            let at = params![user.to_string(), time.now_unix_ms, time.idle_timeout_ms];
            rows(conn, sql::SESSIONS_OF, at, session)
        })
        .await
    }

    /// Revokes `user`'s session `id` (`session.revoke`), if it is still good
    /// at `time`.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown user, or a session that is not
    /// theirs or no longer good, and the errors of writing.
    pub async fn revoke_session(
        &self,
        actor: &Actor,
        user: UserId,
        id: SessionId,
        time: SessionTime,
    ) -> Result<(), DbError> {
        let actor = actor.clone();
        self.write(move |conn| {
            change(conn, &actor, "session.revoke", time.now_unix_ms, |tx| {
                let owner = find_user(tx, user)?;
                let row = params![
                    id.to_string(),
                    user.to_string(),
                    time.now_unix_ms,
                    time.idle_timeout_ms
                ];
                let gone = tx.execute(sql::DELETE_GOOD_SESSION, row)?;
                if gone == 0 {
                    return Err(DbError::NotFound { what: "session" });
                }
                Ok(((), session_target(&owner, id)))
            })
        })
        .await
    }

    /// Revokes every session of `user` but `keep` (`session.revoke_all`),
    /// and returns how many went.
    ///
    /// # Errors
    ///
    /// [`DbError::NotFound`] for an unknown user, and the errors of
    /// writing.
    pub async fn revoke_sessions(
        &self,
        actor: &Actor,
        user: UserId,
        keep: Option<SessionId>,
        now_unix_ms: i64,
    ) -> Result<usize, DbError> {
        let actor = actor.clone();
        self.write(move |conn| {
            change(conn, &actor, "session.revoke_all", now_unix_ms, |tx| {
                let owner = find_user(tx, user)?;
                let keep = keep.map(|id| id.to_string());
                let gone = tx.execute(sql::DELETE_SESSIONS_OF, params![user.to_string(), keep])?;
                tx.execute(sql::DELETE_API_TOKENS_OF, [user.to_string()])?;
                Ok((gone, user_target(&owner)))
            })
        })
        .await
    }

    /// Ends `session` at its user's request (`user.sign_out`). `false` when
    /// it was gone already; nothing is audited then.
    ///
    /// # Errors
    ///
    /// The errors of writing.
    pub async fn sign_out(
        &self,
        actor: &Actor,
        session: &Session,
        now_unix_ms: i64,
    ) -> Result<bool, DbError> {
        let (actor, id, owner) = (actor.clone(), session.id, session.user.clone());
        self.write(move |conn| {
            let gone = change(conn, &actor, "user.sign_out", now_unix_ms, |tx| {
                let key = [id.to_string(), owner.id.to_string()];
                match tx.execute(sql::DELETE_SESSION, key)? {
                    0 => Err(DbError::NotFound { what: "session" }),
                    _ => Ok(((), user_target(&owner))),
                }
            });
            match gone {
                Ok(()) => Ok(true),
                Err(DbError::NotFound { .. }) => Ok(false),
                Err(error) => Err(error),
            }
        })
        .await
    }

    /// Deletes every session no longer good at `time`, and returns how
    /// many went.
    ///
    /// # Errors
    ///
    /// The errors of writing.
    pub async fn purge_sessions(&self, time: SessionTime) -> Result<usize, DbError> {
        self.write(move |conn| {
            let at = params![time.now_unix_ms, time.idle_timeout_ms];
            Ok(conn.execute(sql::PURGE_SESSIONS, at)?)
        })
        .await
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn a_user_agent_keeps_printable_ascii_only() {
        let kept = |text: &str| UserAgent::lossy(text).map(|agent| agent.0);

        assert_eq!(kept("curl/8.5.0").as_deref(), Some("curl/8.5.0"));
        assert_eq!(kept("a b~").as_deref(), Some("a b~"));
        assert_eq!(kept("é\n\t\u{7f}x").as_deref(), Some("????x"));
        assert_eq!(kept(""), None);
        let long = "x".repeat(300);
        assert_eq!(kept(&long).map(|text| text.len()), Some(256));
        let wide = "é".repeat(300);
        assert_eq!(kept(&wide).map(|text| text.len()), Some(256));
        assert_eq!(UserAgent::lossy("ua").unwrap().as_str(), "ua");
    }

    #[test]
    fn a_new_session_must_end_after_it_starts() {
        let new = |expires, sudo| NewSession {
            token: SessionTokenHash::from_bytes([0; 32]),
            at_unix_ms: 100,
            expires_at_unix_ms: expires,
            idle_timeout_ms: 1,
            sudo_until_unix_ms: sudo,
            user_agent: None,
        };

        assert!(new(101, None).holds());
        let idle = |idle_timeout_ms| NewSession {
            idle_timeout_ms,
            ..new(200, None)
        };
        assert!(!idle(0).holds());
        assert!(!idle(-1).holds());
        assert!(new(200, Some(101)).holds());
        assert!(new(200, Some(200)).holds());
        assert!(!new(100, None).holds());
        assert!(!new(99, None).holds());
        assert!(!new(200, Some(100)).holds());
        assert!(!new(200, Some(201)).holds());
    }
}
