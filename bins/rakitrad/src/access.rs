//! Who is asking and what they may do (step 2.4, ADR 0009).
//!
//! Every operation of the service layer takes an [`Authorized`] permit for
//! that very operation, which only [`Caller::authorize`] hands out: a
//! permit is typed by its operation ([`ops`]), so one for reading cannot be
//! spent on deleting, and its [`Actor`] is the one the change is audited
//! under. What this does not stop is code that builds an [`Actor`] itself
//! ([`Actor::new`] is public in `rakitra-db`, for sign-in and system
//! actors): the service layer must take its actor from a permit, which
//! review checks and the authorization matrix of step 2.5 tests endpoint
//! by endpoint.
//!
//! A caller is either a signed-in user, by the session the request
//! carries, or root on the socket without a session. Root may take only
//! the emergency path: create the first owner, list users, reset a user's
//! password or second factor, revoke a user's sessions, and switch the
//! panel mode. Root with a session acts as that session's user. The MVP
//! has one role, `owner`, which may do everything; sensitive operations
//! also need sudo mode, a sign-in or re-authentication in the last 10
//! minutes.

use std::marker::PhantomData;
use std::sync::Arc;

use axum::http::{HeaderMap, Method};
use rakitra_db::{Actor, Clock, Database, Keep, Role};

use crate::panel::{self, Mode};
pub use crate::server::Peer;
use crate::session::{AuthError, Authenticated, authenticate, time};

/// Who a request comes from.
#[derive(Debug)]
pub enum Principal {
    /// A signed-in user, by the session the request carries.
    User(Box<Authenticated>),
    /// Root on the socket, without a session: the emergency path only.
    Root,
}

/// A request's principal, and the actor its changes are audited under.
#[derive(Debug)]
pub struct Caller {
    /// Who it is.
    pub principal: Principal,
    actor: Actor,
    /// The actor of operations that need sudo mode: a user's acts through
    /// their session, which must still be in sudo mode when each change is
    /// written.
    sudo_actor: Actor,
    /// Whether the request came over `panel.sock`.
    on_panel: bool,
}

/// What a caller asks to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Operation {
    /// Read projects, environments, apps, domains, env var names, servers,
    /// users and the audit log.
    Read,
    /// Create or change projects, environments, apps, domains and env vars.
    Change,
    /// Delete a project.
    DeleteProject,
    /// Relax the defaults of a container app (ADR 0045).
    RelaxContainer,
    /// Connect an app to an address, or turn its strict mode off (ADR 0049).
    RelaxNetwork,
    /// Read an env var's value.
    ViewSecret,
    /// Add, change or remove servers and DNS providers.
    ManageServers,
    /// Create or remove the containers and other resources of a server, or
    /// open a terminal in one (ADR 0048).
    ManageResources,
    /// Create or delete users, or change their role.
    ManageUsers,
    /// Change one's own password, TOTP or recovery codes.
    ChangeOwnCredentials,
    /// List users. Emergency.
    ListUsers,
    /// Set a user's password. Emergency.
    ResetPassword,
    /// Remove a user's TOTP and recovery codes. Emergency.
    ResetSecondFactor,
    /// Revoke every session of a user. Emergency.
    RevokeSessions,
    /// Switch the panel between public and private. Emergency.
    SetPanelMode,
    /// Create the first owner, while there is no user. Root only.
    CreateFirstOwner,
    /// Set the panel's domain. Emergency.
    SetPanelDomain,
    /// Load the firewall and harden the host (ADR 0025). Root only.
    HardenHost,
    /// Read or give the agreement to the CA's terms (ADR 0044). Emergency.
    ConfigureAcme,
}

impl Operation {
    /// Whether a user needs sudo mode for it.
    #[must_use]
    pub const fn needs_sudo(self) -> bool {
        matches!(
            self,
            Self::DeleteProject
                | Self::RelaxContainer
                | Self::RelaxNetwork
                | Self::ViewSecret
                | Self::ManageServers
                | Self::ManageResources
                | Self::ManageUsers
                | Self::ChangeOwnCredentials
                | Self::ResetPassword
                | Self::ResetSecondFactor
                | Self::RevokeSessions
                | Self::SetPanelMode
                | Self::SetPanelDomain
                | Self::ConfigureAcme
        )
    }

    /// Whether root may do it without a session.
    #[must_use]
    pub const fn emergency(self) -> bool {
        matches!(
            self,
            Self::ListUsers
                | Self::ResetPassword
                | Self::ResetSecondFactor
                | Self::RevokeSessions
                | Self::SetPanelMode
                | Self::SetPanelDomain
                | Self::CreateFirstOwner
                | Self::HardenHost
                | Self::ConfigureAcme
        )
    }

    /// Whether only root may do it, and no user, whatever their role.
    #[must_use]
    pub const fn root_only(self) -> bool {
        matches!(self, Self::CreateFirstOwner | Self::HardenHost)
    }
}

mod sealed {
    /// Only this module's operation types are [`Op`](super::Op)s.
    pub trait Sealed {}
}

/// An [`Operation`] as a type, so a permit for one cannot be spent on
/// another.
pub trait Op: sealed::Sealed {
    /// The operation.
    const OPERATION: Operation;
}

macro_rules! ops {
    ($($name:ident),* $(,)?) => {
        /// Each [`Operation`](crate::access::Operation) as a type.
        pub mod ops {
            $(
                #[doc = concat!("[`Operation::", stringify!($name), "`](super::Operation::", stringify!($name), ").")]
                #[derive(Debug, Clone, Copy)]
                pub struct $name;

                impl super::sealed::Sealed for $name {}

                impl super::Op for $name {
                    const OPERATION: super::Operation = super::Operation::$name;
                }
            )*
        }
    };
}

ops!(
    Read,
    Change,
    DeleteProject,
    RelaxContainer,
    RelaxNetwork,
    ViewSecret,
    ManageServers,
    ManageResources,
    ManageUsers,
    ChangeOwnCredentials,
    ListUsers,
    ResetPassword,
    ResetSecondFactor,
    RevokeSessions,
    SetPanelMode,
    CreateFirstOwner,
    SetPanelDomain,
    HardenHost,
    ConfigureAcme,
);

/// A caller's permission for the operation `O`, and the actor to audit it
/// under. It holds at the time it was given: a service asks for it right
/// before the work it allows and never keeps it, or sudo mode could run
/// out while it waits.
#[derive(Debug)]
pub struct Authorized<'a, O: Op> {
    actor: &'a Actor,
    operation: PhantomData<O>,
}

impl<'a, O: Op> Authorized<'a, O> {
    /// The actor the operation is audited under.
    #[must_use]
    pub fn actor(&self) -> &'a Actor {
        self.actor
    }
}

/// Why a caller may not do something.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Denied {
    /// Root without a session asked for more than the emergency path:
    /// sign in first.
    SignInRequired,
    /// A sensitive operation outside sudo mode: re-authenticate first.
    ReauthRequired,
    /// Never allowed to this caller.
    Forbidden,
}

impl std::fmt::Display for Denied {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::SignInRequired => {
                "sign in first; root without a session may only take the emergency path"
            }
            Self::ReauthRequired => {
                "re-authenticate first; this needs a sign-in in the last 10 minutes"
            }
            Self::Forbidden => "this is not allowed",
        })
    }
}

impl std::error::Error for Denied {}

impl Caller {
    /// The caller of a `method` request with `headers` from `peer`, at the
    /// time `clock` tells: the user of the session it carries, or root when
    /// it carries none and comes from root.
    ///
    /// # Errors
    ///
    /// [`AuthError`] when it carries no usable session and is not root
    /// asking without one.
    pub async fn of(
        database: &Database,
        peer: Peer,
        method: &Method,
        headers: &HeaderMap,
        clock: &Clock,
    ) -> Result<Self, AuthError> {
        let source = peer.source();
        let principal = match authenticate(database, method, headers, clock()).await {
            Ok(found) => Principal::User(Box::new(found)),
            Err(AuthError::Missing) if peer.is_root() => Principal::Root,
            Err(error) => return Err(error),
        };
        // Through the panel, only an account with a second factor is served,
        // however its session was opened (ADR 0022).
        if let Principal::User(found) = &principal
            && peer.on_panel_socket()
            && !database
                .has_totp(found.session.user.id)
                .await
                .map_err(AuthError::Database)?
        {
            return Err(AuthError::Invalid);
        }
        let name = match &principal {
            Principal::User(found) => found.session.user.username.as_str(),
            Principal::Root => "root",
        };
        let actor = Actor::new(name, &source).map_err(AuthError::Database)?;
        let sudo_actor = match &principal {
            Principal::User(found) => actor.clone().in_sudo(Keep {
                session: found.session.id,
                clock: Arc::clone(clock),
            }),
            Principal::Root => actor.clone(),
        };
        Ok(Self {
            principal,
            actor,
            sudo_actor,
            on_panel: peer.on_panel_socket(),
        })
    }

    /// Reads the caller's session again at `now_unix_ms`, for an answer
    /// that goes on after its request, such as a log stream: it may have
    /// ended, been revoked, or its user's role changed since. Reading it
    /// records no use, so an open stream does not keep an idle session
    /// alive. Root without a session has nothing to read again.
    ///
    /// # Errors
    ///
    /// [`AuthError::Invalid`] when the session is no longer valid, and
    /// [`AuthError::Database`] when reading it failed.
    pub async fn refresh(
        &mut self,
        database: &Database,
        now_unix_ms: i64,
    ) -> Result<(), AuthError> {
        let Principal::User(found) = &mut self.principal else {
            return Ok(());
        };
        found.session = database
            .session_without_use(found.token.hash(), time(now_unix_ms))
            .await
            .map_err(AuthError::Database)?
            .ok_or(AuthError::Invalid)?;
        // An answer under way through the panel ends once the panel is
        // closed or the account lost its second factor.
        if self.on_panel {
            let public = panel::mode(database).await.map_err(AuthError::Database)? == Mode::Public;
            if !public
                || !database
                    .has_totp(found.session.user.id)
                    .await
                    .map_err(AuthError::Database)?
            {
                return Err(AuthError::Invalid);
            }
        }
        Ok(())
    }

    /// Whether the request came over `panel.sock`.
    #[must_use]
    pub const fn on_panel_socket(&self) -> bool {
        self.on_panel
    }

    /// The caller's own session and the actor to audit under, to read,
    /// re-authenticate or end it. Any signed-in user may, whatever their
    /// role: signing out must always work.
    ///
    /// # Errors
    ///
    /// [`Denied::SignInRequired`] for root without a session, which has
    /// none.
    pub fn session(&self) -> Result<(&Authenticated, &Actor), Denied> {
        match &self.principal {
            Principal::User(found) => Ok((found, &self.actor)),
            Principal::Root => Err(Denied::SignInRequired),
        }
    }

    /// A permit for the operation `O` at `now_unix_ms`, if this caller may
    /// do it.
    ///
    /// # Errors
    ///
    /// [`Denied`] naming why not.
    pub fn authorize<O: Op>(&self, now_unix_ms: i64) -> Result<Authorized<'_, O>, Denied> {
        self.check(O::OPERATION, now_unix_ms)
            .map(|actor| Authorized {
                actor,
                operation: PhantomData,
            })
    }

    /// The actor to audit `operation` under at `now_unix_ms`, if this
    /// caller may do it.
    fn check(&self, operation: Operation, now_unix_ms: i64) -> Result<&Actor, Denied> {
        match &self.principal {
            Principal::Root if operation.emergency() => Ok(&self.actor),
            Principal::Root => Err(Denied::SignInRequired),
            Principal::User(_) if operation.root_only() => Err(Denied::Forbidden),
            Principal::User(found) => {
                let session = &found.session;
                match session.user.role {
                    Role::Owner => {}
                    // A role this build does not know may do nothing.
                    _ => return Err(Denied::Forbidden),
                }
                if !operation.needs_sudo() {
                    return Ok(&self.actor);
                }
                if !session.in_sudo(now_unix_ms) {
                    return Err(Denied::ReauthRequired);
                }
                Ok(&self.sudo_actor)
            }
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use axum::http::HeaderValue;
    use rakitra_auth::{NewPassword, PasswordHash, SessionToken};
    use rakitra_db::{NewSession, SignInProof};
    use secrecy::{ExposeSecret, SecretString};

    use super::*;
    use crate::session::{ABSOLUTE_TIMEOUT_MS, IDLE_TIMEOUT_MS, SUDO_WINDOW_MS};

    const NOW: i64 = 1_796_947_200_000;
    const ALL: [Operation; 19] = [
        Operation::Read,
        Operation::Change,
        Operation::DeleteProject,
        Operation::RelaxContainer,
        Operation::RelaxNetwork,
        Operation::ViewSecret,
        Operation::ManageServers,
        Operation::ManageResources,
        Operation::ManageUsers,
        Operation::ChangeOwnCredentials,
        Operation::ListUsers,
        Operation::ResetPassword,
        Operation::ResetSecondFactor,
        Operation::RevokeSessions,
        Operation::SetPanelMode,
        Operation::CreateFirstOwner,
        Operation::SetPanelDomain,
        Operation::HardenHost,
        Operation::ConfigureAcme,
    ];

    struct Fixture {
        _dir: tempfile::TempDir,
        db: Database,
        token: SessionToken,
    }

    /// `ops` signed in at `NOW`, in sudo mode until `NOW + SUDO_WINDOW_MS`.
    async fn fixture() -> Fixture {
        // Hashed once: tests at once would otherwise fill Argon2id's queue.
        static HASH: std::sync::OnceLock<PasswordHash> = std::sync::OnceLock::new();
        rakitra_testkit::log::init();
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("data")).unwrap();
        let actor = Actor::new("owner", "socket").unwrap();
        let hash = HASH
            .get_or_init(|| {
                let password = SecretString::from("correct horse battery".to_owned());
                PasswordHash::new(&NewPassword::new(&password).unwrap()).unwrap()
            })
            .clone();
        let user = db
            .create_user(&actor, &"ops".parse().unwrap(), Role::Owner, &hash)
            .await
            .unwrap();
        let token = SessionToken::generate().unwrap();
        let new = NewSession {
            token: token.hash(),
            at_unix_ms: NOW,
            expires_at_unix_ms: NOW + ABSOLUTE_TIMEOUT_MS,
            idle_timeout_ms: IDLE_TIMEOUT_MS,
            sudo_until_unix_ms: Some(NOW + SUDO_WINDOW_MS),
            user_agent: None,
        };
        db.sign_in_with(&actor, user.id, &hash, SignInProof::Password, new)
            .await
            .unwrap()
            .unwrap();
        Fixture {
            _dir: dir,
            db,
            token,
        }
    }

    fn actor(name: &str, source: &str) -> Actor {
        Actor::new(name, source).unwrap()
    }

    fn bearer(token: &SessionToken) -> HeaderMap {
        let mut headers = HeaderMap::new();
        let value = format!("Bearer {}", token.to_text().expose_secret());
        headers.insert("authorization", HeaderValue::from_str(&value).unwrap());
        headers
    }

    async fn caller(f: &Fixture, uid: u32, headers: &HeaderMap) -> Result<Caller, AuthError> {
        let clock: Clock = Arc::new(|| NOW + 1);
        Caller::of(&f.db, Peer::new(uid), &Method::POST, headers, &clock).await
    }

    #[tokio::test]
    async fn root_without_a_session_may_take_the_emergency_path_only() {
        let f = fixture().await;
        let root = caller(&f, 0, &HeaderMap::new()).await.unwrap();

        assert!(matches!(root.principal, Principal::Root));
        for operation in ALL {
            let allowed = root.check(operation, NOW + 1);
            if operation.emergency() {
                assert_eq!(allowed.unwrap(), &actor("root", "socket:uid=0"));
            } else {
                assert_eq!(
                    allowed.unwrap_err(),
                    Denied::SignInRequired,
                    "{operation:?}"
                );
            }
        }
    }

    #[tokio::test]
    async fn a_user_needs_sudo_mode_for_sensitive_operations() {
        let f = fixture().await;
        let user = caller(&f, 1000, &bearer(&f.token)).await.unwrap();
        let after = NOW + SUDO_WINDOW_MS;
        let plain = actor("ops", "socket:uid=1000");
        let guarded = plain.clone().in_sudo(Keep {
            session: user.session().unwrap().0.session.id,
            clock: Arc::new(|| 0),
        });

        for operation in ALL {
            let within = user.check(operation, after - 1);
            let past = user.check(operation, after);
            if operation.root_only() {
                assert_eq!(within.unwrap_err(), Denied::Forbidden);
                assert_eq!(past.unwrap_err(), Denied::Forbidden);
                continue;
            }
            let expected = if operation.needs_sudo() {
                &guarded
            } else {
                &plain
            };
            assert_eq!(within.unwrap(), expected, "{operation:?}");
            if operation.needs_sudo() {
                assert_eq!(past.unwrap_err(), Denied::ReauthRequired, "{operation:?}");
            } else {
                assert!(past.is_ok(), "{operation:?}");
            }
        }
    }

    #[tokio::test]
    async fn root_with_a_session_acts_as_its_user() {
        let f = fixture().await;
        let root = caller(&f, 0, &bearer(&f.token)).await.unwrap();

        assert!(matches!(root.principal, Principal::User(_)));
        let allowed = root.authorize::<ops::Read>(NOW + 1).unwrap();
        assert_eq!(allowed.actor(), &actor("ops", "socket:uid=0"));
        assert_eq!(
            root.authorize::<ops::CreateFirstOwner>(NOW + 1)
                .unwrap_err(),
            Denied::Forbidden
        );
        assert_eq!(
            root.authorize::<ops::HardenHost>(NOW + 1).unwrap_err(),
            Denied::Forbidden
        );
    }

    #[tokio::test]
    async fn only_a_signed_in_caller_has_a_session_of_its_own() {
        let f = fixture().await;
        let root = caller(&f, 0, &HeaderMap::new()).await.unwrap();
        let user = caller(&f, 1000, &bearer(&f.token)).await.unwrap();

        assert_eq!(root.session().unwrap_err(), Denied::SignInRequired);
        let (found, actor_of) = user.session().unwrap();
        assert_eq!(found.session.user.username.as_str(), "ops");
        assert_eq!(found.token.hash().as_bytes(), f.token.hash().as_bytes());
        assert_eq!(actor_of, &actor("ops", "socket:uid=1000"));
    }

    #[tokio::test]
    async fn a_sudo_permit_acts_through_the_callers_session() {
        let f = fixture().await;
        let root = caller(&f, 0, &HeaderMap::new()).await.unwrap();
        let user = caller(&f, 1000, &bearer(&f.token)).await.unwrap();
        let id = user.session().unwrap().0.session.id;
        let guarded = actor("ops", "socket:uid=1000").in_sudo(Keep {
            session: id,
            clock: Arc::new(|| 0),
        });

        let sudo = user.authorize::<ops::ManageUsers>(NOW + 1).unwrap();
        let plain = user.authorize::<ops::Read>(NOW + 1).unwrap();
        let emergency = root.authorize::<ops::ResetPassword>(NOW + 1).unwrap();

        assert_eq!(sudo.actor(), &guarded);
        assert_eq!(plain.actor(), &actor("ops", "socket:uid=1000"));
        assert_eq!(emergency.actor(), &actor("root", "socket:uid=0"));
    }

    #[tokio::test]
    async fn anyone_else_without_a_usable_session_is_no_caller() {
        let f = fixture().await;
        let mut bad = HeaderMap::new();
        bad.insert(
            "authorization",
            HeaderValue::from_static("Bearer rks1_nope"),
        );

        let nobody = caller(&f, 1000, &HeaderMap::new()).await;
        let wrong = caller(&f, 1000, &bad).await;
        // A root that sends a session that does not hold is not root.
        let root_wrong = caller(&f, 0, &bad).await;

        assert!(matches!(nobody, Err(AuthError::Missing)), "{nobody:?}");
        assert!(matches!(wrong, Err(AuthError::Invalid)), "{wrong:?}");
        assert!(
            matches!(root_wrong, Err(AuthError::Invalid)),
            "{root_wrong:?}"
        );
    }

    #[tokio::test]
    async fn a_permit_is_for_its_own_operation() {
        let f = fixture().await;
        let root = caller(&f, 0, &HeaderMap::new()).await.unwrap();

        let reset = root.authorize::<ops::ResetPassword>(NOW + 1).unwrap();
        let read = root.authorize::<ops::Read>(NOW + 1);

        assert_eq!(reset.actor(), &actor("root", "socket:uid=0"));
        assert_eq!(read.unwrap_err(), Denied::SignInRequired);
        let typed = [
            ops::Read::OPERATION,
            ops::Change::OPERATION,
            ops::DeleteProject::OPERATION,
            ops::RelaxContainer::OPERATION,
            ops::RelaxNetwork::OPERATION,
            ops::ViewSecret::OPERATION,
            ops::ManageServers::OPERATION,
            ops::ManageResources::OPERATION,
            ops::ManageUsers::OPERATION,
            ops::ChangeOwnCredentials::OPERATION,
            ops::ListUsers::OPERATION,
            ops::ResetPassword::OPERATION,
            ops::ResetSecondFactor::OPERATION,
            ops::RevokeSessions::OPERATION,
            ops::SetPanelMode::OPERATION,
            ops::CreateFirstOwner::OPERATION,
            ops::SetPanelDomain::OPERATION,
            ops::HardenHost::OPERATION,
            ops::ConfigureAcme::OPERATION,
        ];
        assert_eq!(typed, ALL);
    }

    #[test]
    fn the_sensitive_and_emergency_operations_are_the_documented_ones() {
        let sudo: Vec<_> = ALL.into_iter().filter(|op| op.needs_sudo()).collect();
        let emergency: Vec<_> = ALL.into_iter().filter(|op| op.emergency()).collect();

        assert_eq!(
            sudo,
            [
                Operation::DeleteProject,
                Operation::RelaxContainer,
                Operation::RelaxNetwork,
                Operation::ViewSecret,
                Operation::ManageServers,
                Operation::ManageResources,
                Operation::ManageUsers,
                Operation::ChangeOwnCredentials,
                Operation::ResetPassword,
                Operation::ResetSecondFactor,
                Operation::RevokeSessions,
                Operation::SetPanelMode,
                Operation::SetPanelDomain,
                Operation::ConfigureAcme,
            ]
        );
        assert_eq!(
            emergency,
            [
                Operation::ListUsers,
                Operation::ResetPassword,
                Operation::ResetSecondFactor,
                Operation::RevokeSessions,
                Operation::SetPanelMode,
                Operation::CreateFirstOwner,
                Operation::SetPanelDomain,
                Operation::HardenHost,
                Operation::ConfigureAcme,
            ]
        );
        let root_only: Vec<_> = ALL.into_iter().filter(|op| op.root_only()).collect();
        assert_eq!(
            root_only,
            [Operation::CreateFirstOwner, Operation::HardenHost]
        );
    }

    #[tokio::test]
    async fn a_refreshed_caller_keeps_its_session_until_it_idles_out() {
        let f = fixture().await;
        let mut user = caller(&f, 1000, &bearer(&f.token)).await.unwrap();

        user.refresh(&f.db, NOW + IDLE_TIMEOUT_MS - 1)
            .await
            .unwrap();

        let (found, _) = user.session().unwrap();
        assert_eq!(found.session.last_seen_at_unix_ms, NOW);
        // No use was recorded, so the idle timeout still counts from NOW.
        let error = user
            .refresh(&f.db, NOW + IDLE_TIMEOUT_MS)
            .await
            .unwrap_err();
        assert!(matches!(error, AuthError::Invalid), "{error:?}");
    }

    #[tokio::test]
    async fn a_refreshed_caller_loses_a_revoked_session() {
        let f = fixture().await;
        let mut user = caller(&f, 1000, &bearer(&f.token)).await.unwrap();
        let (found, actor) = user.session().unwrap();
        f.db.revoke_session(
            actor,
            found.session.user.id,
            found.session.id,
            time(NOW + 2),
        )
        .await
        .unwrap();

        let error = user.refresh(&f.db, NOW + 3).await.unwrap_err();

        assert!(matches!(error, AuthError::Invalid), "{error:?}");
    }

    #[tokio::test]
    async fn a_refreshed_caller_sees_a_failed_database() {
        let f = fixture().await;
        let mut user = caller(&f, 1000, &bearer(&f.token)).await.unwrap();
        f.db.clone().close().await.unwrap();

        let error = user.refresh(&f.db, NOW + 2).await.unwrap_err();

        assert!(matches!(error, AuthError::Database(_)), "{error:?}");
    }

    /// `ops` with a TOTP secret, and the panel's mode set to `mode`.
    async fn on_the_panel(f: &Fixture, mode: Option<&str>) -> Result<Caller, AuthError> {
        use rakitra_crypto::{KeyId, Keyring, MasterKey};
        let local = caller(f, 1000, &bearer(&f.token)).await.unwrap();
        let Principal::User(found) = &local.principal else {
            panic!("a session was sent");
        };
        let key = MasterKey::from_bytes(KeyId::new(1).unwrap(), &[1; 32]).unwrap();
        let keyring = Keyring::new([key]).unwrap();
        let totp = rakitra_auth::TotpSecret::from_bytes(b"12345678901234567890").unwrap();
        f.db.set_totp(
            &actor("owner", "socket"),
            &keyring,
            found.session.user.id,
            &totp,
            None,
            Some(Keep {
                session: found.session.id,
                clock: Arc::new(|| NOW + 1),
            }),
        )
        .await
        .unwrap();
        if let Some(mode) = mode {
            f.db.set_setting(&panel::MODE_KEY.parse().unwrap(), mode)
                .await
                .unwrap();
        }
        let clock: Clock = Arc::new(|| NOW + 1);
        let peer = Peer::new(1000).on_panel("203.0.113.7".parse().unwrap());
        Caller::of(&f.db, peer, &Method::POST, &bearer(&f.token), &clock).await
    }

    #[tokio::test]
    async fn a_panel_caller_without_totp_is_refused() {
        let f = fixture().await;
        let clock: Clock = Arc::new(|| NOW + 1);
        let peer = Peer::new(1000).on_panel("203.0.113.7".parse().unwrap());

        let error = Caller::of(&f.db, peer, &Method::POST, &bearer(&f.token), &clock)
            .await
            .unwrap_err();

        assert!(matches!(error, AuthError::Invalid), "{error:?}");
    }

    #[tokio::test]
    async fn a_panel_caller_is_kept_only_while_the_panel_is_public() {
        let f = fixture().await;
        let mut user = on_the_panel(&f, Some("public")).await.unwrap();

        user.refresh(&f.db, NOW + 2).await.unwrap();
        f.db.set_setting(&panel::MODE_KEY.parse().unwrap(), "private")
            .await
            .unwrap();
        let closed = user.refresh(&f.db, NOW + 3).await.unwrap_err();

        assert!(matches!(closed, AuthError::Invalid), "{closed:?}");
    }

    #[tokio::test]
    async fn a_panel_caller_that_loses_its_second_factor_is_ended() {
        let f = fixture().await;
        let mut user = on_the_panel(&f, Some("public")).await.unwrap();
        let Principal::User(found) = &user.principal else {
            panic!("a session was sent");
        };
        let (id, session) = (found.session.user.id, found.session.id);
        f.db.remove_totp(
            &actor("owner", "socket"),
            id,
            Some(Keep {
                session,
                clock: Arc::new(|| NOW + 1),
            }),
        )
        .await
        .unwrap();

        let error = user.refresh(&f.db, NOW + 2).await.unwrap_err();

        assert!(matches!(error, AuthError::Invalid), "{error:?}");
    }

    #[tokio::test]
    async fn a_panel_caller_sees_a_failed_database() {
        let f = fixture().await;
        let mut user = on_the_panel(&f, Some("public")).await.unwrap();
        f.db.clone().close().await.unwrap();

        let error = user.refresh(&f.db, NOW + 2).await.unwrap_err();

        assert!(matches!(error, AuthError::Database(_)), "{error:?}");
    }

    #[tokio::test]
    async fn root_without_a_session_has_nothing_to_refresh() {
        let f = fixture().await;
        let mut root = caller(&f, 0, &HeaderMap::new()).await.unwrap();

        root.refresh(&f.db, NOW + IDLE_TIMEOUT_MS).await.unwrap();

        assert!(matches!(root.principal, Principal::Root));
    }

    #[test]
    fn denials_say_what_to_do() {
        assert_eq!(
            Denied::SignInRequired.to_string(),
            "sign in first; root without a session may only take the emergency path"
        );
        assert_eq!(
            Denied::ReauthRequired.to_string(),
            "re-authenticate first; this needs a sign-in in the last 10 minutes"
        );
        assert_eq!(Denied::Forbidden.to_string(), "this is not allowed");
    }
}
