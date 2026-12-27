//! `rakitra tui`: the terminal UI ([ADR 0057]).
//!
//! One transport session and one thread: keys are polled between
//! requests, and the pages ask rakitrad through the same client as every
//! command. The first request is made before the screen is taken over, so
//! that `ssh` can ask for a passphrase.
//!
//! [ADR 0057]: https://github.com/rakitra-apps/rakitra/blob/develop/docs/adr/0057-terminal-ui.md

mod apps;
mod screen;
#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
mod view;

use std::collections::{HashMap, VecDeque};
use std::future::poll_fn;
use std::io;
use std::pin::pin;
use std::task::Poll;
use std::time::{Duration, Instant};

use rakitra_api::{APP_DEPLOYMENTS_PATH, APP_USAGE_PATH, APPS_PATH, AppListing, AppListings};
use rakitra_api::{AppUsageInfo, Deployments};
use rakitra_client::{Client, Error};
use ratatui::DefaultTerminal;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::widgets::TableState;

use self::screen::{Command, Content, Page, Tone};
use self::view::Theme;
use crate::call::{self, path};
use crate::{Context, EXIT_FAILURE, Failure, Io, Options, request, usage};

/// How long the loop rests when no key waits.
const TICK: Duration = Duration::from_millis(50);

/// The most keys kept while a request is under way.
const TYPED_KEPT: usize = 256;

/// Why the session ended early.
enum End {
    /// rakitrad or the connection to it.
    Api(Error),
    /// The terminal could not be drawn on or read.
    Terminal(io::Error),
}

impl From<Error> for End {
    fn from(error: Error) -> Self {
        Self::Api(error)
    }
}

impl From<io::Error> for End {
    fn from(error: io::Error) -> Self {
        Self::Terminal(error)
    }
}

/// The subcommand `tui`.
pub(crate) fn command() -> clap::Command {
    clap::Command::new("tui")
        .about("Watch and manage apps in a full screen terminal UI")
        .long_about(
            "Watch and manage apps in a full screen terminal UI.\n\n\
             It needs a terminal on stdin and stdout. NO_COLOR turns colour off.",
        )
}

/// What the UI shows and remembers.
#[derive(Debug)]
struct State {
    /// The name of the remote.
    remote: String,
    /// The pages opened, the last one shown. Never empty.
    pages: Vec<Page>,
    content: Content,
    table: TableState,
    notice: Option<(String, Tone)>,
    apps: Vec<AppListing>,
    stats: HashMap<String, apps::Stats>,
    /// Apps whose numbers are still to be asked.
    queue: VecDeque<AppListing>,
    /// When the page was last asked for.
    loaded: Instant,
}

impl State {
    fn new(remote: String) -> Self {
        Self {
            remote,
            pages: vec![Page::Apps],
            content: Content::default(),
            table: TableState::default(),
            notice: None,
            apps: Vec::new(),
            stats: HashMap::new(),
            queue: VecDeque::new(),
            loaded: Instant::now(),
        }
    }

    fn page(&self) -> &Page {
        self.pages.last().unwrap_or(&Page::Apps)
    }

    /// Puts `content` on screen, keeping the selection on a row that is
    /// still there.
    fn show(&mut self, content: Content) {
        let last = content.rows.len().checked_sub(1);
        let selected = self.table.selected().unwrap_or(0);
        self.table.select(last.map(|last| selected.min(last)));
        self.content = content;
    }

    /// How often the page asks again on its own.
    const fn refresh(page: &Page) -> Option<Duration> {
        match page {
            Page::Apps => Some(Duration::from_secs(5)),
        }
    }

    fn key(&mut self, key: KeyEvent) -> Command {
        if is_interrupt(key) {
            return Command::Quit;
        }
        self.notice = None;
        match key.code {
            KeyCode::Char('q') => Command::Quit,
            KeyCode::Char('r') => Command::Reload,
            KeyCode::Up | KeyCode::Char('k') => {
                self.table.select_previous();
                Command::None
            }
            KeyCode::Down | KeyCode::Char('j') => {
                let last = self.content.rows.len().saturating_sub(1);
                let next = self.table.selected().map_or(0, |row| row.saturating_add(1));
                self.table.select(Some(next.min(last)));
                Command::None
            }
            _ => Command::None,
        }
    }
}

/// Asks for what the page shows.
async fn load(client: &mut Client, state: &mut State) -> Result<(), Error> {
    state.loaded = Instant::now();
    match state.page() {
        Page::Apps => {
            let listings: AppListings = client.get(APPS_PATH).await?;
            state.apps = listings.apps;
            state.queue = state.apps.iter().cloned().collect();
            let content = apps::content(&state.apps, &state.stats);
            state.show(content);
        }
    }
    Ok(())
}

/// Asks what one app of the queue uses and how its last deployment went.
async fn measure(client: &mut Client, state: &mut State) -> Result<(), Error> {
    let Some(app) = state.queue.pop_front() else {
        return Ok(());
    };
    let usage: AppUsageInfo = client.get(&path(APP_USAGE_PATH, &app.id)?).await?;
    let newest: Deployments = client
        .get(&format!("{}?limit=1", path(APP_DEPLOYMENTS_PATH, &app.id)?))
        .await?;
    let stats = state.stats.entry(app.id).or_default();
    stats.read(usage);
    stats.deployed(newest.deployments.first());
    if matches!(state.page(), Page::Apps) {
        let content = apps::content(&state.apps, &state.stats);
        state.show(content);
    }
    Ok(())
}

/// An error the session cannot go on after: the session ended, or the
/// connection is gone.
fn fatal(error: &Error) -> bool {
    match error {
        Error::Api { status, .. } => *status == 401,
        Error::Unusable => true,
        _ => false,
    }
}

/// Puts an error the session survives on screen.
fn notify(state: &mut State, outcome: Result<(), Error>) -> Result<(), Error> {
    match outcome {
        Err(error) if fatal(&error) => Err(error),
        Err(error) => {
            state.notice = Some((error.to_string(), Tone::Bad));
            Ok(())
        }
        Ok(()) => Ok(()),
    }
}

/// The next key pressed, if one waits.
fn waiting_key() -> io::Result<Option<KeyEvent>> {
    while event::poll(Duration::ZERO)? {
        if let Event::Key(key) = event::read()?
            && key.kind == KeyEventKind::Press
        {
            return Ok(Some(key));
        }
    }
    Ok(None)
}

/// `work`, unless `Ctrl-C` is pressed first: `None` then. Other keys
/// pressed meanwhile are kept in `typed`.
async fn or_interrupted<T>(
    work: impl Future<Output = T>,
    typed: &mut VecDeque<KeyEvent>,
) -> io::Result<Option<T>> {
    let mut work = pin!(work);
    let mut interrupted = pin!(async {
        loop {
            tokio::time::sleep(TICK).await;
            while let Some(key) = waiting_key()? {
                if is_interrupt(key) {
                    return Ok::<(), io::Error>(());
                }
                if typed.len() < TYPED_KEPT {
                    typed.push_back(key);
                }
            }
        }
    });
    poll_fn(|context| {
        if let Poll::Ready(done) = work.as_mut().poll(context) {
            return Poll::Ready(Ok(Some(done)));
        }
        interrupted
            .as_mut()
            .poll(context)
            .map(|outcome| outcome.map(|()| None))
    })
    .await
}

fn is_interrupt(key: KeyEvent) -> bool {
    key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c')
}

/// Gives the terminal back when the UI ends, whatever way it ends.
struct Screen(DefaultTerminal);

impl Screen {
    fn open() -> io::Result<Self> {
        ratatui::try_init().map(Self)
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        ratatui::restore();
    }
}

/// Runs the UI until the person leaves it.
async fn session(client: &mut Client, mut state: State, theme: Theme) -> Result<(), End> {
    load(client, &mut state).await?;
    let mut screen = Screen::open()?;
    let mut typed = VecDeque::new();
    let mut stale = false;
    loop {
        screen
            .0
            .draw(|frame| view::draw(frame, &mut state, theme))?;
        let key = match typed.pop_front() {
            Some(key) => Some(key),
            None => waiting_key()?,
        };
        if let Some(key) = key {
            match state.key(key) {
                Command::Quit => return Ok(()),
                Command::Reload => stale = true,
                Command::None => {}
            }
            continue;
        }
        let due = State::refresh(state.page())
            .is_some_and(|every| state.loaded.elapsed() >= every && state.queue.is_empty());
        let outcome = if stale || due {
            stale = false;
            or_interrupted(load(client, &mut state), &mut typed).await?
        } else if state.queue.is_empty() {
            tokio::time::sleep(TICK).await;
            continue;
        } else {
            or_interrupted(measure(client, &mut state), &mut typed).await?
        };
        let Some(outcome) = outcome else {
            return Ok(());
        };
        notify(&mut state, outcome)?;
    }
}

/// `rakitra tui`.
pub(crate) fn tui(
    context: &Context,
    options: &Options,
    io: &mut Io<'_>,
) -> Result<Vec<u8>, Failure> {
    if options.json {
        return Err(usage("tui has no --json output".to_owned()));
    }
    if io.prompt.is_none() || !io.stdout_terminal {
        return Err(usage(
            "tui needs a terminal on stdin, stdout and stderr".to_owned(),
        ));
    }
    let target = call::remote(context, options)?;
    let theme = Theme::from_env(
        std::env::var("NO_COLOR").ok().as_deref(),
        std::env::var("COLORTERM").ok().as_deref(),
    );
    let state = State::new(target.name.to_string());
    request(
        context,
        &target.remote.address,
        target.remote.token.clone(),
        async |client| match session(client, state, theme).await {
            Ok(()) => Ok(Ok(())),
            Err(End::Terminal(error)) => Ok(Err(error)),
            Err(End::Api(error)) => Err(error),
        },
    )
    .map_err(|failure| call::signed_out(failure, &target))?
    .map_err(|error| Failure {
        exit: EXIT_FAILURE,
        code: "terminal".to_owned(),
        message: format!("cannot use the terminal: {error}"),
    })?;
    Ok(Vec::new())
}
