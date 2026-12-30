mod keys;
mod load;
mod session;
mod shown;

use rakitra_api::{AppListing, ErrorCode};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::modal::Modal;
use super::screen::{Command, Content, DatabaseRef, Item, Page, Row, Tab, Tone};
use super::server::{self, Engine, Kind};
use super::state::State;
use super::view::{self, Theme};
use super::{apps, fatal, notify};
use rakitra_client::Error;
use std::collections::HashMap;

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
        .map(|line| {
            line.iter()
                .map(ratatui::buffer::Cell::symbol)
                .collect::<String>()
        })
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
        assert!(matches!(state.key(key(KeyCode::Down)), Command::None));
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
    assert!(matches!(state.key(key(KeyCode::Char('q'))), Command::Quit));
    let interrupt = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
    assert!(matches!(state.key(interrupt), Command::Quit));
    assert!(matches!(state.key(key(KeyCode::Char('c'))), Command::None));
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

/// Presses `codes` one after another and gives the last command.
fn press(state: &mut State, codes: &[KeyCode]) -> Command {
    let mut command = Command::None;
    for code in codes {
        command = state.key(key(*code));
    }
    command
}

#[test]
fn enter_opens_an_app_and_escape_goes_back_to_its_row() {
    let mut state = listed(&["a", "b"]);
    let command = press(&mut state, &[KeyCode::Down, KeyCode::Enter]);
    assert!(matches!(command, Command::Reload));
    assert!(matches!(&state.page, Page::App(app, Tab::Logs) if app.name == "b"));
    assert!(matches!(
        press(&mut state, &[KeyCode::Esc]),
        Command::Reload
    ));
    assert_eq!(state.page, Page::Apps);
    assert_eq!(state.table.selected(), Some(1));
    assert!(matches!(press(&mut state, &[KeyCode::Esc]), Command::None));
}

#[test]
fn tabs_are_picked_by_number_and_go_round() {
    let mut state = listed(&["a"]);
    press(&mut state, &[KeyCode::Enter, KeyCode::Char('3')]);
    assert!(matches!(state.page, Page::App(_, Tab::Releases)));
    press(&mut state, &[KeyCode::Char('1'), KeyCode::BackTab]);
    assert!(matches!(state.page, Page::App(_, Tab::Connections)));
    press(&mut state, &[KeyCode::Tab]);
    assert!(matches!(state.page, Page::App(_, Tab::Logs)));
    assert!(matches!(
        press(&mut state, &[KeyCode::Char('9')]),
        Command::None
    ));
}

#[test]
fn a_deployment_is_sent_only_after_y() {
    let mut state = listed(&["web"]);
    press(&mut state, &[KeyCode::Char('d')]);
    assert!(screen(&mut state, Theme::Plain).contains("Deploy web?"));
    assert!(matches!(
        press(&mut state, &[KeyCode::Enter]),
        Command::None
    ));
    assert!(state.modal.is_none());
    let command = press(&mut state, &[KeyCode::Char('d'), KeyCode::Char('y')]);
    assert!(matches!(command, Command::Act(_)));
}

#[test]
fn a_password_is_never_drawn_and_a_paste_presses_no_key() {
    let mut state = listed(&["web"]);
    press(&mut state, &[KeyCode::Char('d')]);
    let Command::Act(action) = press(&mut state, &[KeyCode::Char('y')]) else {
        panic!("no action");
    };
    state.modal = Some(super::modal::Modal::Form(super::modal::Form::password(
        action,
    )));
    state.paste("hunter2\n");
    let drawn = screen(&mut state, Theme::Plain);
    assert!(!drawn.contains("hunter2"), "{drawn}");
    assert!(drawn.contains("•••••••"), "{drawn}");
    let command = press(&mut state, &[KeyCode::Enter]);
    assert!(matches!(command, Command::Reauth { code: None, .. }));
}

#[test]
fn a_paste_without_a_field_does_nothing() {
    let mut state = listed(&["web"]);
    state.paste("dyq");
    assert!(state.modal.is_none());
    assert_eq!(state.page, Page::Apps);
}

#[test]
fn a_form_that_is_wrong_stays_open_with_what_was_typed() {
    let mut state = listed(&["web"]);
    press(
        &mut state,
        &[KeyCode::Enter, KeyCode::Char('4'), KeyCode::Char('a')],
    );
    state.paste("not a host");
    let command = press(&mut state, &[KeyCode::Enter, KeyCode::Enter]);
    assert!(matches!(command, Command::None));
    let drawn = screen(&mut state, Theme::Plain);
    assert!(drawn.contains("Add a domain"), "{drawn}");
    assert!(drawn.contains("not a host"), "{drawn}");
    press(&mut state, &[KeyCode::Esc]);
    assert!(state.modal.is_none());
}

#[test]
fn p_opens_the_panel_from_the_app_list_only() {
    let mut state = listed(&["web"]);
    assert!(matches!(
        press(&mut state, &[KeyCode::Char('p')]),
        Command::Reload
    ));
    assert_eq!(state.page, Page::Panel);
    assert!(matches!(
        press(&mut state, &[KeyCode::Char('m')]),
        Command::None
    ));
    assert!(
        state.modal.is_none(),
        "no switch before the status is known"
    );
}

#[test]
fn a_server_is_browsed_by_kind_and_engine() {
    let mut state = listed(&["web"]);
    assert!(matches!(
        press(&mut state, &[KeyCode::Char('v')]),
        Command::Reload
    ));
    state.show(server::servers(&[rakitra_api::ServerInfo {
        id: "0190b0e0-0000-7000-8000-000000000002".to_owned(),
        name: "main".to_owned(),
        role: rakitra_api::ServerRole::Main,
        created_at_unix_ms: 0,
        certificate_expires_at_unix_ms: None,
        token_expires_at_unix_ms: None,
    }]));
    press(&mut state, &[KeyCode::Enter, KeyCode::Char('g')]);
    assert!(matches!(
        state.page,
        Page::Server(_, Kind::Containers, Engine::Docker)
    ));
    press(&mut state, &[KeyCode::Char('3'), KeyCode::Char('a')]);
    let drawn = screen(&mut state, Theme::Plain);
    assert!(drawn.contains("Pull an image"), "{drawn}");
    press(&mut state, &[KeyCode::Esc, KeyCode::Char('8')]);
    assert!(matches!(state.page, Page::Server(_, Kind::Configs, _)));
    press(&mut state, &[KeyCode::Char('9')]);
    assert!(matches!(state.page, Page::Server(_, Kind::Configs, _)));
}

#[test]
fn keys_that_change_need_a_selected_resource() {
    let mut state = listed(&["web"]);
    let server = server::ServerRef {
        id: "0190b0e0-0000-7000-8000-000000000002".to_owned(),
        name: "main".to_owned(),
    };
    state.replace(Page::Server(server, Kind::Containers, Engine::Podman), None);
    for code in ['s', 't', 'e', 'x', 'P', 'a'] {
        assert!(matches!(
            press(&mut state, &[KeyCode::Char(code)]),
            Command::None
        ));
        assert!(state.modal.is_none(), "{code}");
    }
}

#[test]
fn a_failed_load_takes_loading_off() {
    let mut state = listed(&["web"]);
    state.replace(Page::Servers, None);
    assert!(screen(&mut state, Theme::Plain).contains("Loading…"));
    state.give_up_loading();
    assert!(screen(&mut state, Theme::Plain).contains("Nothing to show."));
}

#[test]
fn b_opens_the_databases_and_a_restore_asks_first() {
    let mut state = listed(&["web"]);
    press(&mut state, &[KeyCode::Char('b')]);
    assert_eq!(state.page, Page::Databases);
    let database = DatabaseRef {
        id: "0199a000-0000-7000-8000-000000000001".to_owned(),
        name: "shop".to_owned(),
    };
    state.replace(Page::Backups(Some(database)), None);
    state.show(Content {
        lines: Vec::new(),
        header: &["STARTED"],
        rows: vec![Row {
            cells: vec![("now".to_owned(), Tone::Plain)],
            item: Item::Backup {
                id: "0199a000-0000-7000-8000-000000000002".to_owned(),
                stored: true,
            },
        }],
    });
    assert!(matches!(
        press(&mut state, &[KeyCode::Enter]),
        Command::None
    ));
    assert!(matches!(state.modal, Some(Modal::Confirm { .. })));
    assert!(matches!(
        press(&mut state, &[KeyCode::Char('n')]),
        Command::None
    ));
    assert!(state.modal.is_none());
}

#[test]
fn a_backup_that_is_not_stored_cannot_be_restored() {
    let mut state = listed(&["web"]);
    state.replace(Page::Backups(None), None);
    state.show(Content {
        lines: Vec::new(),
        header: &["STARTED"],
        rows: vec![Row {
            cells: vec![("now".to_owned(), Tone::Plain)],
            item: Item::Backup {
                id: "0200".to_owned(),
                stored: false,
            },
        }],
    });
    press(&mut state, &[KeyCode::Enter]);
    assert!(state.modal.is_none());
    assert!(matches!(
        press(&mut state, &[KeyCode::Char('b')]),
        Command::Act(_)
    ));
}
