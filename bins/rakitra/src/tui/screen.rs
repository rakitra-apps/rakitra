//! What a page of the terminal UI holds: where it is, what it shows and
//! what a key asks for. No input, output or network here.

use rakitra_api::AppListing;
use secrecy::SecretString;

use super::act::Action;
use super::server::{Engine, Kind, ServerRef};

/// How a cell or a message reads. Each has a word of its own on screen,
/// so colour is never the only sign.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Tone {
    Plain,
    Good,
    Bad,
    Warn,
    Info,
    Muted,
}

/// The app a page is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct AppRef {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) runtime: String,
}

impl From<&AppListing> for AppRef {
    fn from(app: &AppListing) -> Self {
        Self {
            id: app.id.clone(),
            name: app.name.clone(),
            runtime: app.runtime.clone(),
        }
    }
}

/// What is shown of one app.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Tab {
    Logs,
    Deployments,
    Releases,
    Domains,
    Env,
    Connections,
}

impl Tab {
    pub(super) const ALL: [Self; 6] = [
        Self::Logs,
        Self::Deployments,
        Self::Releases,
        Self::Domains,
        Self::Env,
        Self::Connections,
    ];

    pub(super) const fn name(self) -> &'static str {
        match self {
            Self::Logs => "Logs",
            Self::Deployments => "Deployments",
            Self::Releases => "Releases",
            Self::Domains => "Domains",
            Self::Env => "Env",
            Self::Connections => "Connections",
        }
    }

    /// The tab `steps` to the right, round the end.
    pub(super) fn step(self, steps: usize) -> Self {
        let at = Self::ALL.iter().position(|tab| *tab == self).unwrap_or(0);
        let next = at.saturating_add(steps).checked_rem(Self::ALL.len());
        next.and_then(|next| Self::ALL.get(next).copied())
            .unwrap_or(self)
    }
}

/// The database a page is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DatabaseRef {
    pub(super) id: String,
    pub(super) name: String,
}

/// A project, as the page of its members names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ProjectRef {
    pub(super) id: String,
    pub(super) name: String,
}

/// What is shown of your own account.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AccountTab {
    Tokens,
    Passkeys,
}

impl AccountTab {
    pub(super) const ALL: [Self; 2] = [Self::Tokens, Self::Passkeys];

    pub(super) const fn name(self) -> &'static str {
        match self {
            Self::Tokens => "API tokens",
            Self::Passkeys => "Passkeys",
        }
    }

    /// The other tab: with two, every step is to it.
    pub(super) const fn other(self) -> Self {
        match self {
            Self::Tokens => Self::Passkeys,
            Self::Passkeys => Self::Tokens,
        }
    }
}

/// Where the UI is. The pages opened before it are kept to go back to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Page {
    /// Every app.
    Apps,
    /// One app.
    App(AppRef, Tab),
    /// What the build of a deployment printed.
    Build(AppRef, String),
    /// The panel's address and access.
    Panel,
    /// Every server.
    Servers,
    /// What one server holds, of the engine chosen.
    Server(ServerRef, Kind, Engine),
    /// The log of a container or service of a server, at this path.
    ServerLog(ServerRef, String, String),
    /// Every managed database.
    Databases,
    /// The backups of a database, or else every backup.
    Backups(Option<DatabaseRef>),
    /// Every user.
    Users,
    /// Who holds a role in a project.
    Members(ProjectRef),
    /// Your own tokens and passkeys.
    Account(AccountTab),
}

/// What a row stands for: what the keys of its page act on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Item {
    App(AppRef),
    Deployment(String),
    Release {
        id: String,
        live: bool,
    },
    Domain {
        id: String,
        host: String,
    },
    Var(String),
    Connection(String),
    Server(ServerRef),
    /// Something a server holds: its name, and its id or else its name.
    Resource {
        name: String,
        id: String,
    },
    Database(DatabaseRef),
    Backup {
        id: String,
        stored: bool,
    },
    User {
        id: String,
        username: String,
    },
    Grant {
        username: String,
        environment_id: Option<String>,
    },
    Token {
        id: String,
        name: String,
    },
    Passkey {
        id: String,
        name: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Row {
    pub(super) cells: Vec<(String, Tone)>,
    pub(super) item: Item,
}

/// The body of a page.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Content {
    /// Lines above the table. Without a table they are the page, and it
    /// follows their end.
    pub(super) lines: Vec<(String, Tone)>,
    /// The column names; empty when the page is text only.
    pub(super) header: &'static [&'static str],
    pub(super) rows: Vec<Row>,
}

impl Content {
    /// A page of one line of text.
    pub(super) fn message(text: &str) -> Self {
        Self {
            lines: vec![(text.to_owned(), Tone::Muted)],
            ..Self::default()
        }
    }
}

/// What a key asks the session to do.
#[derive(Debug)]
pub(super) enum Command {
    None,
    Quit,
    /// Ask for what the page shows.
    Reload,
    /// Change something, then ask again.
    Act(Action),
    /// Re-enter sudo mode, then do `retry`.
    Reauth {
        password: SecretString,
        code: Option<SecretString>,
        retry: Action,
    },
}
