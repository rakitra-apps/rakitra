use proptest::prelude::*;

use super::*;

fn url(text: &str) -> Result<GitUrl, ParseGitUrlError> {
    text.parse()
}

fn branch(text: &str) -> Result<GitBranch, ParseGitBranchError> {
    text.parse()
}

#[test]
fn reads_https_urls_in_their_canonical_form() {
    let cases = [
        (
            "https://github.com/rakitra-apps/rakitra.git",
            "https://github.com/rakitra-apps/rakitra.git",
        ),
        (
            "https://GitLab.Example.COM/a/b",
            "https://gitlab.example.com/a/b",
        ),
        (
            "https://git.example.com./team/app",
            "https://git.example.com/team/app",
        ),
        (
            "https://git.example.com:8443/app",
            "https://git.example.com:8443/app",
        ),
        (
            "https://git.example.com:1/app",
            "https://git.example.com:1/app",
        ),
        (
            "https://git.example.com:65535/app",
            "https://git.example.com:65535/app",
        ),
        (
            "https://example.com/~user/a_b+c@d-e.git",
            "https://example.com/~user/a_b+c@d-e.git",
        ),
        (
            "https://example.com/.hidden/x",
            "https://example.com/.hidden/x",
        ),
        ("https://example.com/a...b", "https://example.com/a...b"),
    ];
    for (input, canonical) in cases {
        let parsed = url(input).unwrap();
        assert_eq!(parsed.as_str(), canonical, "{input}");
        assert_eq!(parsed.to_string(), canonical);
        assert_eq!(parsed.as_ref(), canonical);
        assert_eq!(url(canonical).unwrap(), parsed);
    }
}

#[test]
fn refuses_urls_that_are_not_plain_https() {
    let cases = [
        ("", ParseGitUrlError::NotHttps),
        ("http://example.com/a", ParseGitUrlError::NotHttps),
        ("HTTPS://example.com/a", ParseGitUrlError::NotHttps),
        ("git@example.com:team/app.git", ParseGitUrlError::NotHttps),
        ("ssh://example.com/a", ParseGitUrlError::NotHttps),
        ("file:///srv/repo", ParseGitUrlError::NotHttps),
        (" https://example.com/a", ParseGitUrlError::NotHttps),
        ("ext::sh -c id", ParseGitUrlError::NotHttps),
        ("https://token@example.com/a", ParseGitUrlError::UserInfo),
        (
            "https://user:pass@example.com/a",
            ParseGitUrlError::UserInfo,
        ),
        (
            "https://example.com/a?x=1",
            ParseGitUrlError::QueryOrFragment,
        ),
        (
            "https://example.com/a#main",
            ParseGitUrlError::QueryOrFragment,
        ),
        ("https://example.com?/a", ParseGitUrlError::QueryOrFragment),
        ("https://example.com", ParseGitUrlError::NoPath),
        ("https://example.com/", ParseGitUrlError::NoPath),
        ("https://example.com/a/", ParseGitUrlError::EmptySegment),
        ("https://example.com//a", ParseGitUrlError::EmptySegment),
        ("https://example.com/a/./b", ParseGitUrlError::DotSegment),
        ("https://example.com/a/../b", ParseGitUrlError::DotSegment),
        ("https://example.com/..", ParseGitUrlError::DotSegment),
        (
            "https://example.com/a%2Fb",
            ParseGitUrlError::InvalidCharacter,
        ),
        (
            "https://example.com/$HOME",
            ParseGitUrlError::InvalidCharacter,
        ),
        (
            "https://example.com/a b",
            ParseGitUrlError::InvalidCharacter,
        ),
        (
            "https://example.com/a\nb",
            ParseGitUrlError::InvalidCharacter,
        ),
        (
            "https://example.com/a\\b",
            ParseGitUrlError::InvalidCharacter,
        ),
        ("https://example.com/ä", ParseGitUrlError::InvalidCharacter),
        (
            "https://example.com/a:b",
            ParseGitUrlError::InvalidCharacter,
        ),
        ("https://example.com:/a", ParseGitUrlError::Port),
        ("https://example.com:0/a", ParseGitUrlError::Port),
        ("https://example.com:65536/a", ParseGitUrlError::Port),
        ("https://example.com:08/a", ParseGitUrlError::Port),
        ("https://example.com:+8/a", ParseGitUrlError::Port),
        ("https://example.com:a/a", ParseGitUrlError::Port),
        ("https://example.com:1:2/a", ParseGitUrlError::Port),
        (
            "https://localhost/a",
            ParseGitUrlError::Host(ParseHostnameError::SingleLabel),
        ),
        (
            "https://127.0.0.1/a",
            ParseGitUrlError::Host(ParseHostnameError::NumericTopLabel),
        ),
        // The colons of an IPv6 address read as a port.
        ("https://[::1]/a", ParseGitUrlError::Port),
        (
            "https://[fe80]/a",
            ParseGitUrlError::Host(ParseHostnameError::InvalidCharacter),
        ),
        (
            "https:///a",
            ParseGitUrlError::Host(ParseHostnameError::Empty),
        ),
        (
            "https://exa_mple.com/a",
            ParseGitUrlError::Host(ParseHostnameError::InvalidCharacter),
        ),
    ];
    for (input, error) in cases {
        assert_eq!(url(input), Err(error), "{input:?}");
    }
}

#[test]
fn a_url_is_at_most_512_characters_and_32_segments() {
    let prefix = "https://example.com/";
    let longest = format!("{prefix}{}", "a".repeat(MAX_GIT_URL_LEN - prefix.len()));
    assert_eq!(longest.len(), 512);
    assert_eq!(url(&longest).unwrap().as_str(), longest);
    assert_eq!(url(&format!("{longest}b")), Err(ParseGitUrlError::TooLong));
    // Too long is found before anything else, so no part is looked at.
    assert_eq!(
        url(&"x".repeat(MAX_GIT_URL_LEN + 1)),
        Err(ParseGitUrlError::TooLong)
    );

    let deepest = format!("{prefix}{}", vec!["a"; 32].join("/"));
    assert!(url(&deepest).is_ok());
    assert_eq!(
        url(&format!("{deepest}/a")),
        Err(ParseGitUrlError::TooManySegments)
    );
}

#[test]
fn url_errors_never_repeat_the_input() {
    for input in [
        "https://ghp_secret@example.com/a",
        "https://example.com/a?token=ghp_secret",
        "https://example.com/ghp_secret%20",
        "http://ghp_secret.example.com/a",
    ] {
        let message = url(input).unwrap_err().to_string();
        assert!(!message.contains("ghp_secret"), "{message}");
    }
}

#[test]
fn urls_go_through_serde_as_their_text() {
    let parsed: GitUrl = serde_json::from_str(r#""https://Example.com/a.git""#).unwrap();
    assert_eq!(parsed.as_str(), "https://example.com/a.git");
    assert_eq!(
        serde_json::to_string(&parsed).unwrap(),
        r#""https://example.com/a.git""#
    );
    assert_eq!(
        format!("{parsed:?}"),
        r#"GitUrl("https://example.com/a.git")"#
    );
    let error = serde_json::from_str::<GitUrl>(r#""http://example.com/a""#).unwrap_err();
    assert!(
        error.to_string().contains("must start with https://"),
        "{error}"
    );
    let error = serde_json::from_str::<GitUrl>("7").unwrap_err();
    assert!(
        error
            .to_string()
            .contains("an https url of a git repository"),
        "{error}"
    );
}

#[test]
fn reads_branch_names_git_accepts() {
    for name in [
        "main",
        "release/2.x",
        "feature/a-b_c+d",
        "v1.2.3",
        "a",
        "HEADS",
        "head",
        "x.lockfile",
        "lock",
        "a/lock",
        "a/b/c",
    ] {
        let parsed = branch(name).unwrap();
        assert_eq!(parsed.as_str(), name);
        assert_eq!(parsed.to_string(), name);
        assert_eq!(parsed.as_ref(), name);
    }
}

#[test]
fn refuses_branch_names_git_would_refuse_or_read_as_options() {
    let cases = [
        ("", ParseGitBranchError::Empty),
        ("-f", ParseGitBranchError::BadStart),
        ("--upload-pack=x", ParseGitBranchError::InvalidCharacter),
        (".hidden", ParseGitBranchError::BadStart),
        ("/main", ParseGitBranchError::BadStart),
        ("main/", ParseGitBranchError::BadEnd),
        ("main.", ParseGitBranchError::BadEnd),
        ("a..b", ParseGitBranchError::DoubleDot),
        ("a//b", ParseGitBranchError::EmptySegment),
        ("a/.b", ParseGitBranchError::DotSegment),
        ("main.lock", ParseGitBranchError::LockSuffix),
        ("a.lock/b", ParseGitBranchError::LockSuffix),
        ("main.LoCk", ParseGitBranchError::LockSuffix),
        ("a/.lock", ParseGitBranchError::DotSegment),
        ("HEAD", ParseGitBranchError::Head),
        ("a b", ParseGitBranchError::InvalidCharacter),
        ("a~1", ParseGitBranchError::InvalidCharacter),
        ("a^", ParseGitBranchError::InvalidCharacter),
        ("a:b", ParseGitBranchError::InvalidCharacter),
        ("a?", ParseGitBranchError::InvalidCharacter),
        ("a*", ParseGitBranchError::InvalidCharacter),
        ("a[", ParseGitBranchError::InvalidCharacter),
        ("a\\b", ParseGitBranchError::InvalidCharacter),
        ("@", ParseGitBranchError::InvalidCharacter),
        ("a@{1}", ParseGitBranchError::InvalidCharacter),
        ("$x", ParseGitBranchError::InvalidCharacter),
        ("%x", ParseGitBranchError::InvalidCharacter),
        ("a\nb", ParseGitBranchError::InvalidCharacter),
        ("ünï", ParseGitBranchError::InvalidCharacter),
    ];
    for (input, error) in cases {
        assert_eq!(branch(input), Err(error), "{input:?}");
    }
}

#[test]
fn a_branch_name_is_at_most_255_characters() {
    let longest = "a".repeat(MAX_GIT_BRANCH_LEN);
    assert!(branch(&longest).is_ok());
    assert_eq!(
        branch(&format!("{longest}a")),
        Err(ParseGitBranchError::TooLong)
    );
}

#[test]
fn branch_names_go_through_serde_as_their_text() {
    let parsed: GitBranch = serde_json::from_str(r#""release/1""#).unwrap();
    assert_eq!(serde_json::to_string(&parsed).unwrap(), r#""release/1""#);
    assert_eq!(format!("{parsed:?}"), r#"GitBranch("release/1")"#);
    let error = serde_json::from_str::<GitBranch>(r#""HEAD""#).unwrap_err();
    assert!(error.to_string().contains("must not be HEAD"), "{error}");
    let error = serde_json::from_str::<GitBranch>("[]").unwrap_err();
    assert!(error.to_string().contains("a git branch name"), "{error}");
}

proptest! {
    #[test]
    fn every_url_the_rules_allow_is_accepted_and_kept(
        host in "[a-z][a-z0-9]{0,10}\\.[a-z]{2,6}",
        port in proptest::option::of(1_u16..),
        segments in prop::collection::vec("[A-Za-z0-9_~+@-][A-Za-z0-9._~+@-]{0,15}", 1..8),
    ) {
        let port = port.map_or_else(String::new, |port| format!(":{port}"));
        let text = format!("https://{host}{port}/{}", segments.join("/"));
        let parsed = url(&text).unwrap();
        prop_assert_eq!(parsed.as_str(), text.as_str());
    }

    #[test]
    fn parsing_never_panics_and_what_it_accepts_has_no_specials(text in "\\PC{0,80}") {
        if let Ok(parsed) = url(&text) {
            prop_assert!(parsed.as_str().starts_with("https://"));
            prop_assert!(!parsed.as_str().contains(['%', '$', ' ', '?', '#', '\\']));
        }
        if let Ok(parsed) = branch(&text) {
            prop_assert!(!parsed.as_str().starts_with('-'));
            prop_assert!(parsed.as_str().bytes().all(|b| b.is_ascii_graphic()));
        }
    }
}

#[test]
fn urls_have_the_same_origin_when_host_and_port_match() {
    let same = [
        ("https://example.com/a", "https://example.com/b/c.git"),
        ("https://Example.COM/a", "https://example.com/a"),
        ("https://example.com/a", "https://example.com:443/a"),
        ("https://example.com:8443/a", "https://example.com:8443/b"),
    ];
    for (one, two) in same {
        assert!(
            url(one).unwrap().same_origin(&url(two).unwrap()),
            "{one} {two}"
        );
        assert!(
            url(two).unwrap().same_origin(&url(one).unwrap()),
            "{two} {one}"
        );
    }
    let other = [
        ("https://example.com/a", "https://example.org/a"),
        ("https://example.com/a", "https://git.example.com/a"),
        ("https://example.com/a", "https://example.com:8443/a"),
        ("https://example.com:8443/a", "https://example.com:8444/a"),
        ("https://example.com:443/a", "https://example.com:4430/a"),
    ];
    for (one, two) in other {
        assert!(
            !url(one).unwrap().same_origin(&url(two).unwrap()),
            "{one} {two}"
        );
        assert!(
            !url(two).unwrap().same_origin(&url(one).unwrap()),
            "{two} {one}"
        );
    }
}
