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
//! panel mode. Root with a session acts as that session's user. Sensitive
//! operations also need sudo mode, a sign-in or re-authentication in the
//! last 10 minutes.
//!
//! An `owner` may do everything. A `member` may do what their grants give
//! them in a project or an environment (ADR 0058): such a permit comes from
//! [`Caller::authorize_on`], which looks the resource up and never takes its
//! scope from the request. [`Caller::authorize`] gives a member nothing
//! beyond their own account, so a handler that forgets the scope refuses
//! rather than lets through. What a member lists is narrowed by
//! [`Caller::authorize_listing`].
//!
//! An API token (ADR 0059) acts for its user in one project, as a viewer or
//! at most a developer, never more than the user holds there. It passes only
//! [`Caller::authorize_on`] and [`Caller::authorize_listing`].

use std::borrow::Cow;
use std::marker::PhantomData;
use std::sync::Arc;

use axum::http::{HeaderMap, Method};
use rakitra_core::{AppId, DeploymentId, DomainId, EnvironmentId, ProjectId, UserId};
use rakitra_db::{
    Actor, Clock, Database, DbError, Grant, GrantRole, Keep, Need, Role, Scope, TokenAccess,
    TokenHolder,
};
use tracing::error;

use crate::panel::{self, Mode};
pub use crate::server::Peer;
use crate::session::{AuthError, Authenticated, api_token, authenticate, time};

/// Who a request comes from.
#[derive(Debug)]
pub enum Principal {
    /// A signed-in user, by the session the request carries.
    User(Box<Authenticated>),
    /// A user's API token.
    Token(Box<ByToken>),
    /// Root on the socket, without a session: the emergency path only.
    Root,
}

/// A request made with an API token.
#[derive(Debug)]
pub struct ByToken {
    /// The token and its user.
    pub holder: TokenHolder,
    /// What the token is looked up by, to read it again.
    hash: [u8; 32],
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
    /// Create or delete environments and delete apps: what an admin of the
    /// scope may do and a developer may not.
    Administer,
    /// Give and take roles in a project or an environment (ADR 0058).
    ManageMembers,
    /// Delete a project.
    DeleteProject,
    /// Relax the defaults of a container app (ADR 0045).
    RelaxContainer,
    /// Connect an app to an address, or turn its strict mode off (ADR 0049).
    RelaxNetwork,
    /// Read an env var's value.
    ViewSecret,
    /// Replace what a database holds with a backup of it (ADR 0063).
    RestoreDatabase,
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
                | Self::ManageMembers
                | Self::RelaxContainer
                | Self::RelaxNetwork
                | Self::ViewSecret
                | Self::RestoreDatabase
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

    /// The role a member needs for it in the scope of the resource; `None`
    /// for what no grant gives.
    #[must_use]
    pub const fn member_role(self) -> Option<GrantRole> {
        match self {
            Self::Read => Some(GrantRole::Viewer),
            Self::Change => Some(GrantRole::Developer),
            Self::Administer
            | Self::ManageMembers
            | Self::DeleteProject
            | Self::ViewSecret
            | Self::RestoreDatabase => Some(GrantRole::Admin),
            _ => None,
        }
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
    Administer,
    ManageMembers,
    DeleteProject,
    RelaxContainer,
    RelaxNetwork,
    ViewSecret,
    RestoreDatabase,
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

/// What a member asks to act on. Its scope is looked up in the database.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resource {
    /// A project as a whole: a grant on the project itself counts.
    Project(ProjectId),
    /// A project as something to look at: a grant on it or on any of its
    /// environments counts. For [`Operation::Read`] only.
    ProjectView(ProjectId),
    /// An environment.
    Environment(EnvironmentId),
    /// An app, in its environment.
    App(AppId),
    /// A domain, in its app's environment.
    Domain(DomainId),
    /// A deployment, in its app's environment.
    Deployment(DeploymentId),
}

/// What a member's listings are narrowed to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Visibility {
    /// Everything: an owner.
    All,
    /// What these grants cover: a member.
    Granted(Vec<Grant>),
}

impl Visibility {
    /// Whether the project `id` is shown: by a grant on it or in it.
    #[must_use]
    pub fn project(&self, id: ProjectId) -> bool {
        match self {
            Self::All => true,
            Self::Granted(grants) => grants.iter().any(|grant| grant.project == id),
        }
    }

    /// Whether the environment `id` of `project` is shown.
    #[must_use]
    pub fn environment(&self, project: ProjectId, id: EnvironmentId) -> bool {
        match self {
            Self::All => true,
            Self::Granted(grants) => grants.iter().any(|grant| {
                grant.project == project && grant.environment.is_none_or(|only| only == id)
            }),
        }
    }

    /// Whether the caller sees everything.
    #[must_use]
    pub const fn is_all(&self) -> bool {
        matches!(self, Self::All)
    }
}

/// A caller's permission for the operation `O`, and the actor to audit it
/// under. It holds at the time it was given: a service asks for it right
/// before the work it allows and never keeps it, or sudo mode could run
/// out while it waits.
#[derive(Debug)]
pub struct Authorized<'a, O: Op> {
    actor: Cow<'a, Actor>,
    operation: PhantomData<O>,
}

impl<O: Op> Authorized<'_, O> {
    /// The actor the operation is audited under.
    #[must_use]
    pub fn actor(&self) -> &Actor {
        &self.actor
    }

    /// This permit, for an operation that also needs `other`: what either
    /// member's grant must give must still hold when it is written.
    #[must_use]
    pub fn and(mut self, other: &Self) -> Self {
        for &need in other.actor.needs() {
            let actor = self.actor.to_mut();
            *actor = actor.clone().requiring(need);
        }
        self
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
    /// A member without any grant there, or nothing there at all: the two
    /// answer alike.
    NotFound,
    /// Reading the grants failed; it has been logged.
    Failed,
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
            Self::NotFound => "not found",
            Self::Failed => "reading what this account may do failed",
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
        let principal = if let Some(token) = api_token(headers)? {
            let hash = token.hash();
            let holder = database
                .api_token_holder(hash, clock(), true)
                .await
                .map_err(AuthError::Database)?
                .ok_or(AuthError::Invalid)?;
            Principal::Token(Box::new(ByToken { holder, hash }))
        } else {
            match authenticate(database, method, headers, clock()).await {
                Ok(found) => Principal::User(Box::new(found)),
                Err(AuthError::Missing) if peer.is_root() => Principal::Root,
                Err(error) => return Err(error),
            }
        };
        let user = match &principal {
            Principal::User(found) => Some(found.session.user.id),
            Principal::Token(token) => Some(token.holder.user.id),
            Principal::Root => None,
        };
        // Through the panel, only an account with a second factor is served,
        // however its session or token was made (ADR 0022).
        if let Some(user) = user
            && peer.on_panel_socket()
            && !database
                .has_second_factor(user)
                .await
                .map_err(AuthError::Database)?
        {
            return Err(AuthError::Invalid);
        }
        let actor = match &principal {
            Principal::User(found) => Actor::new(found.session.user.username.as_str(), &source),
            Principal::Token(token) => Actor::new(
                token.holder.user.username.as_str(),
                &format!("{source} token:{}", token.holder.token.name),
            ),
            Principal::Root => Actor::new("root", &source),
        }
        .map_err(AuthError::Database)?;
        let sudo_actor = match &principal {
            Principal::User(found) => actor.clone().in_sudo(Keep {
                session: found.session.id,
                clock: Arc::clone(clock),
            }),
            Principal::Token(_) | Principal::Root => actor.clone(),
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
        let user = match &mut self.principal {
            Principal::User(found) => {
                found.session = database
                    .session_without_use(found.token.hash(), time(now_unix_ms))
                    .await
                    .map_err(AuthError::Database)?
                    .ok_or(AuthError::Invalid)?;
                found.session.user.id
            }
            Principal::Token(token) => {
                token.holder = database
                    .api_token_holder(token.hash, now_unix_ms, false)
                    .await
                    .map_err(AuthError::Database)?
                    .ok_or(AuthError::Invalid)?;
                token.holder.user.id
            }
            Principal::Root => return Ok(()),
        };
        // An answer under way through the panel ends once the panel is
        // closed or the account lost its second factor.
        if self.on_panel {
            let public = panel::mode(database).await.map_err(AuthError::Database)? == Mode::Public;
            if !public
                || !database
                    .has_second_factor(user)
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
    /// none, and [`Denied::Forbidden`] for an API token.
    pub fn session(&self) -> Result<(&Authenticated, &Actor), Denied> {
        match &self.principal {
            Principal::User(found) => Ok((found, &self.actor)),
            Principal::Token(_) => Err(Denied::Forbidden),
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
                actor: Cow::Borrowed(actor),
                operation: PhantomData,
            })
    }

    /// A permit for the operation `O` on `resource`: as
    /// [`Caller::authorize`] for an owner and root, and for a member by the
    /// grants they hold where the resource is.
    ///
    /// # Errors
    ///
    /// [`Denied::NotFound`] for a member without a grant there, and the
    /// other [`Denied`] as they apply.
    pub async fn authorize_on<O: Op>(
        &self,
        database: &Database,
        resource: Resource,
        now_unix_ms: i64,
    ) -> Result<Authorized<'_, O>, Denied> {
        if let Principal::Token(token) = &self.principal {
            let need = self
                .token_may(database, &token.holder, O::OPERATION, resource)
                .await?;
            return Ok(Authorized {
                actor: need.map_or(Cow::Borrowed(&self.actor), |need| {
                    Cow::Owned(self.actor.clone().requiring(need))
                }),
                operation: PhantomData,
            });
        }
        let Some(user) = self.member() else {
            return self.authorize(now_unix_ms);
        };
        let (scope, held) = held_on(database, user, resource)
            .await
            .map_err(|cause| failed(&cause))?
            .ok_or(Denied::NotFound)?;
        let need = O::OPERATION.member_role().ok_or(Denied::Forbidden)?;
        if held < need {
            return Err(Denied::Forbidden);
        }
        let actor = self.acting(O::OPERATION, now_unix_ms)?.clone();
        Ok(Authorized {
            actor: Cow::Owned(actor.requiring(Need {
                user,
                scope,
                role: need,
            })),
            operation: PhantomData,
        })
    }

    /// A permit to list, and what the listing is narrowed to.
    ///
    /// # Errors
    ///
    /// [`Denied`] naming why not.
    pub async fn authorize_listing(
        &self,
        database: &Database,
        now_unix_ms: i64,
    ) -> Result<(Authorized<'_, ops::Read>, Visibility), Denied> {
        let grants = if let Principal::Token(token) = &self.principal {
            token_grants(database, &token.holder)
                .await
                .map_err(|cause| failed(&cause))?
        } else if let Some(user) = self.member() {
            database
                .grants_of_user(user)
                .await
                .map_err(|cause| failed(&cause))?
        } else {
            return Ok((self.authorize(now_unix_ms)?, Visibility::All));
        };
        let permit = Authorized {
            actor: Cow::Borrowed(&self.actor),
            operation: PhantomData,
        };
        Ok((permit, Visibility::Granted(grants)))
    }

    /// Whether the token of `holder` may do `operation` on `resource`, and
    /// what a member's grant must still give when a change is written.
    async fn token_may(
        &self,
        database: &Database,
        holder: &TokenHolder,
        operation: Operation,
        resource: Resource,
    ) -> Result<Option<Need>, Denied> {
        let project = project_of(database, resource)
            .await
            .map_err(|cause| failed(&cause))?;
        // Another project looks like nothing at all.
        if project != Some(holder.token.project) {
            return Err(Denied::NotFound);
        }
        let user = holder.user.id;
        let member = match holder.user.role {
            Role::Owner => false,
            Role::Member => true,
            // A role this build does not know may do nothing.
            _ => return Err(Denied::Forbidden),
        };
        let held = if member {
            Some(
                held_on(database, user, resource)
                    .await
                    .map_err(|cause| failed(&cause))?
                    .ok_or(Denied::NotFound)?,
            )
        } else {
            None
        };
        let need = operation.member_role().ok_or(Denied::Forbidden)?;
        let ceiling = match holder.token.access {
            TokenAccess::Write => GrantRole::Developer,
            _ => GrantRole::Viewer,
        };
        if need > ceiling || held.is_some_and(|(_, role)| role < need) {
            return Err(Denied::Forbidden);
        }
        Ok(held.map(|(scope, _)| Need {
            user,
            scope,
            role: need,
        }))
    }

    /// Refuses root without a session, for a handler that looks a resource
    /// up before it asks for a permit: the lookup must not tell root
    /// whether it is there.
    ///
    /// # Errors
    ///
    /// [`Denied::SignInRequired`] for root without a session.
    pub const fn not_bare_root(&self) -> Result<(), Denied> {
        match self.principal {
            Principal::Root => Err(Denied::SignInRequired),
            _ => Ok(()),
        }
    }

    /// Refuses an API token, for what would outlive it, such as making
    /// another secret.
    ///
    /// # Errors
    ///
    /// [`Denied::Forbidden`] for an API token.
    pub fn not_a_token(&self) -> Result<(), Denied> {
        match self.principal {
            Principal::Token(_) => Err(Denied::Forbidden),
            _ => Ok(()),
        }
    }

    /// The user of a signed-in member.
    fn member(&self) -> Option<UserId> {
        match &self.principal {
            Principal::User(found) if found.session.user.role == Role::Member => {
                Some(found.session.user.id)
            }
            _ => None,
        }
    }

    /// The actor of a signed-in user doing `operation`, in sudo mode when
    /// it needs that.
    fn acting(&self, operation: Operation, now_unix_ms: i64) -> Result<&Actor, Denied> {
        let Principal::User(found) = &self.principal else {
            return Err(Denied::SignInRequired);
        };
        if !operation.needs_sudo() {
            return Ok(&self.actor);
        }
        if !found.session.in_sudo(now_unix_ms) {
            return Err(Denied::ReauthRequired);
        }
        Ok(&self.sudo_actor)
    }

    /// The actor to audit `operation` under at `now_unix_ms`, if this
    /// caller may do it.
    fn check(&self, operation: Operation, now_unix_ms: i64) -> Result<&Actor, Denied> {
        match &self.principal {
            Principal::Root if operation.emergency() => Ok(&self.actor),
            Principal::Root => Err(Denied::SignInRequired),
            // A token passes only where a resource is named.
            Principal::Token(_) => Err(Denied::Forbidden),
            Principal::User(_) if operation.root_only() => Err(Denied::Forbidden),
            Principal::User(found) => match found.session.user.role {
                Role::Owner => self.acting(operation, now_unix_ms),
                // A member's own account; everything else goes by a grant.
                Role::Member if operation == Operation::ChangeOwnCredentials => {
                    self.acting(operation, now_unix_ms)
                }
                // A role this build does not know may do nothing.
                _ => Err(Denied::Forbidden),
            },
        }
    }
}

/// [`Denied::Failed`], after saying why.
fn failed(cause: &DbError) -> Denied {
    error!(error = %cause, "reading a member's grants failed");
    Denied::Failed
}

/// The scope `resource` is in and the role `user` holds there; `None` when
/// there is no such resource or no role.
async fn held_on(
    database: &Database,
    user: UserId,
    resource: Resource,
) -> Result<Option<(Scope, GrantRole)>, DbError> {
    let scope = match resource {
        Resource::Project(id) => Scope::Project(id),
        Resource::ProjectView(id) => {
            let grants = database.grants_of_user(user).await?;
            let held = grants
                .iter()
                .filter(|grant| grant.project == id)
                .max_by_key(|grant| grant.role);
            // The write check needs a scope; looking changes nothing.
            return Ok(held.map(|grant| {
                let scope = grant
                    .environment
                    .map_or(Scope::Project(id), Scope::Environment);
                (scope, grant.role)
            }));
        }
        Resource::Environment(id) => Scope::Environment(id),
        Resource::App(id) => match app_scope(database, id).await? {
            Some(scope) => scope,
            None => return Ok(None),
        },
        Resource::Domain(id) => match database.domain(id).await?.and_then(|found| found.app_id) {
            Some(app) => match app_scope(database, app).await? {
                Some(scope) => scope,
                None => return Ok(None),
            },
            // The panel's own domain is in no project.
            None => return Ok(None),
        },
        Resource::Deployment(id) => match database.deployment(id).await? {
            Some(deployment) => match app_scope(database, deployment.app_id).await? {
                Some(scope) => scope,
                None => return Ok(None),
            },
            None => return Ok(None),
        },
    };
    Ok(database
        .granted_role(user, scope)
        .await?
        .map(|role| (scope, role)))
}

/// The project `resource` is in; `None` when there is no such resource.
async fn project_of(database: &Database, resource: Resource) -> Result<Option<ProjectId>, DbError> {
    let scope = match resource {
        Resource::Project(id) | Resource::ProjectView(id) => return Ok(Some(id)),
        Resource::Environment(id) => Some(Scope::Environment(id)),
        Resource::App(id) => app_scope(database, id).await?,
        Resource::Domain(id) => match database.domain(id).await?.and_then(|found| found.app_id) {
            Some(app) => app_scope(database, app).await?,
            None => None,
        },
        Resource::Deployment(id) => match database.deployment(id).await? {
            Some(deployment) => app_scope(database, deployment.app_id).await?,
            None => None,
        },
    };
    Ok(match scope {
        Some(Scope::Project(id)) => Some(id),
        Some(Scope::Environment(id)) => database
            .environment(id)
            .await?
            .map(|environment| environment.project_id),
        None => None,
    })
}

/// What a token's listings are narrowed to: its project, and in it what its
/// user may see.
async fn token_grants(database: &Database, holder: &TokenHolder) -> Result<Vec<Grant>, DbError> {
    let project = holder.token.project;
    if holder.user.role == Role::Owner {
        return Ok(vec![Grant {
            user: holder.user.id,
            username: holder.user.username.clone(),
            project,
            environment: None,
            role: GrantRole::Admin,
        }]);
    }
    let mut grants = database.grants_of_user(holder.user.id).await?;
    grants.retain(|grant| grant.project == project);
    Ok(grants)
}

/// The environment of the app `id`.
async fn app_scope(database: &Database, id: AppId) -> Result<Option<Scope>, DbError> {
    Ok(database
        .app(id)
        .await?
        .map(|app| Scope::Environment(app.environment_id)))
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use axum::http::HeaderValue;
    use rakitra_auth::{NewPassword, PasswordHash, SessionToken};
    use rakitra_core::AppRuntime;
    use rakitra_db::{NewApp, NewSession, ServerRole, SignInProof};
    use secrecy::{ExposeSecret, SecretString};

    use super::*;
    use crate::session::{ABSOLUTE_TIMEOUT_MS, IDLE_TIMEOUT_MS, SUDO_WINDOW_MS};

    const NOW: i64 = 1_796_947_200_000;
    const ALL: [Operation; 22] = [
        Operation::Read,
        Operation::Change,
        Operation::Administer,
        Operation::ManageMembers,
        Operation::DeleteProject,
        Operation::RelaxContainer,
        Operation::RelaxNetwork,
        Operation::ViewSecret,
        Operation::RestoreDatabase,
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
            ops::Administer::OPERATION,
            ops::ManageMembers::OPERATION,
            ops::DeleteProject::OPERATION,
            ops::RelaxContainer::OPERATION,
            ops::RelaxNetwork::OPERATION,
            ops::ViewSecret::OPERATION,
            ops::RestoreDatabase::OPERATION,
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
                Operation::ManageMembers,
                Operation::DeleteProject,
                Operation::RelaxContainer,
                Operation::RelaxNetwork,
                Operation::ViewSecret,
                Operation::RestoreDatabase,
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
        // While the panel is public the factor cannot be removed at all.
        f.db.set_setting(&panel::MODE_KEY.parse().unwrap(), "private")
            .await
            .unwrap();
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
        f.db.set_setting(&panel::MODE_KEY.parse().unwrap(), "public")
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

    /// A member `dev`, signed in, beside `ops`: two projects, `shop` with the
    /// environments `prod` and `staging` and an app in each, and `other`
    /// with one app.
    struct Members {
        f: Fixture,
        dev: UserId,
        token: SessionToken,
        shop: ProjectId,
        other: ProjectId,
        prod: EnvironmentId,
        staging: EnvironmentId,
        web: AppId,
        worker: AppId,
        foreign: AppId,
    }

    async fn members() -> Members {
        let f = fixture().await;
        let owner = actor("ops", "socket");
        let server =
            f.db.add_server(&owner, &"main".parse().unwrap(), ServerRole::Main)
                .await
                .unwrap()
                .id;
        let mut projects = Vec::new();
        for name in ["shop", "other"] {
            let project =
                f.db.create_project(&owner, &name.parse().unwrap())
                    .await
                    .unwrap();
            projects.push(project.id);
        }
        let mut apps = Vec::new();
        let mut environments = Vec::new();
        for (project, environment, app) in [
            (projects[0], "prod", "web"),
            (projects[0], "staging", "worker"),
            (projects[1], "prod", "foreign"),
        ] {
            let environment =
                f.db.create_environment(&owner, project, &environment.parse().unwrap())
                    .await
                    .unwrap()
                    .id;
            let new = NewApp {
                environment_id: environment,
                server_id: server,
                name: app.parse().unwrap(),
                memory: None,
                cpu: None,
                runtime: AppRuntime::Native,
            };
            apps.push(f.db.create_app(&owner, &new).await.unwrap().id);
            environments.push(environment);
        }
        let record = f.db.sign_in_record("ops").await.unwrap().unwrap();
        let hash = record.1.unwrap();
        let dev =
            f.db.create_user(&owner, &"dev".parse().unwrap(), Role::Member, &hash)
                .await
                .unwrap()
                .id;
        let token = SessionToken::generate().unwrap();
        let new = NewSession {
            token: token.hash(),
            at_unix_ms: NOW,
            expires_at_unix_ms: NOW + ABSOLUTE_TIMEOUT_MS,
            idle_timeout_ms: IDLE_TIMEOUT_MS,
            sudo_until_unix_ms: Some(NOW + SUDO_WINDOW_MS),
            user_agent: None,
        };
        f.db.sign_in_with(&owner, dev, &hash, SignInProof::Password, new)
            .await
            .unwrap()
            .unwrap();
        Members {
            dev,
            token,
            shop: projects[0],
            other: projects[1],
            prod: environments[0],
            staging: environments[1],
            web: apps[0],
            worker: apps[1],
            foreign: apps[2],
            f,
        }
    }

    impl Members {
        async fn grant(&self, scope: Scope, role: GrantRole) {
            self.f
                .db
                .set_grant(&actor("ops", "socket"), self.dev, scope, role)
                .await
                .unwrap();
        }

        async fn dev(&self) -> Caller {
            caller(&self.f, 1000, &bearer(&self.token)).await.unwrap()
        }

        /// What `dev` gets for `O` on `resource` at `at`.
        async fn ask<O: Op>(&self, resource: Resource, at: i64) -> Result<(), Denied> {
            let dev = self.dev().await;
            dev.authorize_on::<O>(&self.f.db, resource, at)
                .await
                .map(drop)
        }
    }

    #[tokio::test]
    async fn a_member_without_a_grant_finds_nothing() {
        let m = members().await;

        for resource in [
            Resource::Project(m.shop),
            Resource::ProjectView(m.shop),
            Resource::Environment(m.prod),
            Resource::App(m.web),
            Resource::App(AppId::generate()),
            Resource::Domain(DomainId::generate()),
            Resource::Deployment(DeploymentId::generate()),
        ] {
            let got = m.ask::<ops::Read>(resource, NOW + 1).await;

            assert_eq!(got, Err(Denied::NotFound), "{resource:?}");
        }
    }

    #[tokio::test]
    async fn a_member_may_nothing_without_naming_a_resource_but_their_own_account() {
        let m = members().await;
        m.grant(Scope::Project(m.shop), GrantRole::Admin).await;
        let dev = m.dev().await;

        for operation in ALL {
            let got = dev.check(operation, NOW + 1);

            if operation == Operation::ChangeOwnCredentials {
                assert!(got.is_ok());
            } else {
                assert_eq!(got.unwrap_err(), Denied::Forbidden, "{operation:?}");
            }
        }
    }

    #[tokio::test]
    async fn each_grant_role_stops_where_the_next_begins() {
        for (role, change, administer) in [
            (GrantRole::Viewer, false, false),
            (GrantRole::Developer, true, false),
            (GrantRole::Admin, true, true),
        ] {
            let m = members().await;
            m.grant(Scope::Environment(m.prod), role).await;
            let app = Resource::App(m.web);
            let allowed = |yes: bool| {
                if yes { Ok(()) } else { Err(Denied::Forbidden) }
            };

            assert_eq!(m.ask::<ops::Read>(app, NOW + 1).await, Ok(()), "{role:?}");
            assert_eq!(m.ask::<ops::Change>(app, NOW + 1).await, allowed(change));
            assert_eq!(
                m.ask::<ops::Administer>(app, NOW + 1).await,
                allowed(administer)
            );
            assert_eq!(
                m.ask::<ops::ViewSecret>(app, NOW + 1).await,
                allowed(administer)
            );
            // What no grant gives.
            assert_eq!(
                m.ask::<ops::RelaxNetwork>(app, NOW + 1).await,
                Err(Denied::Forbidden)
            );
        }
    }

    #[tokio::test]
    async fn an_admin_needs_sudo_mode_as_an_owner_does() {
        let m = members().await;
        m.grant(Scope::Environment(m.prod), GrantRole::Admin).await;
        let app = Resource::App(m.web);

        let got = m.ask::<ops::ViewSecret>(app, NOW + SUDO_WINDOW_MS).await;

        assert_eq!(got, Err(Denied::ReauthRequired));
    }

    #[tokio::test]
    async fn an_environment_grant_shows_nothing_beside_it() {
        let m = members().await;
        m.grant(Scope::Environment(m.prod), GrantRole::Admin).await;

        for resource in [
            Resource::App(m.worker),
            Resource::App(m.foreign),
            Resource::Environment(m.staging),
            Resource::Project(m.shop),
            Resource::ProjectView(m.other),
        ] {
            let got = m.ask::<ops::Read>(resource, NOW + 1).await;

            assert_eq!(got, Err(Denied::NotFound), "{resource:?}");
        }
        let view = Resource::ProjectView(m.shop);
        assert_eq!(m.ask::<ops::Read>(view, NOW + 1).await, Ok(()));
    }

    #[tokio::test]
    async fn a_permit_for_two_apps_needs_the_grant_on_each() {
        let m = members().await;
        m.grant(Scope::Environment(m.prod), GrantRole::Developer)
            .await;
        m.grant(Scope::Environment(m.staging), GrantRole::Developer)
            .await;
        let dev = m.dev().await;
        let web = dev
            .authorize_on::<ops::Change>(&m.f.db, Resource::App(m.web), NOW + 1)
            .await
            .unwrap();
        let worker = dev
            .authorize_on::<ops::Change>(&m.f.db, Resource::App(m.worker), NOW + 1)
            .await
            .unwrap();

        let both = web.and(&worker);

        let scopes: Vec<_> = both.actor().needs().iter().map(|need| need.scope).collect();
        assert_eq!(
            scopes,
            [Scope::Environment(m.prod), Scope::Environment(m.staging)]
        );
    }

    #[tokio::test]
    async fn a_permit_writes_nothing_once_its_grant_is_gone() {
        let m = members().await;
        let scope = Scope::Environment(m.prod);
        m.grant(scope, GrantRole::Admin).await;
        let dev = m.dev().await;
        let permit = dev
            .authorize_on::<ops::Administer>(&m.f.db, Resource::App(m.web), NOW + 1)
            .await
            .unwrap();
        m.grant(scope, GrantRole::Developer).await;

        let lowered = m.f.db.delete_app(permit.actor(), m.web).await;

        assert!(
            matches!(lowered, Err(DbError::NotFound { what: "grant" })),
            "{lowered:?}"
        );
        assert!(m.f.db.app(m.web).await.unwrap().is_some());
    }

    #[tokio::test]
    async fn a_member_lists_what_their_grants_cover() {
        let m = members().await;
        m.grant(Scope::Environment(m.prod), GrantRole::Viewer).await;
        let dev = m.dev().await;

        let (_, seen) = dev.authorize_listing(&m.f.db, NOW + 1).await.unwrap();

        assert!(!seen.is_all());
        assert!(seen.project(m.shop));
        assert!(!seen.project(m.other));
        assert!(seen.environment(m.shop, m.prod));
        assert!(!seen.environment(m.shop, m.staging));
    }

    #[tokio::test]
    async fn an_owner_lists_everything() {
        let f = fixture().await;
        let user = caller(&f, 1000, &bearer(&f.token)).await.unwrap();

        let (_, seen) = user.authorize_listing(&f.db, NOW + 1).await.unwrap();

        assert!(seen.is_all());
        assert!(seen.project(ProjectId::generate()));
    }
}
