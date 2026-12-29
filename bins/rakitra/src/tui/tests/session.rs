//! The whole loop: scripted keys, a fake rakitrad and a screen in memory.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::io;
use std::rc::Rc;

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::super::state::State;
use super::super::view::Theme;
use super::super::{Draw, End, Keys, Typed, or_interrupted, session};
use super::key;
use crate::testing::*;
use crate::transport::request;
use crate::{Options, call};

/// One thing the person does: a key, a paste, or nothing for one turn.
enum Step {
    Key(KeyCode),
    Paste(&'static str),
    Idle,
}

/// Gives its steps while the UI waits, then leaves with Ctrl-C. While a
/// request is under way nothing is typed, so that no run depends on how
/// long an answer takes.
struct Played(VecDeque<Step>);

impl Keys for Played {
    fn next(&mut self, busy: bool) -> io::Result<Option<Typed>> {
        if busy {
            return Ok(None);
        }
        Ok(match self.0.pop_front() {
            Some(Step::Key(code)) => Some(Typed::Key(key(code))),
            Some(Step::Paste(text)) => Some(Typed::Paste(text.to_owned())),
            Some(Step::Idle) => None,
            // Ctrl-C leaves from a form or a question too.
            None => Some(Typed::Key(KeyEvent::new(
                KeyCode::Char('c'),
                KeyModifiers::CONTROL,
            ))),
        })
    }
}

/// A screen that keeps what each draw showed.
struct Frames {
    terminal: Terminal<TestBackend>,
    drawn: Rc<RefCell<String>>,
}

impl Draw for Frames {
    fn draw(&mut self, state: &mut State, theme: Theme) -> io::Result<()> {
        Draw::draw(&mut self.terminal, state, theme)?;
        for line in self.terminal.backend().buffer().content.chunks(110) {
            let mut drawn = self.drawn.borrow_mut();
            drawn.extend(line.iter().map(ratatui::buffer::Cell::symbol));
            drawn.push('\n');
        }
        Ok(())
    }
}

struct Run {
    /// Every frame, one after another.
    drawn: String,
    /// The method and path of each request, and its body.
    sent: Vec<(String, String)>,
    /// What the session ended with, `None` when the person left.
    failed: Option<String>,
}

/// Plays `steps` against a rakitrad that answers with `replies`.
fn play(replies: &[(&str, &str)], steps: Vec<Step>) -> Run {
    let script = Script::new(replies);
    script.keep(TOKEN);
    let options = Options {
        json: false,
        no_input: false,
        remote: None,
    };
    let context = &script.context;
    let target = call::remote(context, &options).unwrap();
    let drawn = Rc::new(RefCell::new(String::new()));
    let mut keys = Played(steps.into());
    let failed = request(
        context,
        &target.remote.address,
        target.remote.token.clone(),
        async |client| {
            let screen = || {
                Ok(Frames {
                    terminal: Terminal::new(TestBackend::new(110, 16)).unwrap(),
                    drawn: drawn.clone(),
                })
            };
            let ended = session(client, context, &target, Theme::Plain, screen, &mut keys);
            match ended.await {
                Ok(()) => Ok(None),
                Err(End::Terminal(error)) => Ok(Some(error.to_string())),
                Err(End::Api(error)) => Ok(Some(error.to_string())),
            }
        },
    )
    .unwrap();
    let sent = script
        .seen()
        .into_iter()
        .map(|seen| {
            let line = seen.head.split(" http/").next().unwrap_or_default();
            (line.to_owned(), seen.body)
        })
        .collect();
    Run {
        drawn: drawn.take(),
        sent,
        failed,
    }
}

impl Run {
    fn shows(&self, parts: &[&str]) {
        for part in parts {
            assert!(self.drawn.contains(part), "no {part:?} in:\n{}", self.drawn);
        }
    }

    fn asked(&self, lines: &[&str]) {
        let asked: Vec<&str> = self.sent.iter().map(|(line, _)| line.as_str()).collect();
        assert_eq!(asked, lines, "{}", self.drawn);
    }
}

fn keys(text: &str) -> impl Iterator<Item = Step> {
    text.chars().map(|c| Step::Key(KeyCode::Char(c)))
}

const APP: &str = "0190b0e0-0000-7000-8000-000000000001";
const SERVER: &str = "0190b0e0-0000-7000-8000-000000000002";

const APPS: &str = r#"{"apps":[{"id":"0190b0e0-0000-7000-8000-000000000001","name":"web","project_id":"p","project_name":"shop","environment_id":"e","environment_name":"production","runtime":"native"}]}"#;
const USAGE: &str = r#"{"measured":true,"instances":1,"memory_bytes":1048576,"cpu_usec":5,"sampled_at_unix_ms":1000}"#;
const DEPLOYMENTS: &str = r#"{"deployments":[{"id":"0190b0e0-0000-7000-8000-000000000003","app_id":"0190b0e0-0000-7000-8000-000000000001","release_id":null,"kind":"git","state":"live","failure":null,"actor":"ana","created_at_unix_ms":0,"started_at_unix_ms":null,"finished_at_unix_ms":null}]}"#;
const LOGS: &str =
    r#"{"entries":[{"time_unix_us":1000000,"port":40000,"priority":6,"message":"listening"}]}"#;
const SERVERS: &str = r#"{"servers":[{"id":"0190b0e0-0000-7000-8000-000000000002","name":"web1","role":"main","created_at_unix_ms":0,"certificate_expires_at_unix_ms":null,"token_expires_at_unix_ms":null}]}"#;
const MANAGE: &str = r#"{"level":"manage","full_until_unix_ms":null}"#;
const CONTAINERS: &str = r#"{"items":[{"type":"container","id":"1","name":"db","image":"pg","state":"running","status":"up","ports":"","rakitra":true}],"next":null}"#;
const SERVICES: &str = r#"{"services":[{"name":"nginx","state":"active","boot":"enabled","protected":false}],"next":null}"#;
const ITEMS: &str = r#"{"items":[{"name":"key","updated_at_unix_ms":0}]}"#;
const DONE: (&str, &str) = ("204 No Content", "");

fn ok(body: &str) -> (&str, &str) {
    ("200 OK", body)
}

#[test]
fn the_apps_are_listed_then_measured_one_at_a_time() {
    let played = play(
        &[ok(APPS), ok(USAGE), ok(DEPLOYMENTS)],
        vec![Step::Idle, Step::Idle],
    );
    assert_eq!(played.failed, None);
    played.shows(&["web", "running", "1.0M", "live"]);
    played.asked(&[
        "get /v1/apps",
        &format!("get /v1/apps/{APP}/usage"),
        &format!("get /v1/apps/{APP}/deployments?limit=1"),
    ]);
}

#[test]
fn an_app_is_read_tab_by_tab_and_deployed() {
    let steps = [Step::Key(KeyCode::Enter), Step::Key(KeyCode::Char('2'))]
        .into_iter()
        .chain([Step::Key(KeyCode::Enter)])
        .chain([Step::Key(KeyCode::Esc)])
        .chain(keys("dy"))
        .collect();
    let chunk = r#"{"text":"compiling\n","next":10,"finished":true}"#;
    let played = play(
        &[
            ok(APPS),
            ok(LOGS),
            ok(DEPLOYMENTS),
            ok(chunk),
            ok(DEPLOYMENTS),
            DONE,
            ok(DEPLOYMENTS),
        ],
        steps,
    );
    assert_eq!(played.failed, None);
    played.shows(&[
        "listening",
        "compiling",
        "Deploy web?",
        "Deployment of web queued.",
    ]);
    let base = format!("/v1/apps/{APP}");
    assert_eq!(played.sent[5].0, format!("post {base}/deployments"));
    assert_eq!(played.sent[5].1, r#"{"kind":"git"}"#);
}

#[test]
fn a_change_that_needs_the_password_again_is_sent_again() {
    let mut steps: Vec<Step> = keys("dy").collect();
    steps.push(Step::Paste("hunter2"));
    steps.push(Step::Key(KeyCode::Enter));
    let refused = error("reauth_required");
    let second = error("second_factor_required");
    let signed = good();
    let played = play(
        &[
            ok(APPS),
            ("403 Forbidden", &refused),
            ("403 Forbidden", &second),
        ],
        steps,
    );
    assert_eq!(played.failed, None);
    played.shows(&["your password again", "second factor"]);
    assert!(!played.drawn.contains("hunter2"));

    let mut steps: Vec<Step> = keys("dy").collect();
    steps.push(Step::Paste("hunter2"));
    steps.push(Step::Key(KeyCode::Enter));
    let played = play(
        &[
            ok(APPS),
            ("403 Forbidden", &refused),
            ok(&signed),
            DONE,
            ok(DEPLOYMENTS),
        ],
        steps,
    );
    assert_eq!(played.failed, None);
    played.shows(&["Deployment of web queued."]);
    assert!(played.sent[2].1.contains("hunter2"), "{}", played.sent[2].1);
    assert_eq!(played.sent[3].0, format!("post /v1/apps/{APP}/deployments"));

    let mut steps: Vec<Step> = keys("dy").collect();
    steps.push(Step::Paste("wrong"));
    steps.push(Step::Key(KeyCode::Enter));
    let wrong = error("invalid_credentials");
    let played = play(
        &[
            ok(APPS),
            ("403 Forbidden", &refused),
            ("403 Forbidden", &wrong),
        ],
        steps,
    );
    played.shows(&["invalid_credentials said"]);
}

#[test]
fn a_refusal_is_shown_and_an_ended_session_leaves_the_ui() {
    let missing = error("not_found");
    let played = play(
        &[ok(APPS), ("404 Not Found", &missing)],
        vec![Step::Key(KeyCode::Enter)],
    );
    assert_eq!(played.failed, None);
    played.shows(&["not_found said", "Nothing to show."]);

    let ended = error("unauthenticated");
    let played = play(
        &[ok(APPS), ("401 Unauthorized", &ended)],
        vec![Step::Key(KeyCode::Enter)],
    );
    assert_eq!(played.failed.as_deref(), Some("unauthenticated said"));
}

#[test]
fn releases_domains_env_and_connections_are_shown_and_changed() {
    let releases = r#"{"releases":[{"id":"0190b0e0-0000-7000-8000-000000000004","app_id":"0190b0e0-0000-7000-8000-000000000001","program_place":"release","program":"bin","args":[],"live":false,"created_at_unix_ms":0,"live_at_unix_ms":null}]}"#;
    let domains = r#"{"domains":[{"id":"0190b0e0-0000-7000-8000-000000000005","app_id":"0190b0e0-0000-7000-8000-000000000001","host":"shop.example.com","redirect_to":null,"created_at_unix_ms":0,"certificate":{"state":"none","not_after_unix_ms":null,"failures":0,"next_attempt_unix_ms":null,"last_error":null}}]}"#;
    let vars = r#"{"env_vars":[{"name":"TOKEN","created_at_unix_ms":0,"updated_at_unix_ms":0}]}"#;
    let value = r#"{"name":"TOKEN","value":"s3cret"}"#;
    let network = r#"{"strict":false,"connections":[{"name":"db","port":5432,"app_id":null,"app_name":null,"address":"127.0.0.1:5432","created_at_unix_ms":0}]}"#;
    let mut steps = vec![Step::Key(KeyCode::Enter)];
    // Releases: roll back.
    steps.extend(keys("3"));
    steps.push(Step::Key(KeyCode::Enter));
    steps.extend(keys("y"));
    // Domains: renew, then remove.
    steps.extend(keys("4cxy"));
    // Env: show a value and close it.
    steps.extend(keys("5"));
    steps.push(Step::Key(KeyCode::Enter));
    steps.extend(keys("z"));
    // Connections: strict on, then remove one.
    steps.extend(keys("6sy"));
    let played = play(
        &[
            ok(APPS),
            ok(LOGS),
            ok(releases),
            DONE,
            ok(DEPLOYMENTS),
            ok(domains),
            DONE,
            ok(domains),
            DONE,
            ok(domains),
            ok(vars),
            ok(value),
            ok(network),
            DONE,
            ok(network),
        ],
        steps,
    );
    assert_eq!(played.failed, None);
    played.shows(&[
        "Roll web back",
        "shop.example.com",
        "Remove the domain",
        "s3cret",
        "Strict: off.",
        "Turn strict on?",
        "Strict is on.",
    ]);
}

#[test]
fn the_panel_is_confirmed_and_its_domain_set() {
    let panel =
        r#"{"mode":"private","domain":null,"pending":{"back_to":"public","deadline_unix_ms":0}}"#;
    let mut steps: Vec<Step> = keys("pcmyh").collect();
    steps.push(Step::Paste("panel.example.com"));
    steps.push(Step::Key(KeyCode::Enter));
    steps.push(Step::Key(KeyCode::Esc));
    let played = play(
        &[
            ok(APPS),
            ok(panel),
            DONE,
            ok(panel),
            DONE,
            ok(panel),
            DONE,
            ok(panel),
            ok(APPS),
        ],
        steps,
    );
    assert_eq!(played.failed, None);
    played.shows(&[
        "A switch waits",
        "The switch is confirmed.",
        "Serve the panel to the internet",
        "The panel is public.",
        "The panel's domain is panel.example.com.",
    ]);
}

#[test]
fn a_server_is_browsed_and_what_it_holds_is_changed() {
    let logs = r#"{"entries":[{"time_unix_us":1000000,"message":"ready"}]}"#;
    let empty = r#"{"items":[],"next":null}"#;
    let first = r#"{"items":[],"next":1}"#;
    let mut steps: Vec<Step> = keys("v").collect();
    steps.push(Step::Key(KeyCode::Enter));
    // Containers: start, stop, then the log and back.
    steps.extend(keys("sty"));
    steps.push(Step::Key(KeyCode::Enter));
    steps.push(Step::Key(KeyCode::Esc));
    // The other engine, in two pages.
    steps.extend(keys("g"));
    // Images: pull.
    steps.extend(keys("3a"));
    steps.push(Step::Paste("nginx"));
    steps.push(Step::Key(KeyCode::Enter));
    let played = play(
        &[
            ok(APPS),
            ok(SERVERS),
            ok(MANAGE),
            ok(CONTAINERS),
            DONE,
            ok(MANAGE),
            ok(CONTAINERS),
            DONE,
            ok(MANAGE),
            ok(CONTAINERS),
            ok(logs),
            ok(MANAGE),
            ok(CONTAINERS),
            ok(MANAGE),
            ok(first),
            ok(empty),
            ok(MANAGE),
            ok(empty),
            DONE,
            ok(MANAGE),
            ok(empty),
        ],
        steps,
    );
    assert_eq!(played.failed, None);
    played.shows(&[
        "Management: manage",
        "Started db.",
        "Stop db?",
        "Stopped db.",
        "ready",
        "Pulled nginx.",
    ]);
    let base = format!("/v1/servers/{SERVER}");
    assert_eq!(
        played.sent[15].0,
        format!("get {base}/inventory?source=docker&kind=containers&offset=1")
    );
}

#[test]
fn services_secrets_and_configs_are_changed() {
    let value = r#"{"name":"key","value":"plain-value"}"#;
    let mut steps: Vec<Step> = keys("v").collect();
    steps.push(Step::Key(KeyCode::Enter));
    steps.extend(keys("6fy"));
    steps.extend(keys("7a"));
    steps.push(Step::Paste("token"));
    steps.push(Step::Key(KeyCode::Enter));
    steps.push(Step::Paste("hunter2"));
    steps.push(Step::Key(KeyCode::Enter));
    steps.extend(keys("8"));
    steps.push(Step::Key(KeyCode::Enter));
    let played = play(
        &[
            ok(APPS),
            ok(SERVERS),
            ok(MANAGE),
            ok(CONTAINERS),
            ok(MANAGE),
            ok(SERVICES),
            DONE,
            ok(MANAGE),
            ok(SERVICES),
            ok(MANAGE),
            ok(ITEMS),
            DONE,
            ok(MANAGE),
            ok(ITEMS),
            ok(MANAGE),
            ok(ITEMS),
            ok(value),
        ],
        steps,
    );
    assert_eq!(played.failed, None);
    played.shows(&[
        "Disable nginx?",
        "Disabled nginx.",
        "Set token.",
        "plain-value",
    ]);
    assert!(!played.drawn.contains("hunter2"));
    assert_eq!(played.sent[11].1, r#"{"value":"hunter2"}"#);
}

#[test]
fn what_a_server_refuses_to_list_is_said_on_its_page() {
    let off = error("management_off");
    let mut steps: Vec<Step> = keys("v").collect();
    steps.push(Step::Key(KeyCode::Enter));
    let played = play(
        &[ok(APPS), ok(SERVERS), ok(MANAGE), ("409 Conflict", &off)],
        steps,
    );
    assert_eq!(played.failed, None);
    played.shows(&["management_off said", "Management: manage"]);
}

#[test]
fn control_c_stops_waiting_and_other_keys_are_kept() {
    struct Busy(VecDeque<KeyEvent>);
    impl Keys for Busy {
        fn next(&mut self, busy: bool) -> io::Result<Option<Typed>> {
            assert!(busy);
            Ok(self.0.pop_front().map(Typed::Key))
        }
    }
    let interrupt = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
    let mut busy = Busy([key(KeyCode::Char('a')), interrupt].into());
    let mut typed = VecDeque::new();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    let done = runtime.block_on(or_interrupted(
        std::future::pending::<()>(),
        &mut busy,
        &mut typed,
    ));
    assert_eq!(done.unwrap(), None);
    assert_eq!(typed.len(), 1);
}

#[test]
fn the_command_fails_before_it_takes_the_screen() {
    let script = Script::new(&[]);
    script.keep(TOKEN);
    let mut prompt = FakePrompt::lines(&[]);
    let context = &script.context;
    let out = rakitra(&["tui"], context, None, Some(&mut prompt));
    assert!(out.stderr.contains("needs a terminal"), "{}", out.stderr);
    let out = rakitra_on_terminal(&["tui"], context, None, None);
    assert!(out.stderr.contains("needs a terminal"), "{}", out.stderr);
    let json = ["--json", "tui"];
    let out = rakitra_on_terminal(&json, context, None, Some(&mut prompt));
    assert!(out.stderr.contains("no --json"), "{}", out.stderr);
    assert!(script.seen().is_empty());

    // The first load is refused, so the terminal is never touched.
    for (status, code) in [
        ("401 Unauthorized", "unauthenticated"),
        ("500 Internal Server Error", "internal_error"),
    ] {
        let refused = error(code);
        let script = Script::new(&[(status, &refused)]);
        script.keep(TOKEN);
        let out = rakitra_on_terminal(&["tui"], &script.context, None, Some(&mut prompt));
        assert_ne!(out.code, 0);
        assert!(out.stderr.contains(code), "{}", out.stderr);
    }
}

#[test]
fn services_are_read_page_by_page_until_one_does_not_move_on() {
    let first = r#"{"services":[{"name":"nginx","state":"active","boot":"enabled","protected":false}],"next":1}"#;
    let stuck = r#"{"services":[{"name":"redis","state":"active","boot":"enabled","protected":false}],"next":1}"#;
    let mut steps: Vec<Step> = keys("v").collect();
    steps.push(Step::Key(KeyCode::Enter));
    steps.extend(keys("6"));
    let played = play(
        &[
            ok(APPS),
            ok(SERVERS),
            ok(MANAGE),
            ok(CONTAINERS),
            ok(MANAGE),
            ok(first),
            ok(stuck),
        ],
        steps,
    );
    assert_eq!(played.failed, None);
    played.shows(&["nginx", "redis"]);
    let base = format!("/v1/servers/{SERVER}/services");
    assert_eq!(played.sent[5].0, format!("get {base}?offset=0"));
    assert_eq!(played.sent[6].0, format!("get {base}?offset=1"));
}

#[test]
fn a_session_that_ends_while_a_server_is_listed_is_left() {
    let gone = r#"{"error":{"code":"unauthenticated","message":"signed out"}}"#;
    let mut steps: Vec<Step> = keys("v").collect();
    steps.push(Step::Key(KeyCode::Enter));
    let played = play(
        &[
            ok(APPS),
            ok(SERVERS),
            ok(MANAGE),
            ("401 Unauthorized", gone),
        ],
        steps,
    );
    assert!(played.failed.unwrap().contains("signed out"));
}

/// Gives the same key `left` times, then nothing, only while a request is
/// under way.
struct Busy {
    left: usize,
}

impl Keys for Busy {
    fn next(&mut self, busy: bool) -> io::Result<Option<Typed>> {
        assert!(busy);
        let Some(left) = self.left.checked_sub(1) else {
            return Ok(None);
        };
        self.left = left;
        Ok(Some(Typed::Key(key(KeyCode::Char('a')))))
    }
}

struct Broken;

impl Keys for Broken {
    fn next(&mut self, _busy: bool) -> io::Result<Option<Typed>> {
        Err(io::Error::other("no keys"))
    }
}

#[tokio::test]
async fn only_so_much_typed_during_a_request_is_kept() {
    let mut typed = VecDeque::new();
    let mut keys = Busy { left: 10_000 };
    let work = tokio::time::sleep(crate::tui::TICK * 3);
    let done = or_interrupted(work, &mut keys, &mut typed).await.unwrap();
    assert_eq!(done, Some(()));
    assert_eq!(typed.len(), crate::tui::TYPED_KEPT);
}

#[tokio::test]
async fn keys_that_cannot_be_read_end_the_wait() {
    let mut typed = VecDeque::new();
    let work = std::future::pending::<()>();
    let error = or_interrupted(work, &mut Broken, &mut typed)
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), "no keys");
}

#[test]
fn a_list_of_a_server_is_read_no_further_than_the_most_it_lists() {
    let service = r#"{"name":"nginx","state":"active","boot":"enabled","protected":false}"#;
    let item = r#"{"type":"container","id":"1","name":"db","image":"pg","state":"running","status":"up","ports":"","rakitra":true}"#;
    let services = format!(
        r#"{{"services":[{}],"next":2000}}"#,
        vec![service; 2000].join(",")
    );
    let containers = format!(
        r#"{{"items":[{}],"next":2000}}"#,
        vec![item; 2000].join(",")
    );
    let mut steps: Vec<Step> = keys("v").collect();
    steps.push(Step::Key(KeyCode::Enter));
    steps.extend(keys("6"));
    let played = play(
        &[
            ok(APPS),
            ok(SERVERS),
            ok(MANAGE),
            ok(&containers),
            ok(MANAGE),
            ok(&services),
        ],
        steps,
    );
    assert_eq!(played.failed, None);
    // Neither list was asked for a second page.
    assert_eq!(played.sent.len(), 6);
}
