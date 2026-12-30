use rakitra_core::{CpuQuota, ProjectName};

use super::*;
use crate::EXIT_USAGE;

const ID: &str = "01936f3e-1a2b-7c3d-8e4f-5a6b7c8d9e01";

#[test]
fn path_puts_an_id_in_its_place() {
    assert_eq!(
        path("/v1/projects/{id}/environments", ID).unwrap(),
        format!("/v1/projects/{ID}/environments")
    );
}

#[test]
fn path_replaces_the_first_placeholder_only() {
    assert_eq!(path("/{id}/{id}", ID).unwrap(), format!("/{ID}/{{id}}"));
}

#[test]
fn path_refuses_anything_but_an_id() {
    for id in [
        "",
        "..",
        "../session",
        "x/y",
        "?name=x",
        // Version 4: not an id rakitrad makes.
        "01936f3e-1a2b-4c3d-8e4f-5a6b7c8d9e01",
        // Braces, a tail or a space around an id.
        "{01936f3e-1a2b-7c3d-8e4f-5a6b7c8d9e01}",
        "01936f3e-1a2b-7c3d-8e4f-5a6b7c8d9e01/..",
        " 01936f3e-1a2b-7c3d-8e4f-5a6b7c8d9e01",
    ] {
        let error = path("/v1/projects/{id}", id).unwrap_err();
        assert!(matches!(error, Error::Decode(_)), "{id:?}: {error:?}");
        let failure = Failure::from(&error);
        assert!(
            failure
                .message
                .contains("rakitrad sent an id that is not an id"),
            "{id:?}: {}",
            failure.message
        );
    }
}

#[test]
fn parse_names_what_was_wrong() {
    let name: ProjectName = parse("shop", "NAME").unwrap();
    assert_eq!(name.as_str(), "shop");

    let failure = parse::<ProjectName>("Shop", "NAME").unwrap_err();
    assert_eq!(failure.exit, EXIT_USAGE);
    assert!(failure.message.starts_with("NAME: "), "{}", failure.message);

    let failure = parse::<CpuQuota>("x", "--cpu").unwrap_err();
    assert!(
        failure.message.starts_with("--cpu: "),
        "{}",
        failure.message
    );
}

#[test]
fn a_missing_thing_is_not_found() {
    let Error::Api { status, detail } = missing("gone".to_owned()) else {
        panic!("not an API error");
    };
    assert_eq!(status, 404);
    assert_eq!(detail.code, ErrorCode::NotFound);
    assert_eq!(detail.message, "gone");
}

/// What [`remote`] makes of a `RAKITRA_TOKEN` of `text`.
fn with_env_token(text: &str) -> Result<Target, Failure> {
    let context = Context {
        config: None,
        api_token: Some(secrecy::SecretString::from(text)),
        ..Context::default()
    };
    let options = Options {
        json: false,
        no_input: true,
        remote: None,
    };
    remote(&context, &options)
}

#[test]
fn an_api_token_from_the_environment_is_the_token_sent() {
    let text = format!("rkt1_{}", "a".repeat(64));
    let target = with_env_token(&text).unwrap();
    assert_eq!(target.remote.token.unwrap().expose(), text);
}

#[test]
fn a_text_that_is_no_api_token_is_refused_and_not_skipped() {
    for text in [
        "rkt1_".to_owned(),
        "hello".to_owned(),
        format!("rks1_{}", "a".repeat(64)),
        format!("rkt1_{}", "A".repeat(64)),
        format!("rkt1_{}\n", "a".repeat(64)),
    ] {
        let failure = with_env_token(&text).unwrap_err();
        assert_eq!(failure.exit, EXIT_USAGE, "{text:?}");
        assert!(
            !failure.message.contains(&"a".repeat(64)),
            "the message repeats the token"
        );
    }
}
