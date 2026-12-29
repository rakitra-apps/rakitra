//! `rakitra tui`: the terminal UI ([ADR 0057]).
//!
//! One transport session and one thread: keys are polled between
//! requests, and the pages ask rakitrad through the same client as every
//! command. The first request is made before the screen is taken over, so
//! that `ssh` can ask for a passphrase.
//!
//! [ADR 0057]: https://github.com/rakitra-apps/rakitra/blob/develop/docs/adr/0057-terminal-ui.md

mod access;
mod act;
mod app;
mod apps;
mod databases;
mod load;
mod modal;
mod screen;
mod server;
mod settings;
mod state;
#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
mod view;

use std::collections::VecDeque;
use std::future::poll_fn;
use std::io;
use std::pin::pin;
use std::task::Poll;
use std::time::Duration;

use rakitra_api::ErrorCode;
use rakitra_client::{Client, Error};
use ratatui::backend::Backend;
use ratatui::crossterm::event::{
    self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyEvent, KeyEventKind,
};
use ratatui::crossterm::execute;
use ratatui::{DefaultTerminal, Terminal};

use self::act::Action;
use self::load::{load, measure};
use self::modal::{Form, Modal};
use self::screen::{Command, Tone};
use self::state::{State, is_interrupt};
use self::view::Theme;
use crate::session::reauth_over;
use crate::{Context, EXIT_FAILURE, Failure, Io, Options, Target, call, request, usage};

/// How long the loop rests when no key waits.
const TICK: Duration = Duration::from_millis(50);

/// The most keys and pastes kept while a request is under way.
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

/// What the person did.
#[derive(Debug)]
enum Typed {
    Key(KeyEvent),
    Paste(String),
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

/// The next key or paste, if one waits.
fn waiting() -> io::Result<Option<Typed>> {
    while event::poll(Duration::ZERO)? {
        match event::read()? {
            Event::Key(key) if key.kind == KeyEventKind::Press => return Ok(Some(Typed::Key(key))),
            Event::Paste(text) => return Ok(Some(Typed::Paste(text))),
            _ => {}
        }
    }
    Ok(None)
}

/// Where keys and pastes come from. `busy` says that a request is under
/// way.
trait Keys {
    fn next(&mut self, busy: bool) -> io::Result<Option<Typed>>;
}

/// The keys of the terminal.
struct Keyboard;

impl Keys for Keyboard {
    fn next(&mut self, _busy: bool) -> io::Result<Option<Typed>> {
        waiting()
    }
}

/// `work`, unless `Ctrl-C` is pressed first: `None` then. What else is
/// typed meanwhile is kept in `typed`.
async fn or_interrupted<T>(
    work: impl Future<Output = T>,
    keys: &mut impl Keys,
    typed: &mut VecDeque<Typed>,
) -> io::Result<Option<T>> {
    let mut work = pin!(work);
    let mut interrupted = pin!(async {
        loop {
            tokio::time::sleep(TICK).await;
            while let Some(input) = keys.next(true)? {
                if matches!(input, Typed::Key(key) if is_interrupt(key)) {
                    return Ok::<(), io::Error>(());
                }
                if typed.len() < TYPED_KEPT {
                    typed.push_back(input);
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

/// What the UI is drawn on.
trait Draw {
    fn draw(&mut self, state: &mut State, theme: Theme) -> io::Result<()>;
}

impl<B: Backend> Draw for Terminal<B>
where
    B::Error: std::error::Error + Send + Sync + 'static,
{
    fn draw(&mut self, state: &mut State, theme: Theme) -> io::Result<()> {
        Terminal::draw(self, |frame| view::draw(frame, state, theme))
            .map(drop)
            .map_err(io::Error::other)
    }
}

/// Gives the terminal back when the UI ends, whatever way it ends.
struct Screen(DefaultTerminal);

impl Draw for Screen {
    fn draw(&mut self, state: &mut State, theme: Theme) -> io::Result<()> {
        Draw::draw(&mut self.0, state, theme)
    }
}

impl Screen {
    fn open() -> io::Result<Self> {
        let screen = Self(ratatui::try_init()?);
        // So that pasted lines are text, not keys that do things.
        execute!(io::stdout(), EnableBracketedPaste)?;
        Ok(screen)
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        // Nothing is left to do if the terminal is gone.
        let _ = execute!(io::stdout(), DisableBracketedPaste);
        ratatui::restore();
    }
}

/// What the loop has to ask rakitrad.
enum Job {
    Load,
    Measure,
    Act(Action),
    Reauth(Command),
}

/// Makes the change of `action`. Sudo mode asks for the password first;
/// any other refusal is shown.
async fn act(client: &mut Client, state: &mut State, action: Action) -> Result<bool, Error> {
    match action.send(client).await {
        Ok(Some(shown)) => {
            state.notice = None;
            state.modal = Some(Modal::Reveal(shown));
            Ok(false)
        }
        Ok(None) => {
            if let Some(page) = action.then.clone() {
                state.replace(page, None);
            }
            state.notice = Some((action.done, Tone::Good));
            Ok(true)
        }
        Err(Error::Api { detail, .. })
            if detail.code == ErrorCode::ReauthRequired && !action.reauthed =>
        {
            state.notice = None;
            state.modal = Some(Modal::Form(Form::password(action)));
            Ok(false)
        }
        Err(error) => notify(state, Err(error)).map(|()| false),
    }
}

/// Re-enters sudo mode and gives back the action to do then.
async fn reauth(
    client: &mut Client,
    context: &Context,
    target: &Target,
    state: &mut State,
    command: Command,
) -> Option<Action> {
    let Command::Reauth {
        password,
        code,
        mut retry,
    } = command
    else {
        return None;
    };
    match reauth_over(client, context, target, &password, code.as_ref()).await {
        Ok(()) => {
            retry.reauthed = true;
            Some(retry)
        }
        Err(failure) if failure.code == "second_factor_required" && code.is_none() => {
            state.notice = None;
            state.modal = Some(Modal::Form(Form::code(password, retry)));
            None
        }
        Err(failure) => {
            state.notice = Some((failure.message, Tone::Bad));
            None
        }
    }
}

/// Runs the UI until the person leaves it.
async fn session<S: Draw>(
    client: &mut Client,
    context: &Context,
    target: &Target,
    theme: Theme,
    open: impl FnOnce() -> io::Result<S>,
    keys: &mut impl Keys,
) -> Result<(), End> {
    let mut state = State::new(target.name.to_string());
    load(client, &mut state).await?;
    let mut screen = open()?;
    let mut typed = VecDeque::new();
    let mut next = None;
    loop {
        screen.draw(&mut state, theme)?;
        if next.is_none() {
            let input = match typed.pop_front() {
                Some(input) => Some(input),
                None => keys.next(false)?,
            };
            match input {
                Some(Typed::Paste(text)) => state.paste(&text),
                Some(Typed::Key(key)) => match state.key(key) {
                    Command::Quit => return Ok(()),
                    Command::Reload => next = Some(Job::Load),
                    Command::Act(action) => next = Some(Job::Act(action)),
                    command @ Command::Reauth { .. } => next = Some(Job::Reauth(command)),
                    Command::None => {}
                },
                None => {
                    let due = state
                        .refresh()
                        .is_some_and(|every| state.loaded.elapsed() >= every);
                    // The app list is asked again only once every app of
                    // the last one has its numbers.
                    if !state.queue.is_empty() {
                        next = Some(Job::Measure);
                    } else if due {
                        next = Some(Job::Load);
                    } else {
                        tokio::time::sleep(TICK).await;
                    }
                }
            }
            if next.is_some() && !matches!(next, Some(Job::Load | Job::Measure)) {
                state.notice = Some(("Working…".to_owned(), Tone::Info));
            }
            continue;
        }
        let Some(job) = next.take() else { continue };
        let asked = state.modal.is_some();
        let work = async {
            match job {
                Job::Load => {
                    let loaded = load(client, &mut state).await;
                    if loaded.is_err() {
                        state.give_up_loading();
                    }
                    notify(&mut state, loaded).map(|()| None)
                }
                Job::Measure => {
                    let measured = measure(client, &mut state).await;
                    notify(&mut state, measured).map(|()| None)
                }
                Job::Act(action) => act(client, &mut state, action)
                    .await
                    .map(|done| done.then_some(Job::Load)),
                Job::Reauth(command) => Ok(reauth(client, context, target, &mut state, command)
                    .await
                    .map(Job::Act)),
            }
        };
        let Some(outcome) = or_interrupted(work, keys, &mut typed).await? else {
            return Ok(());
        };
        next = outcome?;
        // What was typed before a question showed is no answer to it.
        if !asked && state.modal.is_some() {
            typed.clear();
        }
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
    request(
        context,
        &target.remote.address,
        target.remote.token.clone(),
        async |client| {
            let mut keys = Keyboard;
            match session(client, context, &target, theme, Screen::open, &mut keys).await {
                Ok(()) => Ok(Ok(())),
                Err(End::Terminal(error)) => Ok(Err(error)),
                Err(End::Api(error)) => Err(error),
            }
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
