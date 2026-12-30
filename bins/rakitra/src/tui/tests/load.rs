//! Every page, against an id that is not one and against a server that
//! answers with nonsense at each of the requests the page makes.

use super::super::load::{load, measure};
use super::super::screen::{AccountTab, AppRef, DatabaseRef, Page, ProjectRef, Tab};
use super::super::server::{Engine, Kind, ServerRef};
use super::super::state::State;
use super::app;
use crate::testing::*;
use crate::transport::request;
use crate::{Options, call};
use rakitra_client::Client;

const ID: &str = "0190b0e0-0000-7000-8000-000000000001";

/// Whether loading `page`, or measuring an app, fails against `replies`.
fn fails(replies: &[&str], page: Option<&Page>) -> bool {
    let answers: Vec<(&str, &str)> = replies.iter().map(|body| ("200 OK", *body)).collect();
    let script = Script::new(&answers);
    script.keep(TOKEN);
    let options = Options {
        json: false,
        no_input: false,
        remote: None,
    };
    let target = call::remote(&script.context, &options).unwrap();
    request(
        &script.context,
        &target.remote.address,
        target.remote.token.clone(),
        async |client: &mut Client| {
            let mut state = State::new("local".to_owned());
            let ended = if let Some(page) = page {
                state.page = page.clone();
                load(client, &mut state).await
            } else {
                state.queue.push_back(app("web"));
                measure(client, &mut state).await
            };
            Ok(ended.is_err())
        },
    )
    .unwrap()
}

/// Every page that asks for one thing of `id`.
fn pages(id: &str) -> Vec<Page> {
    let app = AppRef {
        id: id.to_owned(),
        name: "web".to_owned(),
        runtime: "native".to_owned(),
    };
    let server = ServerRef {
        id: id.to_owned(),
        name: "web1".to_owned(),
    };
    let tabs = [
        Tab::Logs,
        Tab::Deployments,
        Tab::Releases,
        Tab::Domains,
        Tab::Env,
        Tab::Connections,
    ];
    let mut pages: Vec<Page> = tabs
        .into_iter()
        .map(|tab| Page::App(app.clone(), tab))
        .collect();
    pages.extend(
        Kind::ALL
            .into_iter()
            .map(|kind| Page::Server(server.clone(), kind, Engine::Docker)),
    );
    pages.push(Page::Build(app, id.to_owned()));
    pages.push(Page::Backups(Some(DatabaseRef {
        id: id.to_owned(),
        name: "db".to_owned(),
    })));
    pages.push(Page::Members(ProjectRef {
        id: id.to_owned(),
        name: "shop".to_owned(),
    }));
    pages
}

#[test]
fn an_id_that_is_not_an_id_is_never_asked_for() {
    for page in pages("../users") {
        // The one reply is there so that the server listens; none is read.
        assert!(fails(&["unused"], Some(&page)), "{page:?}");
    }
}

#[test]
fn a_nonsense_answer_fails_every_page() {
    let mut all = pages(ID);
    all.extend([
        Page::Apps,
        Page::Panel,
        Page::Servers,
        Page::Databases,
        Page::Backups(None),
        Page::Users,
        Page::Account(AccountTab::Tokens),
        Page::Account(AccountTab::Passkeys),
        Page::ServerLog(
            ServerRef {
                id: ID.to_owned(),
                name: "web1".to_owned(),
            },
            "db".to_owned(),
            "/v1/logs".to_owned(),
        ),
    ]);
    for page in all {
        assert!(fails(&["nonsense"], Some(&page)), "{page:?}");
    }
}

#[test]
fn a_nonsense_second_answer_fails_a_page_of_two_requests() {
    let server = |kind| {
        let server = ServerRef {
            id: ID.to_owned(),
            name: "web1".to_owned(),
        };
        Page::Server(server, kind, Engine::Docker)
    };
    let level = r#"{"level":"view","full_until_unix_ms":null}"#;
    for kind in Kind::ALL {
        assert!(fails(&[level, "nonsense"], Some(&server(kind))), "{kind:?}");
    }
    let members = Page::Members(ProjectRef {
        id: ID.to_owned(),
        name: "shop".to_owned(),
    });
    for (first, page) in [
        (r#"{"backups":[]}"#, Page::Backups(None)),
        (r#"{"environments":[]}"#, members),
        (r#"{"projects":[]}"#, Page::Account(AccountTab::Tokens)),
    ] {
        assert!(fails(&[first, "nonsense"], Some(&page)), "{page:?}");
    }
}

#[test]
fn a_nonsense_answer_fails_measuring_an_app() {
    let usage = concat!(
        r#"{"measured":false,"instances":0,"memory_bytes":0,"#,
        r#""cpu_usec":0,"sampled_at_unix_ms":0}"#
    );
    assert!(fails(&["nonsense"], None));
    assert!(fails(&[usage, "nonsense"], None));
}

#[test]
fn the_connections_of_a_strict_app_load() {
    let page = pages(ID)
        .into_iter()
        .find(|page| matches!(page, Page::App(_, Tab::Connections)))
        .unwrap();
    for strict in [true, false] {
        let body = format!(r#"{{"strict":{strict},"connections":[]}}"#);
        assert!(!fails(&[&body], Some(&page)), "strict {strict}");
    }
}
