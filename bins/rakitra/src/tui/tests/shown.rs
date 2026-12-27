//! What the pages of servers and apps show for every kind of thing.

use ratatui::crossterm::event::KeyCode;
use serde::de::DeserializeOwned;

use super::super::apps::{self, Stats};
use super::super::screen::{Content, Page, Tone};
use super::super::server::{self, Engine, Kind, ServerRef};
use super::super::state::State;
use super::super::view::Theme;
use super::{app, key, screen};

fn read<T: DeserializeOwned>(json: &str) -> T {
    serde_json::from_str(json).unwrap()
}

fn cells(content: &Content) -> Vec<Vec<&str>> {
    content
        .rows
        .iter()
        .map(|row| row.cells.iter().map(|(text, _)| text.as_str()).collect())
        .collect()
}

#[test]
fn every_kind_of_the_inventory_has_its_row() {
    let items: Vec<rakitra_api::InventoryEntry> = [
        r#"{"type":"container","id":"c","name":"db","image":"pg","state":"exited","status":"","ports":"80","rakitra":false}"#,
        r#"{"type":"pod","id":"p","name":"pod","status":"Degraded","containers":2}"#,
        r#"{"type":"image","id":"i","name":"nginx","size":"1MB"}"#,
        r#"{"type":"volume","name":"data","driver":"local","rakitra":true}"#,
        r#"{"type":"network","id":"n","name":"back","driver":"bridge","rakitra":false}"#,
    ]
    .into_iter()
    .map(read)
    .collect();
    let content = server::inventory(Kind::Containers, &items);
    assert_eq!(
        cells(&content),
        [
            vec!["db", "exited", "pg", "80", ""],
            vec!["pod", "Degraded", "2"],
            vec!["nginx", "1MB", "i"],
            vec!["data", "local", "Rakitra"],
            vec!["back", "bridge", ""],
        ]
    );
}

#[test]
fn every_page_of_a_server_is_drawn_with_its_keys() {
    let shown = ServerRef {
        id: "0190b0e0-0000-7000-8000-000000000002".to_owned(),
        name: "web1".to_owned(),
    };
    for kind in Kind::ALL {
        let mut state = State::new("local".to_owned());
        state.replace(Page::Server(shown.clone(), kind, Engine::Podman), None);
        state.show(server::inventory(kind, &[]));
        let drawn = screen(&mut state, Theme::Plain);
        assert!(drawn.contains(kind.name()), "{drawn}");
        assert!(drawn.contains("NAME"), "{drawn}");
    }
}

#[test]
fn an_empty_log_says_so() {
    let logs = read(r#"{"entries":[]}"#);
    assert_eq!(server::logs(&logs), Content::message("No log lines."));
}

#[test]
fn an_app_that_is_unmeasured_or_has_no_instance_says_which() {
    for (usage, word, tone) in [
        (
            r#"{"measured":false,"instances":0,"memory_bytes":0,"cpu_usec":0,"sampled_at_unix_ms":0}"#,
            "unknown",
            Tone::Muted,
        ),
        (
            r#"{"measured":true,"instances":0,"memory_bytes":0,"cpu_usec":0,"sampled_at_unix_ms":0}"#,
            "stopped",
            Tone::Warn,
        ),
    ] {
        let listing = app("web");
        let mut stats = Stats::default();
        stats.read(read(usage));
        let content = apps::content(
            std::slice::from_ref(&listing),
            &[(listing.id.clone(), stats)].into(),
        );
        let row = &content.rows[0].cells;
        assert!(row.contains(&(word.to_owned(), tone)), "{row:?}");
    }
}

#[test]
fn a_paste_with_no_form_open_is_dropped() {
    let mut state = State::new("local".to_owned());
    state.paste("rm -rf /");
    assert!(state.modal.is_none());
    state.key(key(KeyCode::Char('q')));
}
