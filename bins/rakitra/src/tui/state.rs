//! What the UI shows and remembers, and what each key does.

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use rakitra_api::{AppListing, ContainerActionName, PanelStatus, ServiceActionName};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::widgets::TableState;

use super::access::{self, Named};
use super::act::Action;
use super::app::{self, Build};
use super::apps::Stats;
use super::databases;
use super::modal::{Form, Modal};
use super::screen::{AccountTab, AppRef, Command, Content, Item, Page, ProjectRef, Tab, Tone};
use super::server::{self, Engine, Kind};
use super::settings;
use crate::call::path;
use rakitra_api::USER_PASSWORD_PATH;

/// Shown until a page's first answer.
const LOADING: &str = "Loading…";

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
    /// Whether the app of the connections page is strict.
    pub(super) strict: Option<bool>,
    pub(super) panel: Option<PanelStatus>,
    /// The environments of the members page, or the projects of the token
    /// page: what their forms may name.
    pub(super) places: Vec<Named>,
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
            strict: None,
            panel: None,
            places: Vec::new(),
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

    /// Takes "Loading…" off a page whose load failed.
    pub(super) fn give_up_loading(&mut self) {
        if self.content == Content::message(LOADING) {
            self.content = Content::message("Nothing to show.");
        }
    }

    /// Changes the page shown, without a way back to the one it replaces.
    pub(super) fn replace(&mut self, page: Page, selected: Option<usize>) {
        self.page = page;
        self.content = Content::message(LOADING);
        self.table = TableState::default().with_selected(selected);
        self.scroll = 0;
        self.queue.clear();
        self.build = Build::default();
        self.strict = None;
        self.panel = None;
        self.places.clear();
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
            Page::Apps
            | Page::Panel
            | Page::Servers
            | Page::Databases
            | Page::Backups(..)
            | Page::Server(..)
            | Page::Users
            | Page::Members(..)
            | Page::Account(..) => Some(Duration::from_secs(5)),
            Page::App(_, Tab::Logs) | Page::ServerLog(..) => Some(Duration::from_secs(2)),
            Page::App(..) => Some(Duration::from_secs(3)),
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

    fn ask(&mut self, asked: Option<(String, Action)>) {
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
            (Some(Item::Var(name)), Some(app)) => self.send(settings::reveal_var(&app, &name)),
            (Some(Item::Server(server)), _) => {
                self.open(Page::Server(server, Kind::Containers, Engine::Podman))
            }
            (Some(Item::Resource { name, .. }), _) => self.enter_resource(&name),
            (Some(Item::Database(database)), _) => self.open(Page::Backups(Some(database))),
            (Some(Item::Backup { id, stored: true }), _) => {
                if let Page::Backups(Some(database)) = &self.page {
                    let asked = databases::restore(database, &id);
                    self.confirm(asked);
                }
                Command::None
            }
            _ => Command::None,
        }
    }

    /// The command that makes `action`, or the reason there is none.
    fn send(&mut self, action: Result<Action, String>) -> Command {
        match action {
            Ok(action) => Command::Act(action),
            Err(error) => {
                self.notice = Some((error, Tone::Bad));
                Command::None
            }
        }
    }

    fn confirm(&mut self, asked: Result<(String, Action), String>) {
        match asked {
            Ok(asked) => self.ask(Some(asked)),
            Err(error) => self.notice = Some((error, Tone::Bad)),
        }
    }

    fn open_form(&mut self, form: Form) {
        self.modal = Some(Modal::Form(form));
    }

    /// The apps a connection of `app` can reach.
    fn targets(&self, app: &AppRef) -> Vec<(String, String)> {
        self.apps
            .iter()
            .filter(|other| other.id != app.id)
            .map(|other| (other.name.clone(), other.id.clone()))
            .collect()
    }

    /// The keys that change what a settings page lists.
    fn change(&mut self, code: KeyCode) -> Command {
        let selected = self.selected().cloned();
        match (&self.page, code, selected) {
            (Page::App(app, Tab::Domains), KeyCode::Char('a'), _) => {
                self.open_form(Form::domain(app.clone()));
            }
            (Page::App(_, Tab::Domains), KeyCode::Char('x'), Some(Item::Domain { id, host })) => {
                self.confirm(settings::remove_domain(&id, &host));
            }
            (Page::App(_, Tab::Domains), KeyCode::Char('c'), Some(Item::Domain { id, host })) => {
                return self.send(settings::renew_domain(&id, &host));
            }
            (Page::App(app, Tab::Env), KeyCode::Char('a'), _) => {
                self.open_form(Form::var(app.clone(), None));
            }
            (Page::App(app, Tab::Env), KeyCode::Char('e'), Some(Item::Var(name))) => {
                self.open_form(Form::var(app.clone(), Some(&name)));
            }
            (Page::App(app, Tab::Env), KeyCode::Char('x'), Some(Item::Var(name))) => {
                let asked = settings::remove_var(app, &name);
                self.confirm(asked);
            }
            (Page::App(app, Tab::Connections), KeyCode::Char('a'), _) => {
                let targets = self.targets(app);
                self.open_form(Form::connection(app.clone(), targets));
            }
            (
                Page::App(app, Tab::Connections),
                KeyCode::Char('x'),
                Some(Item::Connection(name)),
            ) => {
                let asked = settings::remove_connection(app, &name);
                self.confirm(asked);
            }
            (Page::App(app, Tab::Connections), KeyCode::Char('s'), _) => {
                if let Some(strict) = self.strict {
                    let asked = settings::set_strict(app, !strict);
                    self.confirm(asked);
                }
            }
            (Page::Apps, KeyCode::Char('p'), _) => return self.open(Page::Panel),
            (Page::Apps, KeyCode::Char('v'), _) => return self.open(Page::Servers),
            (Page::Apps, KeyCode::Char('b'), _) => return self.open(Page::Databases),
            (Page::Apps, KeyCode::Char('u'), _) => return self.open(Page::Users),
            (Page::Apps, KeyCode::Char('a'), _) => {
                return self.open(Page::Account(AccountTab::Tokens));
            }
            (Page::Apps, KeyCode::Char('m'), Some(Item::App(app))) => {
                if let Some(project) = self.project_of(&app) {
                    return self.open(Page::Members(project));
                }
            }
            (Page::Panel, KeyCode::Char('m'), _) => {
                if let Some(status) = &self.panel {
                    let asked = settings::switch_panel(status);
                    self.confirm(asked);
                }
            }
            (Page::Panel, KeyCode::Char('c'), _) => {
                return Command::Act(settings::confirm_panel());
            }
            (Page::Panel, KeyCode::Char('h'), _) => self.open_form(Form::panel_domain()),
            _ => return self.tab(code),
        }
        Command::None
    }

    fn project_of(&self, app: &AppRef) -> Option<ProjectRef> {
        self.apps
            .iter()
            .find(|listing| listing.id == app.id)
            .map(|listing| ProjectRef {
                id: listing.project_id.clone(),
                name: listing.project_name.clone(),
            })
    }

    /// The keys of the users, members and account pages.
    fn access_key(&mut self, code: KeyCode) -> Command {
        let selected = self.selected().cloned();
        match (&self.page, code, selected) {
            (Page::Users, KeyCode::Char('a'), _) => self.open_form(Form::user()),
            (Page::Users, KeyCode::Char('x'), Some(Item::User { id, username })) => {
                self.confirm(access::remove_user(&id, &username));
            }
            (Page::Users, KeyCode::Char('o'), Some(Item::User { id, username })) => {
                self.confirm(access::sign_out_user(&id, &username));
            }
            (Page::Users, KeyCode::Char('f'), Some(Item::User { id, username })) => {
                self.confirm(access::reset_second_factor(&id, &username));
            }
            (Page::Users, KeyCode::Char('e'), Some(Item::User { id, username })) => {
                match path(USER_PASSWORD_PATH, &id) {
                    Ok(path) => self.open_form(Form::user_password(path, username)),
                    Err(error) => self.notice = Some((error.to_string(), Tone::Bad)),
                }
            }
            (Page::Members(project), KeyCode::Char('a'), _) => {
                let form = Form::grant(project.id.clone(), self.places.clone());
                self.open_form(form);
            }
            (
                Page::Members(project),
                KeyCode::Char('x'),
                Some(Item::Grant {
                    username,
                    environment_id,
                }),
            ) => {
                let asked = access::remove_grant(&project.id, environment_id.as_deref(), &username);
                self.confirm(asked);
            }
            (Page::Account(AccountTab::Tokens), KeyCode::Char('a'), _) => {
                let form = Form::token(self.places.clone());
                self.open_form(form);
            }
            (Page::Account(_), KeyCode::Char('x'), Some(Item::Token { id, name })) => {
                self.confirm(access::remove_token(&id, &name));
            }
            (Page::Account(_), KeyCode::Char('x'), Some(Item::Passkey { id, name })) => {
                self.confirm(access::remove_passkey(&id, &name));
            }
            _ => return self.tab(code),
        }
        Command::None
    }

    /// The log of a container or service, or the value of a config.
    fn enter_resource(&mut self, name: &str) -> Command {
        let Page::Server(server, kind, engine) = self.page.clone() else {
            return Command::None;
        };
        let engine = match kind {
            Kind::Containers => Some(engine),
            Kind::Services => None,
            Kind::Configs => return self.send(server::reveal_config(&server, name)),
            _ => return Command::None,
        };
        match server::log_path(&server, engine, name) {
            Ok(path) => self.open(Page::ServerLog(server, name.to_owned(), path)),
            Err(error) => self.send(Err(error)),
        }
    }

    /// An action that asks first when it has a question.
    fn start(&mut self, asked: Result<(Option<String>, Action), String>) -> Command {
        match asked {
            Ok((Some(question), action)) => {
                self.confirm(Ok((question, action)));
                Command::None
            }
            Ok((None, action)) => Command::Act(action),
            Err(error) => self.send(Err(error)),
        }
    }

    /// The keys of the database and backup pages.
    fn database_key(&mut self, code: KeyCode) -> Command {
        let selected = self.selected().cloned();
        match (&self.page, code, selected) {
            (Page::Databases, KeyCode::Char('o'), _) => return self.open(Page::Backups(None)),
            (Page::Databases, KeyCode::Char('x'), Some(Item::Database(database))) => {
                self.confirm(databases::remove(&database));
            }
            (Page::Backups(database), KeyCode::Char('b'), _) => {
                let action = databases::back_up(database.as_ref());
                return self.send(action);
            }
            _ => {}
        }
        Command::None
    }

    /// The keys of a page of a server.
    fn server_key(&mut self, code: KeyCode) -> Command {
        let Page::Server(server, kind, engine) = self.page.clone() else {
            return Command::None;
        };
        let used = kind.engine(engine).unwrap_or(engine);
        let selected = match self.selected() {
            Some(Item::Resource { name, id }) => Some((name.clone(), id.clone())),
            _ => None,
        };
        let power = matches!(kind, Kind::Containers | Kind::Pods);
        let stored = matches!(kind, Kind::Secrets | Kind::Configs);
        match (code, selected) {
            (KeyCode::Char(key @ ('s' | 't' | 'e')), Some((name, _))) if power => {
                let action = match key {
                    's' => ContainerActionName::Start,
                    't' => ContainerActionName::Stop,
                    _ => ContainerActionName::Restart,
                };
                let pod = kind == Kind::Pods;
                return self.start(server::power(&server, used, pod, &name, action));
            }
            (KeyCode::Char(key @ ('s' | 't' | 'e' | 'o' | 'f')), Some((name, _)))
                if kind == Kind::Services =>
            {
                let action = match key {
                    's' => ServiceActionName::Start,
                    't' => ServiceActionName::Stop,
                    'e' => ServiceActionName::Restart,
                    'o' => ServiceActionName::Enable,
                    _ => ServiceActionName::Disable,
                };
                return self.start(server::service(&server, &name, action));
            }
            (KeyCode::Char('x'), Some((name, id))) if kind != Kind::Services => {
                self.confirm(server::remove(&server, used, kind, &name, &id));
            }
            (KeyCode::Char('P'), _)
                if matches!(kind, Kind::Images | Kind::Volumes | Kind::Networks) =>
            {
                self.confirm(server::prune(&server, used, kind));
            }
            (KeyCode::Char('a'), _) => match kind {
                Kind::Images => self.open_form(Form::pull(server, used)),
                Kind::Volumes | Kind::Networks => {
                    self.open_form(Form::resource(server, used, kind));
                }
                Kind::Secrets | Kind::Configs => self.open_form(Form::item(server, kind, None)),
                _ => {}
            },
            (KeyCode::Char('e'), Some((name, _))) if stored => {
                self.open_form(Form::item(server, kind, Some(&name)));
            }
            (KeyCode::Char('g'), _) if kind.engine(engine).is_some() && kind != Kind::Pods => {
                self.replace(Page::Server(server, kind, engine.other()), None);
                return Command::Reload;
            }
            _ => return self.tab(code),
        }
        Command::None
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
            code if matches!(self.page, Page::Server(..)) => self.server_key(code),
            code if matches!(self.page, Page::Databases | Page::Backups(..)) => {
                self.database_key(code)
            }
            code if matches!(
                self.page,
                Page::Users | Page::Members(..) | Page::Account(..)
            ) =>
            {
                self.access_key(code)
            }
            code => self.change(code),
        }
    }

    /// The keys that move between the tabs of an app or a server.
    fn tab(&mut self, code: KeyCode) -> Command {
        let count = match self.page {
            Page::App(..) => Tab::ALL.len(),
            Page::Server(..) => Kind::ALL.len(),
            Page::Account(..) => AccountTab::ALL.len(),
            _ => return Command::None,
        };
        // Steps to the right of the tab shown, or a tab by its number.
        let (step, number) = match code {
            KeyCode::Tab | KeyCode::Right => (Some(1), None),
            KeyCode::BackTab | KeyCode::Left => (Some(count.saturating_sub(1)), None),
            KeyCode::Char(digit @ '1'..='9') => {
                let at = digit
                    .to_digit(10)
                    .and_then(|digit| usize::try_from(digit).ok())
                    .and_then(|digit| digit.checked_sub(1))
                    .filter(|at| *at < count);
                (None, at)
            }
            _ => (None, None),
        };
        if step.is_none() && number.is_none() {
            return Command::None;
        }
        let page = match &self.page {
            Page::App(app, tab) => {
                let next = number
                    .and_then(|at| Tab::ALL.get(at).copied())
                    .unwrap_or_else(|| tab.step(step.unwrap_or(0)));
                Page::App(app.clone(), next)
            }
            Page::Server(server, kind, engine) => {
                let next = number
                    .and_then(|at| Kind::ALL.get(at).copied())
                    .unwrap_or_else(|| kind.step(step.unwrap_or(0)));
                Page::Server(server.clone(), next, *engine)
            }
            Page::Account(tab) => {
                let next = number
                    .and_then(|at| AccountTab::ALL.get(at).copied())
                    .unwrap_or_else(|| tab.other());
                Page::Account(next)
            }
            _ => return Command::None,
        };
        self.replace(page, None);
        Command::Reload
    }
}
