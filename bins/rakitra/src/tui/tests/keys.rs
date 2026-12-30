//! What every key asks for on every page, and what the forms send.

use ratatui::crossterm::event::KeyCode;

use super::super::act::{Action, Verb};
use super::super::modal::{Form, Modal};
use super::super::screen::{AccountTab, AppRef, Command, Content, Item, Page, Row, Tab, Tone};
use super::super::server::{self, Engine, Kind, ServerRef};
use super::super::state::State;
use super::{app, key};

const ID: &str = "0190b0e0-0000-7000-8000-000000000002";

fn server() -> ServerRef {
    ServerRef {
        id: ID.to_owned(),
        name: "web1".to_owned(),
    }
}

fn web() -> AppRef {
    AppRef::from(&app("web"))
}

/// A page with one row, `item`, selected.
fn on(page: Page, item: Item) -> State {
    let mut state = State::new("local".to_owned());
    state.apps = vec![app("web")];
    state.replace(page, None);
    state.show(Content {
        lines: Vec::new(),
        header: &["NAME"],
        rows: vec![Row {
            cells: vec![("row".to_owned(), Tone::Plain)],
            item,
        }],
    });
    state
}

fn resource(name: &str) -> Item {
    Item::Resource {
        name: name.to_owned(),
        id: "abc".to_owned(),
    }
}

fn held(kind: Kind, name: &str) -> State {
    on(Page::Server(server(), kind, Engine::Docker), resource(name))
}

/// The end of a path, after the id of the server or app.
fn tail(path: &str) -> &str {
    path.split_once("-000000000002/")
        .or_else(|| path.split_once("-000000000001/"))
        .map_or(path, |(_, tail)| tail)
}

/// What came of a key, in one line.
fn came(state: &State, command: &Command) -> String {
    match command {
        Command::Quit => "quit".to_owned(),
        Command::Reload => "reload".to_owned(),
        Command::Act(action) => format!("act {}", tail(&action.path)),
        Command::Reauth { code, .. } => format!("reauth {}", code.is_some()),
        Command::None => match (&state.modal, &state.notice) {
            (Some(Modal::Confirm { question, then }), _) => {
                format!("ask {question} {}", tail(&then.path))
            }
            (Some(Modal::Form(form)), _) => format!("form {}", form.title),
            (Some(Modal::Reveal(_)), _) => "shown".to_owned(),
            (None, Some((notice, _))) => format!("notice {notice}"),
            (None, None) => "nothing".to_owned(),
        },
    }
}

fn pressed(mut state: State, code: KeyCode) -> String {
    let command = state.key(key(code));
    came(&state, &command)
}

#[test]
fn the_keys_of_containers_pods_and_services_change_the_selected_one() {
    for (kind, code, expected) in [
        (Kind::Containers, 's', "act containers/docker/db/actions"),
        (Kind::Containers, 't', "ask Stop db?"),
        (Kind::Containers, 'e', "ask Restart db?"),
        (Kind::Pods, 's', "act pods/db/actions"),
        (Kind::Pods, 't', "ask Stop db?"),
        (Kind::Pods, 'e', "ask Restart db?"),
        (Kind::Services, 's', "act services/db/actions"),
        (Kind::Services, 't', "ask Stop db?"),
        (Kind::Services, 'e', "ask Restart db?"),
        (Kind::Services, 'o', "act services/db/actions"),
        (Kind::Services, 'f', "ask Disable db?"),
    ] {
        let got = pressed(held(kind, "db"), KeyCode::Char(code));
        assert!(got.starts_with(expected), "{kind:?} {code}: {got}");
    }
    // A name that would leave its path is refused, not sent.
    for (kind, code) in [
        (Kind::Containers, 's'),
        (Kind::Services, 's'),
        (Kind::Containers, 'x'),
    ] {
        let got = pressed(held(kind, "../x"), KeyCode::Char(code));
        assert!(got.starts_with("notice "), "{got}");
    }
}

#[test]
fn x_removes_and_capital_p_prunes_what_allows_it() {
    for kind in Kind::ALL {
        let got = pressed(held(kind, "db"), KeyCode::Char('x'));
        if kind == Kind::Services {
            assert_eq!(got, "nothing");
        } else {
            assert!(got.starts_with("ask Remove db?"), "{kind:?}: {got}");
        }
        let got = pressed(held(kind, "db"), KeyCode::Char('P'));
        if matches!(kind, Kind::Images | Kind::Volumes | Kind::Networks) {
            assert!(got.contains("/prune"), "{kind:?}: {got}");
        } else {
            assert_eq!(got, "nothing", "{kind:?}");
        }
    }
    assert!(server::prune(&server(), Engine::Docker, Kind::Services).is_err());
    assert!(server::remove(&server(), Engine::Docker, Kind::Services, "a", "a").is_err());
}

#[test]
fn a_and_e_open_the_form_of_the_kind() {
    for (kind, code, expected) in [
        (Kind::Images, 'a', "form Pull an image"),
        (Kind::Volumes, 'a', "form Create a volume"),
        (Kind::Networks, 'a', "form Create a network"),
        (Kind::Secrets, 'a', "form Set a secret"),
        (Kind::Configs, 'a', "form Set a config"),
        (Kind::Secrets, 'e', "form Set a secret"),
        (Kind::Configs, 'e', "form Set a config"),
        (Kind::Containers, 'a', "nothing"),
        (Kind::Images, 'e', "nothing"),
        (Kind::Pods, 'g', "nothing"),
        (Kind::Services, 'g', "nothing"),
        (Kind::Images, 'g', "reload"),
    ] {
        let got = pressed(held(kind, "db"), KeyCode::Char(code));
        assert_eq!(got, expected, "{kind:?} {code}");
    }
}

#[test]
fn enter_reads_the_log_of_a_container_or_service_and_a_config() {
    for kind in Kind::ALL {
        let mut state = held(kind, "db");
        let command = state.key(key(KeyCode::Enter));
        match kind {
            Kind::Containers | Kind::Services => {
                assert!(
                    matches!(&state.page, Page::ServerLog(_, name, path)
                        if name == "db" && path.ends_with("/db/logs")),
                    "{:?}",
                    state.page
                );
            }
            Kind::Configs => assert_eq!(came(&state, &command), "act configs/db"),
            _ => assert_eq!(came(&state, &command), "nothing"),
        }
    }
    let got = pressed(held(Kind::Containers, "../x"), KeyCode::Enter);
    assert!(got.starts_with("notice "), "{got}");
    let got = pressed(held(Kind::Configs, "../x"), KeyCode::Enter);
    assert!(got.starts_with("notice "), "{got}");
}

#[test]
fn the_settings_keys_act_on_the_selected_row() {
    let domain = Item::Domain {
        id: ID.to_owned(),
        host: "a.example.com".to_owned(),
    };
    let var = |name: &str| Item::Var(name.to_owned());
    let link = |name: &str| Item::Connection(name.to_owned());
    for (tab, item, code, expected) in [
        (Tab::Domains, domain.clone(), 'a', "form Add a domain"),
        (Tab::Domains, domain.clone(), 'x', "ask Remove the domain"),
        (Tab::Domains, domain.clone(), 'c', "act "),
        (Tab::Env, var("A"), 'a', "form Set an env var"),
        (Tab::Env, var("A"), 'e', "form Set an env var"),
        (Tab::Env, var("A"), 'x', "ask Remove the env var A?"),
        (Tab::Env, var("bad name"), 'x', "notice name"),
        (Tab::Connections, link("db"), 'a', "form Add a connection"),
        (
            Tab::Connections,
            link("db"),
            'x',
            "ask Remove the connection db?",
        ),
        (Tab::Connections, link("B D"), 'x', "notice name"),
        (Tab::Connections, link("db"), 's', "nothing"),
        (Tab::Logs, var("A"), 'a', "nothing"),
    ] {
        let got = pressed(on(Page::App(web(), tab), item), KeyCode::Char(code));
        assert!(got.starts_with(expected), "{tab:?} {code}: {got}");
    }
    let mut state = on(Page::App(web(), Tab::Connections), link("db"));
    state.strict = Some(true);
    let command = state.key(key(KeyCode::Char('s')));
    assert!(came(&state, &command).starts_with("ask Turn strict off?"));
    let got = pressed(
        on(Page::App(web(), Tab::Env), var("bad name")),
        KeyCode::Enter,
    );
    assert!(got.starts_with("notice name"), "{got}");
}

#[test]
fn rows_that_stand_for_nothing_to_do_leave_the_keys_quiet() {
    let live = Item::Release {
        id: "r".to_owned(),
        live: true,
    };
    let page = || Page::App(web(), Tab::Releases);
    assert_eq!(pressed(on(page(), live), KeyCode::Enter), "nothing");
    // The panel has no keys to switch before its status is known, and no
    // tabs.
    for code in [KeyCode::Char('m'), KeyCode::Tab, KeyCode::Char('1')] {
        let got = pressed(on(Page::Panel, Item::Var("A".to_owned())), code);
        assert_eq!(got, "nothing", "{code:?}");
    }
    // Deploy needs an app.
    let got = pressed(
        on(Page::Panel, Item::Var("A".to_owned())),
        KeyCode::Char('d'),
    );
    assert_eq!(got, "nothing");
    for code in [
        KeyCode::Left,
        KeyCode::Right,
        KeyCode::BackTab,
        KeyCode::Tab,
    ] {
        assert_eq!(pressed(held(Kind::Pods, "db"), code), "reload", "{code:?}");
    }
    assert_eq!(pressed(held(Kind::Pods, "db"), KeyCode::F(1)), "nothing");
    assert_eq!(
        pressed(held(Kind::Pods, "db"), KeyCode::Char('r')),
        "reload"
    );
}

#[test]
fn arrows_move_through_rows_and_scroll_text() {
    let mut state = State::new("local".to_owned());
    state.replace(Page::App(web(), Tab::Logs), None);
    state.show(Content {
        lines: vec![("a".to_owned(), Tone::Plain); 30],
        ..Content::default()
    });
    for (code, scroll) in [
        (KeyCode::Up, 1),
        (KeyCode::Char('k'), 2),
        (KeyCode::PageUp, 12),
        (KeyCode::PageUp, 22),
        (KeyCode::PageUp, 29),
        (KeyCode::PageDown, 19),
        (KeyCode::Down, 18),
        (KeyCode::Char('j'), 17),
    ] {
        state.key(key(code));
        assert_eq!(state.scroll, scroll, "{code:?}");
    }
    // A table without rows has nothing to select.
    state.show(Content {
        header: &["NAME"],
        ..Content::default()
    });
    for code in [KeyCode::Down, KeyCode::Up, KeyCode::Enter] {
        state.key(key(code));
        assert_eq!(state.table.selected(), None, "{code:?}");
    }
}

#[test]
fn every_page_asks_again_at_its_own_pace() {
    let seconds = |page: Page| {
        let mut state = State::new("local".to_owned());
        state.replace(page, None);
        state.refresh().map(|every| every.as_secs())
    };
    assert_eq!(seconds(Page::Apps), Some(5));
    assert_eq!(seconds(Page::Panel), Some(5));
    assert_eq!(seconds(Page::Servers), Some(5));
    assert_eq!(seconds(Page::App(web(), Tab::Logs)), Some(2));
    assert_eq!(seconds(Page::App(web(), Tab::Env)), Some(3));
    let log = Page::ServerLog(server(), "db".to_owned(), "/x".to_owned());
    assert_eq!(seconds(log), Some(2));
    let build = Page::Build(web(), "d".to_owned());
    assert_eq!(seconds(build.clone()), Some(1));
    let mut state = State::new("local".to_owned());
    state.replace(build, None);
    state.build.finished = true;
    assert_eq!(state.refresh(), None);
}

/// Types `values` into `form`, Enter after each.
fn filled(form: Form, values: &[&str]) -> String {
    let mut state = State::new("local".to_owned());
    state.modal = Some(Modal::Form(form));
    let mut command = Command::None;
    for value in values {
        state.paste(value);
        command = state.key(key(KeyCode::Enter));
    }
    match &state.modal {
        Some(Modal::Form(form)) => form.error.clone().unwrap_or_default(),
        _ => came(&state, &command),
    }
}

#[test]
fn a_form_sends_what_was_typed_or_says_why_not() {
    let apps = vec![("db".to_owned(), ID.to_owned())];
    let images = || Form::pull(server(), Engine::Podman);
    let volume = || Form::resource(server(), Engine::Podman, Kind::Volumes);
    let network = || Form::resource(server(), Engine::Docker, Kind::Networks);
    let secret = || Form::item(server(), Kind::Secrets, None);
    let long = "x".repeat(8 * 1024 + 5);
    for (got, expected) in [
        (
            filled(Form::domain(web()), &["a.example.com", ""]),
            "act domains",
        ),
        (filled(Form::domain(web()), &["", ""]), "host"),
        (filled(Form::var(web(), None), &["A", "v"]), "act env/A"),
        (filled(Form::var(web(), Some("A")), &["v"]), "act env/A"),
        (filled(Form::var(web(), None), &["a b", "v"]), "name"),
        (
            filled(Form::connection(web(), apps.clone()), &["db", "db"]),
            "act connections",
        ),
        (
            filled(Form::connection(web(), apps.clone()), &["db", "no"]),
            "no app of that name",
        ),
        (
            filled(Form::connection(web(), apps), &["db", "a:b"]),
            "address",
        ),
        (
            filled(Form::panel_domain(), &["panel.example.com"]),
            "act /v1/panel/domain",
        ),
        (filled(Form::panel_domain(), &["a b"]), "host"),
        (filled(images(), &["nginx\n"]), "act "),
        (filled(images(), &["  "]), "give an image"),
        (filled(volume(), &["data"]), "act "),
        (filled(volume(), &[""]), "give a name"),
        (filled(network(), &["n", "yes"]), "act "),
        (filled(network(), &["n", "no"]), "act "),
        (filled(network(), &["n", "x"]), "internal: y or n"),
        (filled(secret(), &["key", "v"]), "act secrets/key"),
        (filled(secret(), &["key", ""]), "give a value"),
        (filled(secret(), &["../x", "v"]), "name"),
        (filled(Form::var(web(), None), &["A", &long]), "act env/A"),
    ] {
        assert!(got.starts_with(expected), "{expected:?}: {got:?}");
    }
}

#[test]
fn a_form_is_edited_field_by_field() {
    let mut state = State::new("local".to_owned());
    state.modal = Some(Modal::Form(Form::domain(web())));
    let type_keys = |state: &mut State, codes: &[KeyCode]| {
        for code in codes {
            state.key(key(*code));
        }
    };
    let c = KeyCode::Char;
    type_keys(
        &mut state,
        &[
            c('a'),
            c('b'),
            KeyCode::Backspace,
            KeyCode::Down,
            c('q'),
            KeyCode::Down,
            c('r'),
            KeyCode::Up,
            KeyCode::Up,
            c('z'),
            KeyCode::Tab,
            KeyCode::BackTab,
            KeyCode::F(1),
        ],
    );
    let Some(Modal::Form(form)) = &state.modal else {
        panic!("the form closed");
    };
    let shown: Vec<String> = form
        .fields
        .iter()
        .map(super::super::modal::Field::shown)
        .collect();
    assert_eq!(shown, ["az", "qr"]);
    assert_eq!(form.focus, 0);
    assert_eq!(
        format!("{:?}", state.modal),
        r#"Some(Form("Add a domain"))"#
    );
    type_keys(&mut state, &[KeyCode::Esc]);
    assert!(state.modal.is_none());
}

#[test]
fn a_question_and_a_password_form_send_the_action_they_hold() {
    let action = Action::new(Verb::PostEmpty, "/x".to_owned(), "Done.".to_owned());
    let mut state = State::new("local".to_owned());
    state.modal = Some(Modal::Confirm {
        question: "Sure?".to_owned(),
        then: action.clone(),
    });
    assert_eq!(format!("{:?}", state.modal), r#"Some(Confirm("Sure?"))"#);
    let command = state.key(key(KeyCode::Char('Y')));
    assert_eq!(came(&state, &command), "act /x");

    let code = Form::code("pw".into(), action.clone());
    assert_eq!(filled(code, &["123456"]), "reauth true");
    assert_eq!(filled(Form::password(action), &["pw"]), "reauth false");
}

#[test]
fn a_key_with_nothing_to_act_on_does_nothing() {
    // The mode of the app is not known before its connections are read.
    let unread = on(Page::App(web(), Tab::Connections), resource("x"));
    assert_eq!(pressed(unread, KeyCode::Char('s')), "nothing");
    let secret = held(Kind::Secrets, "key");
    assert_eq!(pressed(secret, KeyCode::Enter), "nothing");
}

#[test]
fn a_load_that_failed_keeps_what_the_page_already_shows() {
    let mut state = held(Kind::Secrets, "key");
    let shown = state.content.clone();
    state.give_up_loading();
    assert_eq!(state.content, shown);
}

#[test]
fn the_apps_page_opens_users_account_and_the_members_of_a_project() {
    let row = || Item::App(web());
    let mut state = on(Page::Apps, row());
    assert!(matches!(
        state.key(key(KeyCode::Char('u'))),
        Command::Reload
    ));
    assert_eq!(state.page, Page::Users);
    let mut state = on(Page::Apps, row());
    state.key(key(KeyCode::Char('a')));
    assert_eq!(state.page, Page::Account(AccountTab::Tokens));
    state.key(key(KeyCode::Tab));
    assert_eq!(state.page, Page::Account(AccountTab::Passkeys));
    state.key(key(KeyCode::Tab));
    assert_eq!(state.page, Page::Account(AccountTab::Tokens));
    let mut state = on(Page::Apps, row());
    state.key(key(KeyCode::Char('m')));
    assert!(matches!(&state.page, Page::Members(project) if project.name == "shop"));
}

#[test]
fn removing_a_user_token_or_passkey_asks_first() {
    let user = || Item::User {
        id: ID.to_owned(),
        username: "ana".to_owned(),
    };
    let token = Item::Token {
        id: ID.to_owned(),
        name: "ci".to_owned(),
    };
    let passkey = Item::Passkey {
        id: ID.to_owned(),
        name: "laptop".to_owned(),
    };
    for (page, item, code) in [
        (Page::Users, user(), 'x'),
        (Page::Users, user(), 'o'),
        (Page::Users, user(), 'f'),
        (Page::Account(AccountTab::Tokens), token, 'x'),
        (Page::Account(AccountTab::Passkeys), passkey, 'x'),
    ] {
        let mut state = on(page, item);
        assert!(matches!(state.key(key(KeyCode::Char(code))), Command::None));
        assert!(matches!(state.modal, Some(Modal::Confirm { .. })), "{code}");
        assert!(matches!(
            state.key(key(KeyCode::Char('y'))),
            Command::Act(_)
        ));
    }
}

#[test]
fn a_row_the_page_cannot_act_on_opens_nothing() {
    let backup = Item::Backup {
        id: ID.to_owned(),
        stored: true,
    };
    for (page, item, code) in [
        // A backup of no database in particular has none to restore into.
        (Page::Backups(None), backup, KeyCode::Enter),
        // A resource is only read on a page of a server.
        (Page::Apps, resource("web"), KeyCode::Enter),
        // An app that is in no listed project has no members to show.
        (
            Page::Apps,
            Item::App(AppRef::from(&app("gone"))),
            KeyCode::Char('m'),
        ),
    ] {
        let mut state = on(page, item);
        state.apps.clear();

        let command = state.key(key(code));

        assert!(matches!(command, Command::None));
        assert!(state.modal.is_none());
    }
}

#[test]
fn a_paste_over_a_question_is_dropped() {
    let mut state = on(Page::Apps, resource("web"));
    state.modal = Some(Modal::Reveal(super::super::act::Shown {
        title: "value".to_owned(),
        text: String::new().into(),
    }));

    state.paste("y");

    assert!(matches!(state.modal, Some(Modal::Reveal(_))));
}
