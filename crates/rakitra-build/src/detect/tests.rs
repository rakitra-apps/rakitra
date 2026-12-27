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
fn a_start_script_over_the_start_limits_goes_to_npm() {
    let node_start = |script: &str| {
        let package = format!(r#"{{"scripts":{{"start":"{script}"}}}}"#);
        let plan = plan(&[("package.json", &package), ("package-lock.json", "")]).unwrap();
        plan.start.expect("starts")
    };
    // 64 arguments, and 8 KiB with "node", are still run by node itself.
    let words = |n: usize| format!("node {}", vec!["a"; n].join(" "));
    assert_eq!(node_start(&words(64)).args.len(), 64);
    let filled = format!("node {} {}", "a".repeat(4096), "a".repeat(4092));
    assert_eq!(node_start(&filled).args.len(), 2);
    for script in [
        words(65),
        format!("node {} {}", "a".repeat(4096), "a".repeat(4093)),
    ] {
        let start = node_start(&script);
        assert!(program(&start).ends_with("/bin/npm"));
        assert_eq!(args(&start), ["start"]);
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
    for name in [
        "$HOME",
        "a%b",
        "with space",
        "ünï",
        "_server",
        ".tool",
        "-x",
        "...",
        "a..b",
    ] {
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

fn executable(dir: &TempDir, path: &str, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.path().join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, "\x7fELF").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
}

fn config_rule(result: Result<Plan, DetectError>) -> &'static str {
    match result {
        Err(DetectError::Config(rule)) => rule,
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_binary_is_copied_and_started_as_it_is() {
    let dir = source(&[
        (
            "rakitra.toml",
            "[app]\nbuild = \"binary\"\nstart = \"bin/server --mode prod\"\n",
        ),
        // A marker of another kind does not matter once the kind is set.
        ("go.mod", "module m\n"),
    ]);
    executable(&dir, "bin/server", 0o750);
    let plan = detect(dir.path()).unwrap();
    assert_eq!(plan.kind, ProjectKind::Binary);
    assert_eq!(plan.toolchain, None);
    assert_eq!(plan.steps, []);
    let start = plan.start.unwrap();
    assert_eq!(program(&start), "release:bin/server");
    assert_eq!(args(&start), ["--mode", "prod"]);
    // Any execute bit will do.
    executable(&dir, "bin/server", 0o001);
    assert!(detect(dir.path()).is_ok());
}

#[test]
fn a_binary_needs_start_and_an_executable_regular_file() {
    let toml = |start: &str| format!("[app]\nbuild = \"binary\"\n{start}");
    assert_eq!(
        config_rule(plan(&[("rakitra.toml", &toml(""))])),
        "build = \"binary\" needs start"
    );
    let not_there = "the start program is not an executable regular file in the source";
    assert_eq!(
        config_rule(plan(&[("rakitra.toml", &toml("start = \"app\""))])),
        not_there
    );
    // Not executable.
    let dir = source(&[("rakitra.toml", &toml("start = \"app\""))]);
    executable(&dir, "app", 0o644);
    assert_eq!(config_rule(detect(dir.path())), not_there);
    // A directory.
    let dir = source(&[("rakitra.toml", &toml("start = \"app\"")), ("app/x", "")]);
    assert_eq!(config_rule(detect(dir.path())), not_there);
    // A symlink to an executable, and an executable behind a symlinked
    // directory, are not followed.
    let dir = source(&[("rakitra.toml", &toml("start = [\"link\"]"))]);
    executable(&dir, "real/app", 0o755);
    symlink("real/app", dir.path().join("link")).unwrap();
    assert_eq!(config_rule(detect(dir.path())), not_there);
    let dir = source(&[("rakitra.toml", &toml("start = [\"bin/app\"]"))]);
    executable(&dir, "real/app", 0o755);
    symlink("real", dir.path().join("bin")).unwrap();
    assert_eq!(config_rule(detect(dir.path())), not_there);
    // A path through a file.
    let dir = source(&[
        ("rakitra.toml", &toml("start = \"file/app\"")),
        ("file", ""),
    ]);
    assert_eq!(config_rule(detect(dir.path())), not_there);
    // node and npm belong to Node projects.
    assert_eq!(
        config_rule(plan(&[("rakitra.toml", &toml("start = \"node app.js\""))])),
        "node and npm in start name the Node toolchain, only for a Node project; a program of that name goes in a directory, such as bin/node"
    );
}

#[test]
fn a_binary_behind_an_unreadable_directory_is_a_read_error() {
    use std::os::unix::fs::PermissionsExt;
    let dir = source(&[(
        "rakitra.toml",
        "[app]\nbuild = \"binary\"\nstart = \"bin/app\"\n",
    )]);
    executable(&dir, "bin/app", 0o755);
    let bin = dir.path().join("bin");
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o000)).unwrap();
    // Root reads it anyway; the tests never run as root.
    let result = detect(dir.path());
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(matches!(
        result,
        Err(DetectError::Read {
            file: "the start program",
            ..
        })
    ));
}

#[test]
fn start_programs_outside_the_release_and_bad_arguments_are_refused() {
    let rule = |start: &str| {
        let toml = format!("[app]\nbuild = \"binary\"\nstart = {start}\n");
        config_rule(plan(&[("rakitra.toml", &toml)]))
    };
    let outside =
        "the start program must be a path inside the release, without a leading /, . or ..";
    for start in [
        "\"/bin/sh -c x\"",
        "\"../app\"",
        "\"./app\"",
        "\"a//b\"",
        "[\"\"]",
    ] {
        assert_eq!(rule(start), outside, "{start}");
    }
    assert_eq!(
        rule("[\"app\", \"a\\nb\"]"),
        "an argument of start is empty, too long or has a control character"
    );
    assert_eq!(rule("[\"app\", \"\"]"), rule("[\"app\", \"a\\u0000\"]"));
    assert_eq!(
        rule("\"app 'x'\""),
        "a start line may not have quotes or a backslash; write start as an array"
    );
    assert_eq!(rule("[]"), "start has a program and at most 64 arguments");
    let long = format!(
        "[\"app\", \"{}\", \"{}\"]",
        "a".repeat(4096),
        "a".repeat(4096)
    );
    assert_eq!(rule(&long), "start may be at most 8 KiB in all");
}

#[test]
fn rakitra_toml_sets_the_node_version_build_and_start() {
    let package = r#"{"scripts":{"build":"vite build","start":"node server.js"}}"#;
    let node = |toml: &str| {
        plan(&[
            ("rakitra.toml", toml),
            ("package.json", package),
            ("package-lock.json", "{}"),
        ])
    };
    // Alternatives with something on each side are read as npm reads them.
    let plan = node("[node]\nversion = \"22 || 24\"\n").unwrap();
    assert_eq!(plan.toolchain.unwrap().version().to_string(), "24.24.0");
    let plan = node("[node]\nversion = \"^22\"\nrun_build = false\n").unwrap();
    assert_eq!(plan.kind, ProjectKind::Node);
    assert_eq!(plan.toolchain.unwrap().version().to_string(), "22.24.0");
    assert_eq!(plan.steps, [Step::NpmCi]);
    assert_eq!(args(plan.start.as_ref().unwrap()), ["server.js"]);

    let plan = node("[app]\nbuild = \"node\"\nstart = \"node dist/main.js --x\"\n").unwrap();
    assert_eq!(plan.steps, [Step::NpmCi, Step::NpmRunBuild]);
    let start = plan.start.unwrap();
    assert_eq!(program(&start), "toolchain:node@26.15.0/bin/node");
    assert_eq!(args(&start), ["dist/main.js", "--x"]);

    let start = node("app.start = \"npm run serve\"")
        .unwrap()
        .start
        .unwrap();
    assert_eq!(program(&start), "toolchain:node@26.15.0/bin/npm");
    assert_eq!(args(&start), ["run", "serve"]);

    let start = node("app.start = [\"bin/app\"]").unwrap().start.unwrap();
    assert_eq!(program(&start), "release:bin/app");
    assert_eq!(start.args, []);
}

#[test]
fn run_build_true_runs_npm_run_build_without_a_build_script() {
    let plan = plan(&[
        ("rakitra.toml", "[node]\nrun_build = true\n"),
        ("package.json", r#"{"main":"index.js"}"#),
        ("package-lock.json", "{}"),
    ])
    .unwrap();
    assert_eq!(plan.steps, [Step::NpmCi, Step::NpmRunBuild]);
}

#[test]
fn a_start_in_rakitra_toml_is_enough_for_node() {
    // No start script, no main and no server.js.
    let plan = plan(&[
        ("rakitra.toml", "app.start = \"node app.mjs\""),
        ("package.json", "{}"),
        ("package-lock.json", "{}"),
    ])
    .unwrap();
    assert_eq!(args(plan.start.as_ref().unwrap()), ["app.mjs"]);
}

#[test]
fn a_node_version_that_is_not_pinned_is_refused_naming_the_pinned() {
    for version in [
        "^18",
        "latest",
        ">=27",
        "",
        " ",
        "22 ||",
        "|| 22",
        "22 || || 24",
    ] {
        let toml = format!("[node]\nversion = \"{version}\"\n");
        let result = plan(&[
            ("rakitra.toml", &toml),
            ("package.json", "{}"),
            ("package-lock.json", "{}"),
            ("server.js", ""),
        ]);
        match result {
            Err(error @ DetectError::NodeVersion { .. }) => assert_eq!(
                error.to_string(),
                "rakitra.toml asks for a Node version Rakitra does not have; \
                 it has 22.24.0, 24.24.0, 26.15.0"
            ),
            other => panic!("{version}: {other:?}"),
        }
    }
}

#[test]
fn rakitra_toml_sets_the_go_package_and_start() {
    let go = |toml: &str| {
        plan(&[
            ("rakitra.toml", toml),
            ("go.mod", "module m\n"),
            ("cmd/a/main.go", "package main\n"),
            ("cmd/b/main.go", "package main\n"),
        ])
    };
    let plan = go("[go]\npackage = \"cmd/b\"\n").unwrap();
    assert_eq!(plan.kind, ProjectKind::Go);
    let package = Some(crate::fixed::<ReleasePath>("cmd/b"));
    assert_eq!(plan.steps, [Step::GoBuild { package }]);
    assert_eq!(
        program(plan.start.as_ref().unwrap()),
        "release:.rakitra/app"
    );

    let plan = go("[app]\nbuild = \"go\"\nstart = \".rakitra/app serve\"\n[go]\npackage = \".\"\n")
        .unwrap();
    assert_eq!(plan.steps, [Step::GoBuild { package: None }]);
    assert_eq!(args(plan.start.as_ref().unwrap()), ["serve"]);

    assert_eq!(
        config_rule(go("app.start = \"node x.js\"\n[go]\npackage = \"cmd/a\"")),
        "node and npm in start name the Node toolchain, only for a Node project; a program of that name goes in a directory, such as bin/node"
    );
}

#[test]
fn a_go_package_a_command_line_would_read_is_refused() {
    let long = format!("[go]\npackage = \"{}\"\n", "a".repeat(129));
    let exact = format!("[go]\npackage = \"{}\"\n", "a".repeat(128));
    for (toml, ok) in [
        ("[go]\npackage = \"cmd/$HOME\"", false),
        ("[go]\npackage = \"cmd/../x\"", false),
        ("[go]\npackage = \"./cmd\"", false),
        ("[go]\npackage = \"/cmd\"", false),
        ("[go]\npackage = \"cmd/\"", false),
        ("[go]\npackage = \"\"", false),
        ("[go]\npackage = \"with space\"", false),
        ("[go]\npackage = \"...\"", false),
        ("[go]\npackage = \"./...\"", false),
        ("[go]\npackage = \"cmd/...\"", false),
        ("[go]\npackage = \"cmd/.hidden\"", false),
        ("[go]\npackage = \"cmd/-flag\"", false),
        ("[go]\npackage = \"cmd/_x\"", false),
        ("[go]\npackage = \"cmd/api...\"", false),
        ("[go]\npackage = \"a...\"", false),
        ("[go]\npackage = \"a..b\"", false),
        (long.as_str(), false),
        (exact.as_str(), true),
        ("[go]\npackage = \"cmd/web-1.v2_x\"", true),
    ] {
        let result = plan(&[("rakitra.toml", toml), ("go.mod", "module m\n")]);
        if ok {
            assert!(result.is_ok(), "{toml}");
        } else {
            assert_eq!(
                config_rule(result),
                "[go] package must be names of letters, digits and ._- separated by /, \
                 each starting with a letter or digit and without ..",
                "{toml}"
            );
        }
    }
}

#[test]
fn a_kind_set_in_rakitra_toml_needs_its_marker_file() {
    assert_eq!(
        config_rule(plan(&[
            ("rakitra.toml", "app.build = \"node\""),
            ("go.mod", "")
        ])),
        "build = \"node\" needs package.json at the top of the source"
    );
    assert_eq!(
        config_rule(plan(&[
            ("rakitra.toml", "app.build = \"go\""),
            ("package.json", "{}")
        ])),
        "build = \"go\" needs go.mod at the top of the source"
    );
    // A Node project still needs its lockfile.
    assert!(matches!(
        plan(&[
            ("rakitra.toml", "app.build = \"node\""),
            ("package.json", "{}")
        ]),
        Err(DetectError::NoLockfile)
    ));
}

#[test]
fn tables_for_another_kind_are_refused() {
    let go = [("go.mod", "module m\n"), ("main.go", "package main\n")];
    let with = |toml: &'static str, files: &[(&'static str, &'static str)]| {
        let mut all = vec![("rakitra.toml", toml)];
        all.extend_from_slice(files);
        plan(&all)
    };
    assert_eq!(
        config_rule(with("[node]\nversion = \"22\"", &go)),
        "[node] is only for a Node project"
    );
    assert_eq!(
        config_rule(with(
            "[go]\npackage = \"x\"",
            &[("package.json", "{}"), ("package-lock.json", "{}")]
        )),
        "[go] is only for a Go project"
    );
    assert_eq!(
        config_rule(with("[app]\nbuild = \"static\"\n[go]\n", &go)),
        "[go] is only for a Go project"
    );
}

#[test]
fn a_static_site_from_rakitra_toml_runs_no_process() {
    let plan = plan(&[("rakitra.toml", "app.build = \"static\"")]).unwrap();
    assert_eq!(plan.kind, ProjectKind::Static);
    assert_eq!(plan.start, None);
    let rule = "start is not allowed for a static site, which runs no process";
    assert_eq!(
        config_rule(plan_static("[app]\nbuild = \"static\"\nstart = \"app\"\n")),
        rule
    );
    // Detected as static, with a start.
    assert_eq!(config_rule(plan_static("app.start = \"app\"")), rule);
}

fn plan_static(toml: &str) -> Result<Plan, DetectError> {
    plan(&[("rakitra.toml", toml), ("index.html", "")])
}

#[test]
fn an_empty_rakitra_toml_detects_as_before() {
    let plan = plan(&[("rakitra.toml", ""), ("index.html", "")]).unwrap();
    assert_eq!(plan.kind, ProjectKind::Static);
    assert!(matches!(
        detect(source(&[("rakitra.toml", "")]).path()),
        Err(DetectError::Unrecognized)
    ));
}

#[test]
fn a_broken_rakitra_toml_names_its_place_not_its_content() {
    match plan(&[("rakitra.toml", "[app]\nbuild = \"go\"\nport = 3000\n")]) {
        Err(error @ DetectError::Invalid { .. }) => {
            assert_eq!(
                error.to_string(),
                "rakitra.toml is not valid (line 3, column 1)"
            );
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn rakitra_toml_is_read_as_a_regular_file_with_a_limit() {
    let dir = source(&[("real.toml", "app.build = \"static\"")]);
    symlink("real.toml", dir.path().join("rakitra.toml")).unwrap();
    assert!(matches!(
        detect(dir.path()),
        Err(DetectError::NotRegular {
            file: "rakitra.toml"
        })
    ));
    let limit = usize::try_from(MAX_CONFIG).unwrap_or(0);
    let exact = format!("{}app.build = \"static\"", " ".repeat(limit - 20));
    assert_eq!(exact.len(), limit);
    assert!(plan(&[("rakitra.toml", &exact)]).is_ok());
    assert!(matches!(
        plan(&[("rakitra.toml", &format!(" {exact}"))]),
        Err(DetectError::TooLarge {
            file: "rakitra.toml",
            limit: 65_536
        })
    ));
}

#[test]
fn the_new_error_messages_are_lowercase_and_name_no_content() {
    let message = DetectError::Config("[go] is only for a Go project").to_string();
    assert_eq!(message, "rakitra.toml: [go] is only for a Go project");
    assert!(
        DetectError::Unrecognized
            .to_string()
            .contains("rakitra.toml")
    );
}

fn static_plan(toml: &str, files: &[(&str, &str)]) -> Result<Plan, DetectError> {
    let mut all = vec![("rakitra.toml", toml)];
    all.extend_from_slice(files);
    plan(&all)
}

#[test]
fn a_static_site_serves_the_source_unless_dir_says_otherwise() {
    let root = plan(&[("index.html", "")]).unwrap();
    assert_eq!(root.dir, None);

    let nested = static_plan(
        "[static]\ndir = \"public/site\"\n",
        &[("public/site/index.html", "")],
    )
    .unwrap();
    assert_eq!(nested.kind, ProjectKind::Static);
    assert_eq!(
        nested.dir.as_ref().map(ReleasePath::as_str),
        Some("public/site")
    );

    // An empty table is the source itself.
    let table = static_plan("[static]\n", &[("index.html", "")]).unwrap();
    assert_eq!((table.kind, table.dir), (ProjectKind::Static, None));
}

#[test]
fn static_picks_the_site_over_the_other_markers_when_its_index_is_there() {
    let plan = static_plan(
        "[static]\ndir = \"dist\"\n",
        &[("dist/index.html", ""), ("package.json", "{}")],
    )
    .unwrap();
    assert_eq!(plan.kind, ProjectKind::Static);
}

#[test]
fn a_static_dir_without_an_index_is_refused_naming_the_path() {
    let missing = static_plan("[app]\nbuild = \"static\"\n[static]\ndir = \"dist\"\n", &[]);
    assert!(
        matches!(missing, Err(DetectError::StaticDir { ref dir }) if dir == "dist"),
        "{missing:?}"
    );
    let message = missing.unwrap_err().to_string();
    assert!(message.contains("[static] dir dist"), "{message}");

    // A file, a symlinked folder, a symlinked index, and an index that is
    // a folder are not a site either.
    let file = static_plan(
        "[app]\nbuild = \"static\"\n[static]\ndir = \"dist\"\n",
        &[("dist", "x")],
    );
    assert!(
        matches!(file, Err(DetectError::StaticDir { .. })),
        "{file:?}"
    );

    let tree = source(&[
        (
            "rakitra.toml",
            "[app]\nbuild = \"static\"\n[static]\ndir = \"dist\"\n",
        ),
        ("real/index.html", ""),
    ]);
    std::os::unix::fs::symlink("real", tree.path().join("dist")).unwrap();
    assert!(matches!(
        detect(tree.path()),
        Err(DetectError::StaticDir { .. })
    ));

    let tree = source(&[
        (
            "rakitra.toml",
            "[app]\nbuild = \"static\"\n[static]\ndir = \"dist\"\n",
        ),
        ("dist/other.html", ""),
    ]);
    std::os::unix::fs::symlink("other.html", tree.path().join("dist/index.html")).unwrap();
    assert!(matches!(
        detect(tree.path()),
        Err(DetectError::StaticDir { .. })
    ));

    let tree = source(&[(
        "rakitra.toml",
        "[app]\nbuild = \"static\"\n[static]\ndir = \"dist\"\n",
    )]);
    fs::create_dir_all(tree.path().join("dist/index.html")).unwrap();
    assert!(matches!(
        detect(tree.path()),
        Err(DetectError::StaticDir { .. })
    ));
}

#[test]
fn a_static_dir_must_be_a_path_inside_the_source() {
    let rule = "[static] dir must be a path inside the source, without a leading /, . or ..";
    for dir in ["/etc", "..", "../x", "a/../b", "", "a//b"] {
        let toml = format!("[static]\ndir = \"{dir}\"\n");
        assert_eq!(
            config_rule(static_plan(&toml, &[("index.html", "")])),
            rule,
            "{dir:?}"
        );
    }
}

#[test]
fn static_is_only_for_a_static_site() {
    let rule = "[static] is only for a static site";
    let go = [("go.mod", "module m\n"), ("main.go", "package main\n")];
    assert_eq!(config_rule(static_plan("[static]\n", &go)), rule);
    assert_eq!(
        config_rule(static_plan("[app]\nbuild = \"go\"\n[static]\n", &go)),
        rule
    );
}

#[test]
fn static_refuses_unknown_keys() {
    let result = static_plan("[static]\nroot = \"x\"\n", &[("index.html", "")]);
    assert!(
        matches!(result, Err(DetectError::Invalid { .. })),
        "{result:?}"
    );
}

#[test]
fn a_static_dir_the_system_cannot_look_at_is_a_read_error_not_a_missing_site() {
    use std::os::unix::fs::PermissionsExt as _;

    let tree = source(&[
        (
            "rakitra.toml",
            "[app]\nbuild = \"static\"\n[static]\ndir = \"locked/site\"\n",
        ),
        ("locked/site/index.html", ""),
    ]);
    let locked = tree.path().join("locked");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();

    let refused = detect(tree.path());

    fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(
        matches!(refused, Err(DetectError::Read { .. })),
        "{refused:?}"
    );
}

#[test]
fn a_health_check_path_goes_into_the_plan_of_a_program() {
    for (toml, expected) in [
        ("", None),
        ("[healthcheck]\n", None),
        ("[healthcheck]\npath = \"/health\"\n", Some("/health")),
    ] {
        let toml = format!("[app]\nbuild = \"binary\"\nstart = \"app\"\n{toml}");
        let source = tempfile::tempdir().unwrap();
        fs::write(source.path().join("rakitra.toml"), toml).unwrap();
        fs::write(source.path().join("app"), "x").unwrap();
        fs::set_permissions(
            source.path().join("app"),
            std::os::unix::fs::PermissionsExt::from_mode(0o755),
        )
        .unwrap();
        let plan = detect(source.path()).unwrap();
        assert_eq!(plan.health.as_ref().map(HealthPath::as_str), expected);
    }
}

#[test]
fn a_bad_health_check_path_and_a_static_health_check_are_refused() {
    for (toml, said) in [
        ("[healthcheck]\npath = \"health\"\n", "starts with /"),
        ("[healthcheck]\npath = \"/a b\"\n", "starts with /"),
        ("[healthcheck]\n", "only for a project that runs a process"),
        (
            "[healthcheck]\npath = \"/health\"\n",
            "only for a project that runs a process",
        ),
    ] {
        let error = static_plan(toml, &[("index.html", "x")]).unwrap_err();
        assert!(error.to_string().contains(said), "{toml:?}: {error}");
    }
}

#[test]
fn a_container_app_builds_its_dockerfile_or_the_one_it_names() {
    let plain = source(&[("Dockerfile", "FROM docker.io/library/alpine\n")]);
    let named = source(&[
        (
            "rakitra.toml",
            "[container]\ndockerfile = \"deploy/web.Dockerfile\"\n",
        ),
        ("deploy/web.Dockerfile", "FROM docker.io/library/alpine\n"),
    ]);

    assert_eq!(dockerfile(plain.path()).unwrap().as_str(), "Dockerfile");
    assert_eq!(
        dockerfile(named.path()).unwrap().as_str(),
        "deploy/web.Dockerfile"
    );
}

#[test]
fn a_dockerfile_that_is_not_a_file_of_the_source_is_refused() {
    let absent = source(&[("index.html", "")]);
    let folder = source(&[("Dockerfile/keep", "")]);
    let linked = source(&[("real", "FROM x\n")]);
    std::os::unix::fs::symlink("real", linked.path().join("Dockerfile")).unwrap();
    let through = source(&[
        (
            "rakitra.toml",
            "[container]\ndockerfile = \"out/Dockerfile\"\n",
        ),
        ("real/Dockerfile", "FROM x\n"),
    ]);
    std::os::unix::fs::symlink("real", through.path().join("out")).unwrap();

    for dir in [absent, folder, linked, through] {
        let refused = dockerfile(dir.path());
        assert!(
            matches!(refused, Err(DetectError::NoDockerfile { .. })),
            "{refused:?}"
        );
    }
}

#[test]
fn a_container_app_takes_only_the_container_table() {
    for config in [
        "[app]\nbuild = \"go\"\n",
        "[app]\nstart = \"server\"\n",
        "[node]\n",
        "[go]\n",
        "[static]\n",
        "[healthcheck]\npath = \"/\"\n",
        "[container]\ndockerfile = \"../Dockerfile\"\n",
        "[container]\ndockerfile = \"/etc/Dockerfile\"\n",
    ] {
        let dir = source(&[("rakitra.toml", config), ("Dockerfile", "FROM x\n")]);
        let refused = dockerfile(dir.path());
        assert!(
            matches!(refused, Err(DetectError::Config(_))),
            "{config}: {refused:?}"
        );
    }
}

#[test]
fn a_native_app_takes_no_container_table() {
    let dir = source(&[("rakitra.toml", "[container]\n"), ("index.html", "")]);
    assert!(matches!(detect(dir.path()), Err(DetectError::Config(_))));
}
