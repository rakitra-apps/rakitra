//! What is asked over the page: a yes or no, or fields to fill in.

use ratatui::crossterm::event::{KeyCode, KeyEvent};
use secrecy::SecretString;
use zeroize::Zeroizing;

use super::act::Action;
use super::screen::Command;

/// The most bytes of one field. Each buffer has this much from the start,
/// so that typing a secret leaves no copies behind.
const MAX_FIELD: usize = 8 * 1024;

#[derive(Debug)]
pub(super) struct Field {
    pub(super) label: &'static str,
    value: Zeroizing<String>,
    /// Shown as dots.
    pub(super) secret: bool,
}

impl Field {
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

    fn secret_value(&self) -> SecretString {
        SecretString::from(self.value.as_str())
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
}

#[derive(Debug)]
pub(super) struct Form {
    pub(super) title: &'static str,
    pub(super) fields: Vec<Field>,
    pub(super) focus: usize,
    purpose: Purpose,
}

impl Form {
    pub(super) fn password(retry: Action) -> Self {
        Self {
            title: "This needs your password again",
            fields: vec![Field::new("Password", true)],
            focus: 0,
            purpose: Purpose::Password(retry),
        }
    }

    pub(super) fn code(password: SecretString, retry: Action) -> Self {
        Self {
            title: "A second factor is needed",
            fields: vec![Field::new("TOTP or recovery code", true)],
            focus: 0,
            purpose: Purpose::Code { password, retry },
        }
    }

    fn submit(self) -> Command {
        let first = self.fields.first().map(Field::secret_value);
        match (self.purpose, first) {
            (Purpose::Password(retry), Some(password)) => Command::Reauth {
                password,
                code: None,
                retry,
            },
            (Purpose::Code { password, retry }, code) => Command::Reauth {
                password,
                code,
                retry,
            },
            (Purpose::Password(_), None) => Command::None,
        }
    }
}

#[derive(Debug)]
pub(super) enum Modal {
    /// Done only on `y`.
    Confirm {
        question: String,
        then: Action,
    },
    Form(Form),
}

impl Modal {
    /// What a key does to the modal: what stays open, and what to do.
    pub(super) fn key(self, key: KeyEvent) -> (Option<Self>, Command) {
        match self {
            Self::Confirm { then, .. } => match key.code {
                KeyCode::Char('y' | 'Y') => (None, Command::Act(then)),
                _ => (None, Command::None),
            },
            Self::Form(mut form) => {
                let last = form.fields.len().saturating_sub(1);
                match key.code {
                    KeyCode::Esc => return (None, Command::None),
                    KeyCode::Enter if form.focus >= last => return (None, form.submit()),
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
