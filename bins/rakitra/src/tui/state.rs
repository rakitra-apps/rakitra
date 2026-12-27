//! What the UI shows and remembers, and what each key does.

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use rakitra_api::AppListing;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::widgets::TableState;

use super::app::{self, Build};
use super::apps::Stats;
use super::modal::Modal;
use super::screen::{AppRef, Command, Content, Item, Page, Tab, Tone};

/// How many lines `PgUp` and `PgDn` move a text page.
const PAGE_LINES: usize = 10;

#[derive(Debug)]
pub(super) struct State {
    /// The name of the remote.
    pub(super) remote: String,
    /// The page shown.
    pub(super) page: Page,
    /// The pages it was opened from, with the row selected on each.
    before: Vec<(Page, Option<usize>)>,
    pub(super) content: Content,
    pub(super) table: TableState,
    /// How far up from its end a text page is.
    pub(super) scroll: usize,
    pub(super) notice: Option<(String, Tone)>,
    pub(super) modal: Option<Modal>,
    pub(super) apps: Vec<AppListing>,
    pub(super) stats: HashMap<String, Stats>,
    /// Apps whose numbers are still to be asked.
    pub(super) queue: VecDeque<AppListing>,
    pub(super) build: Build,
    /// When the page was last asked for.
    pub(super) loaded: Instant,
}

pub(super) fn is_interrupt(key: KeyEvent) -> bool {
    key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c')
}

impl State {
    pub(super) fn new(remote: String) -> Self {
        Self {
            remote,
            page: Page::Apps,
            before: Vec::new(),
            content: Content::default(),
            table: TableState::default(),
            scroll: 0,
            notice: None,
            modal: None,
            apps: Vec::new(),
            stats: HashMap::new(),
            queue: VecDeque::new(),
            build: Build::default(),
            loaded: Instant::now(),
        }
    }

    /// Puts `content` on screen, keeping the selection on a row that is
    /// still there.
    pub(super) fn show(&mut self, content: Content) {
        let last = content.rows.len().checked_sub(1);
        let selected = self.table.selected().unwrap_or(0);
        self.table.select(last.map(|last| selected.min(last)));
        self.content = content;
    }

    /// Changes the page shown, without a way back to the one it replaces.
    pub(super) fn replace(&mut self, page: Page, selected: Option<usize>) {
        self.page = page;
        self.content = Content::message("Loading…");
        self.table = TableState::default().with_selected(selected);
        self.scroll = 0;
        self.queue.clear();
        self.build = Build::default();
    }

    fn open(&mut self, page: Page) -> Command {
        self.before.push((self.page.clone(), self.table.selected()));
        self.replace(page, None);
        Command::Reload
    }

    fn back(&mut self) -> Command {
        match self.before.pop() {
            Some((page, selected)) => {
                self.replace(page, selected);
                Command::Reload
            }
            None => Command::None,
        }
    }

    /// How often the page asks again on its own.
    pub(super) fn refresh(&self) -> Option<Duration> {
        match &self.page {
            Page::Apps => Some(Duration::from_secs(5)),
            Page::App(_, Tab::Logs) => Some(Duration::from_secs(2)),
            Page::App(_, Tab::Deployments | Tab::Releases) => Some(Duration::from_secs(3)),
            Page::Build(..) if self.build.finished => None,
            Page::Build(..) => Some(Duration::from_secs(1)),
        }
    }

    fn selected(&self) -> Option<&Item> {
        let at = self.table.selected()?;
        self.content.rows.get(at).map(|row| &row.item)
    }

    /// The app of the page, or else of the selected row.
    fn app(&self) -> Option<AppRef> {
        match (&self.page, self.selected()) {
            (Page::App(app, _) | Page::Build(app, _), _) | (Page::Apps, Some(Item::App(app))) => {
                Some(app.clone())
            }
            _ => None,
        }
    }

    fn ask(&mut self, asked: Option<(String, super::act::Action)>) {
        if let Some((question, then)) = asked {
            self.modal = Some(Modal::Confirm { question, then });
        }
    }

    fn up(&mut self, lines: usize) {
        if self.content.header.is_empty() {
            let top = self.content.lines.len().saturating_sub(1);
            self.scroll = self.scroll.saturating_add(lines).min(top);
        } else {
            let at = self.table.selected().map(|at| at.saturating_sub(lines));
            self.table.select(at);
        }
    }

    fn down(&mut self, lines: usize) {
        if self.content.header.is_empty() {
            self.scroll = self.scroll.saturating_sub(lines);
        } else {
            let last = self.content.rows.len().checked_sub(1);
            let next = self
                .table
                .selected()
                .map_or(0, |at| at.saturating_add(lines));
            self.table.select(last.map(|last| next.min(last)));
        }
    }

    fn enter(&mut self) -> Command {
        match (self.selected().cloned(), self.app()) {
            (Some(Item::App(app)), _) => self.open(Page::App(app, Tab::Logs)),
            (Some(Item::Deployment(id)), Some(app)) => self.open(Page::Build(app, id)),
            (Some(Item::Release { id, live: false }), Some(app)) => {
                self.ask(app::rollback(&app, &id));
                Command::None
            }
            _ => Command::None,
        }
    }

    pub(super) fn paste(&mut self, text: &str) {
        if let Some(modal) = self.modal.as_mut() {
            modal.paste(text);
        }
    }

    pub(super) fn key(&mut self, key: KeyEvent) -> Command {
        if is_interrupt(key) {
            return Command::Quit;
        }
        if let Some(modal) = self.modal.take() {
            let (modal, command) = modal.key(key);
            self.modal = modal;
            return command;
        }
        self.notice = None;
        match key.code {
            KeyCode::Char('q') => Command::Quit,
            KeyCode::Char('r') => Command::Reload,
            KeyCode::Esc => self.back(),
            KeyCode::Up | KeyCode::Char('k') => {
                self.up(1);
                Command::None
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.down(1);
                Command::None
            }
            KeyCode::PageUp => {
                self.up(PAGE_LINES);
                Command::None
            }
            KeyCode::PageDown => {
                self.down(PAGE_LINES);
                Command::None
            }
            KeyCode::Enter => self.enter(),
            KeyCode::Char('d') => {
                let asked = self.app().and_then(|app| app::deploy(&app));
                self.ask(asked);
                Command::None
            }
            code => self.tab(code),
        }
    }

    /// The keys that move between the tabs of an app.
    fn tab(&mut self, code: KeyCode) -> Command {
        let Page::App(app, tab) = &self.page else {
            return Command::None;
        };
        let next = match code {
            KeyCode::Tab | KeyCode::Right => Some(tab.step(1)),
            KeyCode::BackTab | KeyCode::Left => Some(tab.step(Tab::ALL.len().saturating_sub(1))),
            KeyCode::Char(digit @ '1'..='9') => digit
                .to_digit(10)
                .and_then(|digit| usize::try_from(digit).ok())
                .and_then(|digit| Tab::ALL.get(digit.saturating_sub(1)))
                .copied(),
            _ => None,
        };
        match next {
            Some(next) => {
                let page = Page::App(app.clone(), next);
                self.replace(page, None);
                Command::Reload
            }
            None => Command::None,
        }
    }
}
