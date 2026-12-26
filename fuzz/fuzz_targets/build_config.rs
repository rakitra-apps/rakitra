//! Detects a source whose `rakitra.toml` is arbitrary bytes, next to the
//! marker files of every kind and an executable `bin/app` (ADR 0013).
//! Whatever the input, detection never panics, and a plan it makes keeps
//! the schema's rules: a static site runs nothing, a binary needs no build
//! and starts an executable regular file of the source, and no start has
//! more than 64 arguments or 8 KiB.

#![no_main]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::OnceLock;

use libfuzzer_sys::fuzz_target;
use rakitra_build::{Program, ProjectKind, detect};

/// The source, made once; only `rakitra.toml` changes between runs. It is
/// named for the process, so parallel jobs do not share one, and a stale
/// one from an earlier run of the same id is removed first; libFuzzer exits
/// without dropping statics, so a `TempDir` here would not clean up either.
fn source() -> &'static Path {
    static SOURCE: OnceLock<std::path::PathBuf> = OnceLock::new();
    SOURCE.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("rakitra-fuzz-config-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        for (name, text) in [
            ("go.mod", "module m\n\ngo 1.22\n"),
            ("main.go", "package main\n"),
            ("cmd/api/main.go", "package main\n"),
            ("package.json", r#"{"scripts":{"build":"x","start":"node server.js"}}"#),
            ("package-lock.json", "{}"),
            ("index.html", ""),
            ("bin/app", "\x7fELF"),
            ("bin/data", ""),
        ] {
            let path = dir.join(name);
            fs::create_dir_all(path.parent().expect("a parent")).expect("the source can be made");
            fs::write(&path, text).expect("the source can be written");
        }
        fs::set_permissions(dir.join("bin/app"), fs::Permissions::from_mode(0o755))
            .expect("bin/app can be made executable");
        dir
    })
}

fuzz_target!(|data: &[u8]| {
    let source = source();
    fs::write(source.join("rakitra.toml"), data).expect("rakitra.toml can be written");
    let Ok(plan) = detect(source) else {
        return;
    };
    if let Some(start) = &plan.start {
        assert!(start.args.len() <= 64, "a start with more than 64 arguments");
        // The program is a path in the release, or a toolchain's node or
        // npm as written; with the arguments it is at most 8 KiB.
        let program = match &start.program {
            Program::Release(path) => path.as_str().len(),
            Program::Toolchain(path) if path.as_str().ends_with("/bin/npm") => "npm".len(),
            _ => "node".len(),
        };
        let bytes = program + start.args.iter().map(|arg| arg.as_str().len()).sum::<usize>();
        assert!(bytes <= 8 * 1024, "a start of more than 8 KiB");
    }
    match plan.kind {
        ProjectKind::Static => assert!(plan.start.is_none(), "a static site starts a process"),
        ProjectKind::Binary => {
            assert!(plan.steps.is_empty() && plan.toolchain.is_none(), "a binary is built");
            let Some(Program::Release(program)) = plan.start.as_ref().map(|s| &s.program) else {
                panic!("a binary starts no program of its own");
            };
            let meta = fs::symlink_metadata(source.join(program.as_str())).expect("the program is there");
            assert!(meta.is_file() && meta.permissions().mode() & 0o111 != 0, "not executable");
        }
        _ => assert!(plan.toolchain.is_some() && !plan.steps.is_empty(), "a build with nothing to run"),
    }
});
