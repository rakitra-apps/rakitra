//! What a page of the terminal UI holds: where it is, what it shows and
//! what a key asks for. No input, output or network here.

use rakitra_api::AppListing;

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

/// Where the UI is. The pages opened before it are kept to go back to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Page {
    /// Every app.
    Apps,
}

/// What a row stands for: what the keys of its page act on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Item {
    App(AppRef),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Row {
    pub(super) cells: Vec<(String, Tone)>,
    pub(super) item: Item,
}

/// The body of a page.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Content {
    /// Lines above the table, such as a state of the whole page.
    pub(super) lines: Vec<(String, Tone)>,
    /// The column names; empty when the page is text only.
    pub(super) header: &'static [&'static str],
    pub(super) rows: Vec<Row>,
}

/// What a key asks the session to do.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Command {
    None,
    Quit,
    Reload,
}
