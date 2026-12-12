use std::os::unix::fs::symlink;

use tempfile::TempDir;

use super::*;
use crate::toolchain::ToolchainKind;

fn source(files: &[(&str, &str)]) -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (name, text) in files {
        let path = dir.path().join(name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, text).unwrap();
    }
    dir
}

fn plan(files: &[(&str, &str)]) -> Result<Plan, DetectError> {
    detect(source(files).path())
}

fn args(start: &Start) -> Vec<&str> {
    start.args.iter().map(CommandArg::as_str).collect()
}

fn program(start: &Start) -> String {
    match &start.program {
        Program::Release(path) => format!("release:{path}"),
        Program::Toolchain(path) => format!("toolchain:{path}"),
    }
}

#[test]
fn an_index_html_is_a_static_site() {
    let plan = plan(&[("index.html", "<h1>hi</h1>")]).unwrap();
    assert_eq!(plan.kind, ProjectKind::Static);
    assert_eq!(plan.toolchain, None);
    assert_eq!(plan.steps, []);
    assert_eq!(plan.start, None);
}

#[test]
fn a_source_with_no_marker_is_refused_naming_the_files() {
    let error = plan(&[("README.md", "hi"), ("site/index.html", "")]).err();
    assert!(matches!(error, Some(DetectError::Unrecognized)));
    let message = DetectError::Unrecognized.to_string();
    assert!(message.contains("go.mod") && message.contains("package.json"));
}

#[test]
fn go_mod_wins_over_package_json_and_index_html() {
    let plan = plan(&[
        ("go.mod", "module example.com/web\n\ngo 1.22\n"),
        ("main.go", "// Command web.\npackage main\n"),
        ("package.json", "{}"),
        ("index.html", ""),
    ])
    .unwrap();
    assert_eq!(plan.kind, ProjectKind::Go);
    assert_eq!(plan.toolchain, Some(Toolchain::go()));
    assert_eq!(plan.steps, vec![Step::GoBuild { package: None }]);
    let start = plan.start.expect("go starts");
    assert_eq!(program(&start), "release:.rakitra/app");
    assert_eq!(start.args.len(), 0);
}

#[test]
fn go_main_under_cmd_is_found_when_the_root_is_a_library() {
    let plan = plan(&[
        ("go.mod", "module example.com/web\n"),
        ("lib.go", "package web\n"),
        ("main_test.go", "package main\n"),
        ("cmd/server/main.go", "package main\n"),
    ])
    .unwrap();
    assert_eq!(
        plan.steps,
        vec![Step::GoBuild {
            package: Some(crate::fixed::<ReleasePath>("cmd/server"))
        }]
    );
}

#[test]
fn go_without_one_main_package_is_refused() {
    for files in [
        vec![("go.mod", "module m\n"), ("lib.go", "package m\n")],
        vec![
            ("go.mod", "module m\n"),
            ("cmd/a/main.go", "package main\n"),
            ("cmd/b/main.go", "package main\n"),
        ],
        vec![("go.mod", "module m\n"), ("cmd", "a file")],
    ] {
        assert!(
            matches!(plan(&files), Err(DetectError::NoMainPackage)),
            "{files:?}"
        );
    }
}

#[test]
fn go_main_package_line_forms() {
    for text in [
        "package main\n",
        "package main // the command\n",
        "\tpackage main\r\n",
    ] {
        let plan = plan(&[("go.mod", "module m\n"), ("a.go", text)]);
        assert!(
            matches!(plan, Ok(Plan { ref steps, .. }) if steps == &[Step::GoBuild { package: None }]),
            "{text:?}"
        );
    }
    let not_main = plan(&[("go.mod", "module m\n"), ("a.go", "package mainly\n")]);
    assert!(matches!(not_main, Err(DetectError::NoMainPackage)));
}

#[test]
fn go_directives_are_read_and_a_newer_go_is_refused() {
    let newest = Toolchain::go().version();
    for (line, ok) in [
        ("go 1.22", true),
        ("go 1.22.3 // pinned", true),
        ("go\t1.23rc1", true),
        ("go 1.27.5", true),
        ("go 1.99", false),
        ("go 2.0", false),
    ] {
        let result = plan(&[
            ("go.mod", &format!("module m\n{line}\n")),
            ("main.go", "package main"),
        ]);
        match (ok, result) {
            (true, Ok(_)) => {}
            (false, Err(DetectError::GoTooNew { newest: n, .. })) => assert_eq!(n, newest),
            (_, other) => panic!("{line}: {other:?}"),
        }
    }
    // `gopls` and `godebug` lines are not the go directive.
    assert_eq!(
        go_directive(b"godebug x=1\ntoolchain go1.30.0\n").ok(),
        Some(None)
    );
    let message = DetectError::GoTooNew {
        wanted: Version::new(1, 99, 0),
        newest,
    }
    .to_string();
    assert!(message.contains("1.99.0") && message.contains(&newest.to_string()));
}

#[test]
fn broken_go_directives_name_their_line() {
    for (text, line) in [
        ("module m\ngo one\n", 2),
        ("go 1\n", 1),
        ("go 1.x\n", 1),
        ("\n\ngo 1.2.3.4\n", 3),
        ("go 1.2.x\n", 1),
    ] {
        match go_directive(text.as_bytes()) {
            Err(DetectError::Invalid {
                file: "go.mod",
                line: l,
                ..
            }) => assert_eq!(l, line, "{text:?}"),
            other => panic!("{text:?}: {other:?}"),
        }
    }
    assert!(matches!(
        go_directive(&[0xff, 0xfe]),
        Err(DetectError::Invalid { line: 0, .. })
    ));
}

#[test]
fn node_builds_with_npm_ci_and_its_build_script() {
    let plan = plan(&[
        (
            "package.json",
            r#"{"name":"web","scripts":{"build":"vite build","start":"node build/index.js --port=3000"},"engines":{"node":">=22 <25"}}"#,
        ),
        ("package-lock.json", "{}"),
    ])
    .unwrap();
    assert_eq!(plan.kind, ProjectKind::Node);
    let toolchain = plan.toolchain.expect("node has one");
    assert_eq!(toolchain.kind(), ToolchainKind::Node);
    assert_eq!(toolchain.version(), Version::new(24, 24, 0));
    assert_eq!(plan.steps, vec![Step::NpmCi, Step::NpmRunBuild]);
    let start = plan.start.expect("node starts");
    assert_eq!(program(&start), "toolchain:node@24.24.0/bin/node");
    assert_eq!(args(&start), ["build/index.js", "--port=3000"]);
}

#[test]
fn start_scripts_a_shell_would_read_go_to_npm() {
    for script in [
        "node server.js && echo done",
        "NODE_ENV=production node server.js",
        "node $ENTRY",
        "node",
        "nodemon server.js",
        "node 'server.js'",
        r"node\tserver.js",
    ] {
        let package = format!(r#"{{"scripts":{{"start":"{script}"}}}}"#);
        let plan = plan(&[("package.json", &package), ("package-lock.json", "")]).unwrap();
        let start = plan.start.expect("starts");
        assert!(program(&start).ends_with("/bin/npm"), "{script}");
        assert_eq!(args(&start), ["start"], "{script}");
        assert_eq!(plan.steps, vec![Step::NpmCi]);
    }
}

#[test]
fn without_a_start_script_node_runs_main_or_server_js() {
    let with_main = plan(&[
        (
            "package.json",
            r#"{"main":"./dist/app.js","scripts":{"test":"x"}}"#,
        ),
        ("package-lock.json", ""),
    ])
    .unwrap();
    let start = with_main.start.expect("starts");
    assert_eq!(args(&start), ["./dist/app.js"]);
    assert_eq!(
        with_main.toolchain.map(Toolchain::version),
        Some(Toolchain::node(None).version())
    );

    let with_server = plan(&[
        ("package.json", "{}"),
        ("package-lock.json", ""),
        ("server.js", ""),
    ])
    .unwrap();
    let start = with_server.start.expect("starts");
    assert_eq!(args(&start), ["server.js"]);

    let nothing = plan(&[("package.json", "{}"), ("package-lock.json", "")]);
    assert!(matches!(nothing, Err(DetectError::NothingToStart)));
    let bad = plan(&[
        ("package.json", r#"{"main":""}"#),
        ("package-lock.json", ""),
    ]);
    assert!(matches!(bad, Err(DetectError::BadArgument)));
}

#[test]
fn node_needs_a_lockfile() {
    let error = plan(&[("package.json", r#"{"main":"a.js"}"#)]).err();
    assert!(matches!(error, Some(DetectError::NoLockfile)));
}

#[test]
fn invalid_package_json_names_where_but_not_what() {
    for (text, line) in [
        ("{\n\"main\": 5}", 2),
        ("{\"scripts\":{\"start\":[\"secret-value\"]}}", 1),
        ("not json", 1),
        ("", 1),
    ] {
        let error = plan(&[("package.json", text), ("package-lock.json", "")]).err();
        match error {
            Some(error @ DetectError::Invalid { line: l, .. }) => {
                assert_eq!(l, line, "{text:?}");
                assert!(!error.to_string().contains("secret-value"));
            }
            other => panic!("{text:?}: {other:?}"),
        }
    }
}

#[test]
fn markers_that_are_symlinks_or_directories_are_refused_not_followed() {
    let outside = source(&[("secret", r#"{"main":"x.js"}"#)]);
    for marker in ["go.mod", "package.json", "index.html", "package-lock.json"] {
        // The lockfile is only looked for once package.json is read.
        let dir = if marker == "package-lock.json" {
            source(&[("package.json", r#"{"main":"a.js"}"#)])
        } else {
            source(&[])
        };
        symlink(outside.path().join("secret"), dir.path().join(marker)).unwrap();
        match detect(dir.path()) {
            Err(DetectError::NotRegular { file }) => assert_eq!(file, marker),
            other => panic!("{marker}: {other:?}"),
        }
    }
    let dir = source(&[]);
    fs::create_dir(dir.path().join("go.mod")).unwrap();
    assert!(matches!(
        detect(dir.path()),
        Err(DetectError::NotRegular { file: "go.mod" })
    ));
}

#[test]
fn symlinked_go_files_and_cmd_are_not_followed() {
    let outside = source(&[
        ("main.go", "package main\n"),
        ("cmd/x/main.go", "package main\n"),
    ]);
    let dir = source(&[("go.mod", "module m\n")]);
    symlink(outside.path().join("main.go"), dir.path().join("main.go")).unwrap();
    fs::create_dir(dir.path().join("sub.go")).unwrap();
    symlink(outside.path().join("cmd"), dir.path().join("cmd")).unwrap();
    assert!(matches!(
        detect(dir.path()),
        Err(DetectError::NoMainPackage)
    ));

    let dir = source(&[
        ("go.mod", "module m\n"),
        ("cmd/real/main.go", "package main\n"),
    ]);
    symlink(outside.path().join("cmd/x"), dir.path().join("cmd/linked")).unwrap();
    let plan = detect(dir.path()).unwrap();
    assert_eq!(
        plan.steps,
        vec![Step::GoBuild {
            package: Some(crate::fixed::<ReleasePath>("cmd/real"))
        }]
    );
}

#[test]
fn oversized_files_are_refused_with_their_limit() {
    let big = " ".repeat(usize::try_from(MAX_GO_MOD).unwrap_or(0) + 1);
    match plan(&[("go.mod", &big)]) {
        Err(error @ DetectError::TooLarge { file: "go.mod", .. }) => {
            assert!(error.to_string().contains("262144"));
        }
        other => panic!("{other:?}"),
    }
    let exact = " ".repeat(usize::try_from(MAX_GO_MOD).unwrap_or(0));
    assert!(plan(&[("go.mod", &exact), ("main.go", "package main")]).is_ok());
}

#[test]
fn unreadable_sources_are_read_errors() {
    let missing = Path::new("/nonexistent/rakitra-build-test");
    assert!(matches!(detect(missing), Err(DetectError::Unrecognized)));
    let error = entries(missing, "cmd").err();
    assert!(matches!(error, Some(DetectError::Read { file: "cmd", .. })));
    assert!(error.is_some_and(|e| std::error::Error::source(&e).is_some()));
    let file = source(&[("a", "")]);
    assert!(matches!(
        is_regular(&file.path().join("a"), "x"),
        Err(DetectError::Read { .. })
    ));
    assert!(matches!(
        read_regular(file.path(), "missing", 1),
        Err(DetectError::Read { .. })
    ));
}

#[test]
fn every_error_message_is_lowercase_and_names_no_content() {
    for error in [
        DetectError::NotRegular { file: "go.mod" },
        DetectError::NoLockfile,
        DetectError::NothingToStart,
        DetectError::BadArgument,
        DetectError::NoMainPackage,
        DetectError::Invalid {
            file: "go.mod",
            line: 3,
            column: 0,
        },
    ] {
        let message = error.to_string();
        assert!(message.chars().next().is_some_and(|c| !c.is_uppercase()));
        assert!(!message.ends_with('.'));
    }
}

#[test]
fn a_main_package_whose_name_a_command_line_would_read_is_refused() {
    for name in ["$HOME", "a%b", "with space", "ünï"] {
        let main = format!("cmd/{name}/main.go");
        let result = plan(&[("go.mod", "module m\n"), (main.as_str(), "package main\n")]);
        assert!(matches!(result, Err(DetectError::NoMainPackage)), "{name}");
    }
    let ok = plan(&[
        ("go.mod", "module m\n"),
        ("cmd/web-1.v2_x/main.go", "package main\n"),
    ]);
    assert!(ok.is_ok());
}

#[test]
fn a_go_file_that_cannot_be_read_is_a_read_error() {
    use std::os::unix::fs::PermissionsExt;
    let dir = source(&[("go.mod", "module m\n"), ("a.go", "package main\n")]);
    fs::set_permissions(dir.path().join("a.go"), fs::Permissions::from_mode(0o000)).unwrap();
    // Root reads it anyway; the tests never run as root.
    assert!(matches!(
        detect(dir.path()),
        Err(DetectError::Read {
            file: "a .go file",
            ..
        })
    ));
}

#[test]
fn the_fixed_limits_are_as_documented() {
    assert_eq!(MAX_PACKAGE_JSON, 1024 * 1024);
    assert_eq!(MAX_GO_MOD, 256 * 1024);
    assert_eq!(GO_HEADER, 8 * 1024);
    assert_eq!(MAX_DIR_ENTRIES, 4096);
}

#[test]
fn package_main_is_looked_for_in_the_first_8_kib_only() {
    let padding = "/".repeat(8 * 1024 - 1);
    let late = format!("{padding}\npackage main\n");
    let result = plan(&[("go.mod", "module m\n"), ("a.go", &late)]);
    assert!(matches!(result, Err(DetectError::NoMainPackage)));
    let short = "/".repeat(8 * 1024 - 14);
    let early = format!("{short}\npackage main");
    assert!(plan(&[("go.mod", "module m\n"), ("a.go", &early)]).is_ok());
}
