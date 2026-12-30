//! Passkeys (ADR 0060): the relying party of each socket, the challenges
//! that wait for an answer, and what an answer proves.

use std::cmp::Reverse;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};

use rakitra_core::{PasskeyId, RequestId, SessionId, UserId};
use rakitra_db::{Database, DbError, PasskeyRecord};
use serde_json::Value;
use tracing::warn;
use webauthn_rs::prelude::{
    DiscoverableAuthentication, Passkey, PasskeyRegistration, PublicKeyCredential,
    RegisterPublicKeyCredential, RequestChallengeResponse, Url, Uuid, WebauthnError,
};
use webauthn_rs::{Webauthn, WebauthnBuilder};

use crate::throttle::source_key;

/// How long a challenge waits for its answer.
pub(crate) const CHALLENGE_TIMEOUT_MS: i64 = 5 * 60 * 1000;

/// The most challenges one source waits on; a source is what the login
/// throttle counts as one, an IPv6 /64 for one.
const MAX_PER_SOURCE: usize = 8;

/// The most challenges the server waits on.
const MAX_CHALLENGES: usize = 256;

/// The relying party ID of the private panel, reached through an SSH
/// forward.
const LOCAL: &str = "localhost";

/// Why a passkey operation did not go through.
#[derive(Debug)]
pub(crate) enum PasskeyError {
    /// The public path has no panel domain to bind a passkey to.
    NoRelyingParty,
    /// The challenge is unknown or old, or the answer does not verify.
    Rejected,
    /// Anything else.
    Internal(anyhow::Error),
}

impl From<DbError> for PasskeyError {
    fn from(error: DbError) -> Self {
        Self::Internal(error.into())
    }
}

/// The relying party a request speaks to.
#[derive(Debug, Clone)]
pub(crate) struct Party {
    /// Its ID: the panel domain, or `localhost`.
    pub id: String,
    webauthn: Arc<Webauthn>,
}

impl Party {
    /// The relying party of a request: the panel domain for one that came
    /// over `panel.sock`, `localhost` otherwise.
    ///
    /// # Errors
    ///
    /// [`PasskeyError::NoRelyingParty`] and [`PasskeyError::Internal`].
    pub(crate) async fn of(database: &Database, on_panel: bool) -> Result<Self, PasskeyError> {
        let (id, origin) = if on_panel {
            let domain = database
                .panel_domain()
                .await?
                .ok_or(PasskeyError::NoRelyingParty)?;
            let host = domain.host.to_string();
            let origin = format!("https://{host}");
            (host, origin)
        } else {
            (LOCAL.to_owned(), format!("http://{LOCAL}"))
        };
        let origin = Url::parse(&origin).map_err(|error| PasskeyError::Internal(error.into()))?;
        // The forwarded port is the operator's choice.
        let webauthn = WebauthnBuilder::new(&id, &origin)
            .map_err(internal)?
            .rp_name("Rakitra")
            .allow_any_port(!on_panel)
            .build()
            .map_err(internal)?;
        Ok(Self {
            id,
            webauthn: Arc::new(webauthn),
        })
    }
}

fn internal(error: WebauthnError) -> PasskeyError {
    PasskeyError::Internal(anyhow::Error::new(error).context("webauthn"))
}

/// What a waiting challenge is for.
enum Kind {
    Register {
        session: SessionId,
        state: Box<PasskeyRegistration>,
    },
    Assert(Box<DiscoverableAuthentication>),
}

struct Held {
    id: String,
    source: String,
    party: String,
    expires_at_unix_ms: i64,
    kind: Kind,
}

/// Which challenge makes room when too many wait: the oldest sign-in one
/// of the source that holds the most, so that one who floods the queue
/// pushes out their own. A registration needs a session and stays.
fn crowded(held: &VecDeque<Held>) -> usize {
    let mut counts = HashMap::<&str, usize>::new();
    for held in held {
        let count = counts.entry(&held.source).or_default();
        *count = count.saturating_add(1);
    }
    held.iter()
        .enumerate()
        .filter(|(_, held)| matches!(held.kind, Kind::Assert(_)))
        .max_by_key(|(at, held)| (counts.get(held.source.as_str()).copied(), Reverse(*at)))
        .map_or(0, |(at, _)| at)
}

/// The challenges waiting for an answer, oldest first. They live only in
/// memory: a restart drops them.
#[derive(Default)]
pub(crate) struct Ceremonies(Mutex<VecDeque<Held>>);

impl std::fmt::Debug for Ceremonies {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Ceremonies")
    }
}

impl Ceremonies {
    fn hold(&self, source: &str, party: &Party, kind: Kind, now: i64) -> String {
        let id = RequestId::generate().to_string();
        let source = source_key(source);
        let mut held = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        held.retain(|held| held.expires_at_unix_ms > now);
        if held.iter().filter(|held| held.source == source).count() >= MAX_PER_SOURCE
            && let Some(oldest) = held.iter().position(|held| held.source == source)
        {
            held.remove(oldest);
        }
        if held.len() >= MAX_CHALLENGES {
            let at = crowded(&held);
            held.remove(at);
        }
        held.push_back(Held {
            id: id.clone(),
            source,
            party: party.id.clone(),
            expires_at_unix_ms: now.saturating_add(CHALLENGE_TIMEOUT_MS),
            kind,
        });
        id
    }

    /// Takes challenge `id`, once, if it is of this party and not old.
    fn take(&self, id: &str, party: &Party, now: i64) -> Option<Kind> {
        let mut held = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let at = held.iter().position(|held| held.id == id)?;
        let found = held.remove(at)?;
        (found.party == party.id && found.expires_at_unix_ms > now).then_some(found.kind)
    }

    /// A challenge to sign in with: it names no user and no credential.
    ///
    /// # Errors
    ///
    /// [`PasskeyError::Internal`].
    pub(crate) fn challenge(
        &self,
        source: &str,
        party: &Party,
        now: i64,
    ) -> Result<(String, RequestChallengeResponse), PasskeyError> {
        let (mut options, state) = party
            .webauthn
            .start_discoverable_authentication()
            .map_err(internal)?;
        // How the browser asks is the page's choice.
        options.mediation = None;
        let id = self.hold(source, party, Kind::Assert(Box::new(state)), now);
        Ok((id, options))
    }

    /// A challenge to register a passkey of `user`'s from `session`.
    ///
    /// # Errors
    ///
    /// [`PasskeyError::Internal`].
    pub(crate) fn start_registration(
        &self,
        source: &str,
        party: &Party,
        user: (UserId, &str),
        session: SessionId,
        held: &[PasskeyRecord],
        now: i64,
    ) -> Result<(String, Value), PasskeyError> {
        let (user, username) = user;
        let exclude = held
            .iter()
            .filter(|record| record.relying_party == party.id)
            .filter_map(|record| serde_json::from_str::<Passkey>(&record.data).ok())
            .map(|passkey| passkey.cred_id().clone())
            .collect();
        let (options, state) = party
            .webauthn
            .start_passkey_registration(user_handle(user)?, username, username, Some(exclude))
            .map_err(internal)?;
        let mut options =
            serde_json::to_value(options).map_err(|error| PasskeyError::Internal(error.into()))?;
        require_resident_key(&mut options);
        let kind = Kind::Register {
            session,
            state: Box::new(state),
        };
        Ok((self.hold(source, party, kind, now), options))
    }

    /// The credential id and data of the passkey `answer` registers.
    ///
    /// # Errors
    ///
    /// [`PasskeyError::Rejected`] and [`PasskeyError::Internal`].
    pub(crate) fn finish_registration(
        &self,
        party: &Party,
        session: SessionId,
        ceremony: &str,
        answer: Value,
        now: i64,
    ) -> Result<(Vec<u8>, String), PasskeyError> {
        let Some(Kind::Register {
            session: asked,
            state,
        }) = self.take(ceremony, party, now)
        else {
            return Err(PasskeyError::Rejected);
        };
        if asked != session {
            return Err(PasskeyError::Rejected);
        }
        let answer: RegisterPublicKeyCredential =
            serde_json::from_value(answer).map_err(|_| PasskeyError::Rejected)?;
        let passkey = party
            .webauthn
            .finish_passkey_registration(&answer, &state)
            .map_err(|error| {
                warn!(%error, "a passkey registration did not verify");
                PasskeyError::Rejected
            })?;
        let data = serde_json::to_string(&passkey)
            .map_err(|error| PasskeyError::Internal(error.into()))?;
        Ok((passkey.cred_id().clone(), data))
    }

    /// Whose passkey signed `answer` to challenge `ceremony`, keeping the
    /// counter it reported.
    ///
    /// # Errors
    ///
    /// [`PasskeyError::Rejected`] and [`PasskeyError::Internal`].
    pub(crate) async fn verify(
        &self,
        database: &Database,
        party: &Party,
        ceremony: &str,
        answer: Value,
        now: i64,
    ) -> Result<(UserId, PasskeyId), PasskeyError> {
        let Some(Kind::Assert(state)) = self.take(ceremony, party, now) else {
            return Err(PasskeyError::Rejected);
        };
        let answer: PublicKeyCredential =
            serde_json::from_value(answer).map_err(|_| PasskeyError::Rejected)?;
        let (handle, credential) = party
            .webauthn
            .identify_discoverable_authentication(&answer)
            .map_err(|_| PasskeyError::Rejected)?;
        let record = database
            .passkey_by_credential(credential.to_vec())
            .await?
            .filter(|record| record.relying_party == party.id)
            .ok_or(PasskeyError::Rejected)?;
        if user_handle(record.user)? != handle {
            return Err(PasskeyError::Rejected);
        }
        let mut passkey: Passkey = serde_json::from_str(&record.data)
            .map_err(|error| PasskeyError::Internal(error.into()))?;
        let proven = party
            .webauthn
            .finish_discoverable_authentication_v2(&answer, *state, &passkey)
            .map_err(|error| {
                warn!(%error, user = %record.user, "a passkey signature did not verify");
                PasskeyError::Rejected
            })?;
        passkey.update_credential(&proven);
        let data = serde_json::to_string(&passkey)
            .map_err(|error| PasskeyError::Internal(error.into()))?;
        database.update_passkey(record.id, data).await?;
        Ok((record.user, record.id))
    }
}

/// Asks for a credential the authenticator can find by itself: sign-in names
/// no user. The library leaves the choice to the authenticator, and offers no
/// setting for it outside its attested kind.
fn require_resident_key(options: &mut Value) {
    if let Some(selection) = options
        .pointer_mut("/publicKey/authenticatorSelection")
        .and_then(Value::as_object_mut)
    {
        selection.insert("residentKey".to_owned(), "required".into());
        selection.insert("requireResidentKey".to_owned(), true.into());
    }
}

/// The WebAuthn user handle of a user: their id.
fn user_handle(user: UserId) -> Result<Uuid, PasskeyError> {
    Uuid::parse_str(&user.to_string()).map_err(|error| PasskeyError::Internal(error.into()))
}

/// A passkey answer offered as a second factor, with what verifies it.
#[derive(Debug)]
pub(crate) struct Assertion {
    pub ceremonies: Arc<Ceremonies>,
    pub on_panel: bool,
    pub ceremony: String,
    pub credential: Value,
}

impl Assertion {
    /// [`Ceremonies::verify`] on the relying party of the request.
    ///
    /// # Errors
    ///
    /// Those of [`Ceremonies::verify`] and [`Party::of`].
    pub(crate) async fn verify(
        self,
        database: &Database,
        now: i64,
    ) -> Result<(UserId, PasskeyId), PasskeyError> {
        let party = Party::of(database, self.on_panel).await?;
        self.ceremonies
            .verify(database, &party, &self.ceremony, self.credential, now)
            .await
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    fn party() -> Party {
        let origin = Url::parse("http://localhost").unwrap();
        let webauthn = WebauthnBuilder::new(LOCAL, &origin)
            .unwrap()
            .build()
            .unwrap();
        Party {
            id: LOCAL.to_owned(),
            webauthn: Arc::new(webauthn),
        }
    }

    #[test]
    fn one_ipv6_64_counts_as_one_source() {
        let (ceremonies, party) = (Ceremonies::default(), party());
        for host in 0..3 * MAX_PER_SOURCE {
            let source = format!("2001:db8::{host:x}");
            ceremonies.challenge(&source, &party, 0).unwrap();
        }
        assert_eq!(ceremonies.0.lock().unwrap().len(), MAX_PER_SOURCE);
    }

    #[test]
    fn a_full_queue_drops_the_sources_that_flood_it_first() {
        let (ceremonies, party) = (Ceremonies::default(), party());
        let (honest, _) = ceremonies.challenge("192.0.2.1", &party, 0).unwrap();
        for net in 0..2 * MAX_CHALLENGES {
            let source = format!("2001:db8:0:{:x}::1", net % 40);
            ceremonies.challenge(&source, &party, 0).unwrap();
        }
        assert_eq!(ceremonies.0.lock().unwrap().len(), MAX_CHALLENGES);
        assert!(ceremonies.take(&honest, &party, 0).is_some());
    }
}
