use rakitra_api::{AppListing, ErrorCode};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::view::{self, Theme};
use super::*;

pub(super) fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

pub(super) fn app(name: &str) -> AppListing {
    AppListing {
        id: "0190b0e0-0000-7000-8000-000000000001".to_owned(),
        name: name.to_owned(),
        project_id: "p".to_owned(),
        project_name: "shop".to_owned(),
        environment_id: "e".to_owned(),
        environment_name: "production".to_owned(),
        runtime: "native".to_owned(),
    }
}

pub(super) fn screen(state: &mut State, theme: Theme) -> String {
    let mut terminal = Terminal::new(TestBackend::new(110, 16)).unwrap();
    terminal
        .draw(|frame| view::draw(frame, state, theme))
        .unwrap();
    let buffer = terminal.backend().buffer();
    buffer
        .content
        .chunks(usize::from(buffer.area.width))
        .map(|line| line.iter().map(|cell| cell.symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

fn listed(names: &[&str]) -> State {
    let mut state = State::new("local".to_owned());
    state.apps = names.iter().map(|name| app(name)).collect();
    let content = apps::content(&state.apps, &state.stats);
    state.show(content);
    state
}

#[test]
fn the_app_list_shows_each_app_and_the_keys() {
    let mut state = listed(&["web", "api"]);
    let drawn = screen(&mut state, Theme::Plain);
    for expected in [
        "Rakitra",
        "local",
        "NAME",
        "MEMORY",
        "web",
        "api",
        "shop/production",
        "q quit",
    ] {
        assert!(drawn.contains(expected), "{expected}: {drawn}");
    }
}

#[test]
fn control_and_bidi_characters_never_reach_the_screen() {
    let mut state = listed(&["a\u{1b}[2Jb\u{202e}c"]);
    state.notice = Some(("bad\u{7}news".to_owned(), Tone::Bad));
    let drawn = screen(&mut state, Theme::Ansi);
    assert!(
        !drawn
            .chars()
            .any(|c| matches!(c, '\u{1b}' | '\u{7}' | '\u{202e}'))
    );
}

#[test]
fn a_small_terminal_does_not_panic() {
    let mut state = listed(&["web"]);
    for (width, height) in [(1, 1), (5, 2), (20, 4)] {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| view::draw(frame, &mut state, Theme::TrueColor))
            .unwrap();
    }
}

#[test]
fn the_selection_stays_within_the_rows() {
    let mut state = listed(&["a", "b"]);
    assert_eq!(state.table.selected(), Some(0));
    for _ in 0..3 {
        assert_eq!(state.key(key(KeyCode::Down)), Command::None);
    }
    assert_eq!(state.table.selected(), Some(1));
    state.key(key(KeyCode::Char('k')));
    state.key(key(KeyCode::Char('k')));
    assert_eq!(state.table.selected(), Some(0));
}

#[test]
fn a_list_that_shrinks_keeps_a_row_selected_or_none() {
    let mut state = listed(&["a", "b"]);
    state.key(key(KeyCode::Down));
    state.show(apps::content(&[app("a")], &HashMap::new()));
    assert_eq!(state.table.selected(), Some(0));
    state.show(apps::content(&[], &HashMap::new()));
    assert_eq!(state.table.selected(), None);
    state.key(key(KeyCode::Down));
    state.show(apps::content(&[app("a")], &HashMap::new()));
    assert_eq!(state.table.selected(), Some(0));
}

#[test]
fn q_and_control_c_leave() {
    let mut state = listed(&[]);
    assert_eq!(state.key(key(KeyCode::Char('q'))), Command::Quit);
    let interrupt = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
    assert_eq!(state.key(interrupt), Command::Quit);
    assert_eq!(state.key(key(KeyCode::Char('c'))), Command::None);
}

#[test]
fn only_an_ended_session_or_a_lost_connection_ends_the_ui() {
    let api = |status| Error::Api {
        status,
        detail: rakitra_api::ErrorDetail {
            code: ErrorCode::NotFound,
            message: "no".to_owned(),
        },
    };
    assert!(fatal(&api(401)));
    assert!(fatal(&Error::Unusable));
    assert!(!fatal(&api(403)));
    assert!(!fatal(&Error::Timeout));
    let mut state = listed(&[]);
    assert!(notify(&mut state, Err(api(404))).is_ok());
    assert_eq!(state.notice, Some(("no".to_owned(), Tone::Bad)));
}

#[test]
fn no_color_wins_over_colorterm() {
    assert_eq!(Theme::from_env(Some("1"), Some("truecolor")), Theme::Plain);
    assert_eq!(Theme::from_env(Some(""), Some("24bit")), Theme::TrueColor);
    assert_eq!(Theme::from_env(None, Some("yes")), Theme::Ansi);
    assert_eq!(Theme::from_env(None, None), Theme::Ansi);
}
