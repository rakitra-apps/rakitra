//! What is asked over the page: a yes or no, or fields to fill in.

use ratatui::crossterm::event::{KeyCode, KeyEvent};
use secrecy::SecretString;
use zeroize::Zeroizing;

use super::access::{self, Named};
use super::act::{Action, Shown, Verb};
use super::screen::{AppRef, Command};
use super::server::{self, Engine, Kind, ServerRef};
use super::settings;

/// The most bytes of one field. Each buffer has this much from the start,
/// so that typing a secret leaves no copies behind.
const MAX_FIELD: usize = 8 * 1024;

pub(super) struct Field {
    pub(super) label: &'static str,
    value: Zeroizing<String>,
    /// Shown as dots.
    pub(super) secret: bool,
}

impl Field {
    fn filled(label: &'static str, value: &str) -> Self {
        let mut field = Self::new(label, false);
        value.chars().for_each(|character| field.push(character));
        field
    }

    fn new(label: &'static str, secret: bool) -> Self {
        Self {
            label,
            value: Zeroizing::new(String::with_capacity(MAX_FIELD)),
            secret,
        }
    }

    /// What is on screen.
    pub(super) fn shown(&self) -> String {
        if self.secret {
            "•".repeat(self.value.chars().count())
        } else {
            self.value.to_string()
        }
    }

    fn push(&mut self, text: char) {
        if self.value.len().saturating_add(text.len_utf8()) <= MAX_FIELD {
            self.value.push(text);
        }
    }
}

/// What the fields of a form are for.
#[derive(Debug)]
pub(super) enum Purpose {
    /// The password for sudo mode.
    Password(Action),
    /// The second factor for sudo mode.
    Code {
        password: SecretString,
        retry: Action,
    },
    Domain(AppRef),
    Var(AppRef),
    /// The app, and the apps a connection can reach, by name and id.
    Connection(AppRef, Vec<(String, String)>),
    PanelDomain,
    Pull(ServerRef, Engine),
    /// A new volume or network.
    Resource(ServerRef, Engine, Kind),
    /// The value of a secret or config.
    Item(ServerRef, Kind),
    User,
    /// A new password for the user at this path.
    UserPassword {
        path: String,
        username: String,
    },
    /// The project's id, and its environments.
    Grant(String, Vec<Named>),
    /// The projects a token can be for.
    Token(Vec<Named>),
}

pub(super) struct Form {
    pub(super) title: &'static str,
    pub(super) fields: Vec<Field>,
    pub(super) focus: usize,
    /// Why the last try was not sent.
    pub(super) error: Option<String>,
    purpose: Purpose,
}

impl Form {
    fn new(title: &'static str, fields: Vec<Field>, purpose: Purpose) -> Self {
        Self {
            title,
            fields,
            focus: 0,
            error: None,
            purpose,
        }
    }

    pub(super) fn password(retry: Action) -> Self {
        Self::new(
            "This needs your password again",
            vec![Field::new("Password", true)],
            Purpose::Password(retry),
        )
    }

    pub(super) fn code(password: SecretString, retry: Action) -> Self {
        Self::new(
            "A second factor is needed",
            vec![Field::new("TOTP or recovery code", true)],
            Purpose::Code { password, retry },
        )
    }

    pub(super) fn domain(app: AppRef) -> Self {
        Self::new(
            "Add a domain",
            vec![
                Field::new("Host", false),
                Field::new("Redirect to (optional)", false),
            ],
            Purpose::Domain(app),
        )
    }

    /// A new env var, or with `name` a new value for one.
    pub(super) fn var(app: AppRef, name: Option<&str>) -> Self {
        let mut form = Self::new(
            "Set an env var",
            vec![
                Field::filled("Name", name.unwrap_or_default()),
                Field::new("Value", true),
            ],
            Purpose::Var(app),
        );
        form.focus = usize::from(name.is_some());
        form
    }

    pub(super) fn connection(app: AppRef, apps: Vec<(String, String)>) -> Self {
        Self::new(
            "Add a connection",
            vec![
                Field::new("Name", false),
                Field::new("App name or ip:port", false),
            ],
            Purpose::Connection(app, apps),
        )
    }

    pub(super) fn panel_domain() -> Self {
        Self::new(
            "Set the panel's domain",
            vec![Field::new("Host", false)],
            Purpose::PanelDomain,
        )
    }

    pub(super) fn pull(server: ServerRef, engine: Engine) -> Self {
        Self::new(
            "Pull an image",
            vec![Field::new("Image", false)],
            Purpose::Pull(server, engine),
        )
    }

    pub(super) fn resource(server: ServerRef, engine: Engine, kind: Kind) -> Self {
        let mut fields = vec![Field::new("Name", false)];
        let title = if kind == Kind::Networks {
            fields.push(Field::new("Internal (y/n)", false));
            "Create a network"
        } else {
            "Create a volume"
        };
        Self::new(title, fields, Purpose::Resource(server, engine, kind))
    }

    /// A new secret or config, or with `name` a new value for one.
    pub(super) fn item(server: ServerRef, kind: Kind, name: Option<&str>) -> Self {
        let secret = kind == Kind::Secrets;
        let title = if secret {
            "Set a secret"
        } else {
            "Set a config"
        };
        let mut form = Self::new(
            title,
            vec![
                Field::filled("Name", name.unwrap_or_default()),
                Field::new("Value", secret),
            ],
            Purpose::Item(server, kind),
        );
        form.focus = usize::from(name.is_some());
        form
    }

    pub(super) fn user() -> Self {
        Self::new(
            "Add a user",
            vec![
                Field::new("Username", false),
                Field::new("Password", true),
                Field::new("Role: member or owner (optional)", false),
            ],
            Purpose::User,
        )
    }

    pub(super) fn user_password(path: String, username: String) -> Self {
        Self::new(
            "Set a new password",
            vec![Field::new("New password", true)],
            Purpose::UserPassword { path, username },
        )
    }

    pub(super) fn grant(project_id: String, environments: Vec<Named>) -> Self {
        Self::new(
            "Give a role",
            vec![
                Field::new("Username", false),
                Field::new("Role: viewer, developer or admin", false),
                Field::new("Environment (optional)", false),
            ],
            Purpose::Grant(project_id, environments),
        )
    }

    pub(super) fn token(projects: Vec<Named>) -> Self {
        Self::new(
            "Make an API token",
            vec![
                Field::new("Name", false),
                Field::new("Project", false),
                Field::new("Access: read or write (optional)", false),
                Field::new("Days, 1 to 365 (optional)", false),
            ],
            Purpose::Token(projects),
        )
    }

    /// The text of field `at`.
    fn text(&self, at: usize) -> &str {
        self.fields.get(at).map_or("", |field| field.value.as_str())
    }

    /// The change the fields ask for, or why there is none.
    fn change(&self) -> Result<Command, String> {
        let secret = |at: usize| SecretString::from(self.text(at));
        let action = match &self.purpose {
            Purpose::Password(retry) => {
                return Ok(Command::Reauth {
                    password: secret(0),
                    code: None,
                    retry: retry.clone(),
                });
            }
            Purpose::Code { password, retry } => {
                return Ok(Command::Reauth {
                    password: password.clone(),
                    code: Some(secret(0)),
                    retry: retry.clone(),
                });
            }
            Purpose::Domain(app) => settings::add_domain(app, self.text(0), self.text(1)),
            Purpose::Var(app) => settings::set_var(app, self.text(0), &secret(1)),
            Purpose::Connection(app, apps) => {
                settings::add_connection(app, self.text(0), self.text(1), apps)
            }
            Purpose::PanelDomain => settings::panel_domain(self.text(0)),
            Purpose::Pull(server, engine) => server::pull(server, *engine, self.text(0)),
            Purpose::Resource(server, engine, kind) => {
                server::create(server, *engine, *kind, self.text(0), self.text(1))
            }
            Purpose::Item(server, kind) => {
                server::set_item(server, *kind, self.text(0), &secret(1))
            }
            Purpose::User => access::add_user(self.text(0), secret(1), self.text(2)),
            Purpose::UserPassword { path, username } => Ok(Action::new(
                Verb::Password(secret(0)),
                path.clone(),
                format!("Set the password of {username}."),
            )),
            Purpose::Grant(project_id, environments) => access::add_grant(
                project_id,
                self.text(0),
                self.text(1),
                self.text(2),
                environments,
            ),
            Purpose::Token(projects) => access::add_token(
                self.text(0),
                self.text(1),
                self.text(2),
                self.text(3),
                projects,
            ),
        };
        action.map(Command::Act)
    }
}

pub(super) enum Modal {
    /// Done only on `y`.
    Confirm {
        question: String,
        then: Action,
    },
    Form(Form),
    /// A value shown until a key is pressed.
    Reveal(Shown),
}

// By hand: a value shown is never in a debug print.
impl std::fmt::Debug for Modal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Confirm { question, .. } => f.debug_tuple("Confirm").field(question).finish(),
            Self::Form(form) => f.debug_tuple("Form").field(&form.title).finish(),
            Self::Reveal(shown) => f.debug_tuple("Reveal").field(&shown.title).finish(),
        }
    }
}

impl Modal {
    /// What a key does to the modal: what stays open, and what to do.
    pub(super) fn key(self, key: KeyEvent) -> (Option<Self>, Command) {
        match self {
            Self::Confirm { then, .. } => match key.code {
                KeyCode::Char('y' | 'Y') => (None, Command::Act(then)),
                _ => (None, Command::None),
            },
            Self::Reveal(_) => (None, Command::None),
            Self::Form(mut form) => {
                let last = form.fields.len().saturating_sub(1);
                match key.code {
                    KeyCode::Esc => return (None, Command::None),
                    KeyCode::Enter if form.focus >= last => match form.change() {
                        Ok(command) => return (None, command),
                        Err(error) => form.error = Some(error),
                    },
                    KeyCode::Enter | KeyCode::Tab | KeyCode::Down => {
                        form.focus = form.focus.saturating_add(1).min(last);
                    }
                    KeyCode::BackTab | KeyCode::Up => form.focus = form.focus.saturating_sub(1),
                    KeyCode::Backspace => {
                        if let Some(field) = form.fields.get_mut(form.focus) {
                            field.value.pop();
                        }
                    }
                    KeyCode::Char(text) => {
                        if let Some(field) = form.fields.get_mut(form.focus) {
                            field.push(text);
                        }
                    }
                    _ => {}
                }
                (Some(Self::Form(form)), Command::None)
            }
        }
    }

    /// Text pasted goes into the field as it is, its last line end aside:
    /// it never presses a key.
    pub(super) fn paste(&mut self, text: &str) {
        if let Self::Form(form) = self
            && let Some(field) = form.fields.get_mut(form.focus)
        {
            for character in text.trim_end_matches(['\r', '\n']).chars() {
                field.push(character);
            }
        }
    }
}
