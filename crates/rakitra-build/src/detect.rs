//! What kind of project a source is, and how to build and start it
//! (ADR 0012).
//!
//! The source is untrusted: it comes from an upload or a Git repository.
//! Only regular files at the top of it are read, never through a symlink,
//! and each with a size limit. Nothing here runs anything; the plan names
//! typed steps, and `rakitra-helper` turns each into a fixed command.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use rakitra_core::{CommandArg, ReleasePath};
use serde::Deserialize;

use crate::toolchain::{Toolchain, Version};

/// The largest `package.json` read.
const MAX_PACKAGE_JSON: u64 = 1024 * 1024;

/// The largest `go.mod` read.
const MAX_GO_MOD: u64 = 256 * 1024;

/// How much of each top-level `.go` file is searched for `package main`.
const GO_HEADER: u64 = 8 * 1024;

/// The most directory entries looked at in one directory.
const MAX_DIR_ENTRIES: usize = 4096;

/// Where a Go build puts the program, inside the release.
pub const GO_OUTPUT: &str = ".rakitra/app";

/// The kind of project.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ProjectKind {
    /// Files served as they are, with no process (by the proxy, M5).
    Static,
    /// A Node.js app built with npm.
    Node,
    /// A Go module.
    Go,
}

/// One step of a build, which `rakitra-helper` runs as a fixed command.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Step {
    /// `npm ci`.
    NpmCi,
    /// `npm run build`.
    NpmRunBuild,
    /// `go build -o .rakitra/app ./<package>`, the module's root when the
    /// package is `None`.
    GoBuild {
        /// The main package, such as `cmd/server`.
        package: Option<ReleasePath>,
    },
}

/// Where the program an app starts lives.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Program {
    /// A file inside the release.
    Release(ReleasePath),
    /// A file inside the toolchains directory.
    Toolchain(ReleasePath),
}

/// What a built release runs, without a shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Start {
    /// The program.
    pub program: Program,
    /// Its arguments.
    pub args: Vec<CommandArg>,
}

/// How to build a source and start what it builds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// What it is.
    pub kind: ProjectKind,
    /// The toolchain its steps and its start need, if any.
    pub toolchain: Option<Toolchain>,
    /// The build steps, in order.
    pub steps: Vec<Step>,
    /// How to start it, or `None` for a static site.
    pub start: Option<Start>,
}

/// Why no plan could be made for a source. The messages are shown to the
/// app's owner; they name files, never their contents.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum DetectError {
    /// None of the files that mark a project is at the top of the source.
    #[error("no go.mod, package.json or index.html at the top of the source")]
    Unrecognized,
    /// Reading the source failed.
    #[error("reading {file} failed")]
    Read {
        /// The file or directory.
        file: &'static str,
        /// What went wrong.
        #[source]
        source: io::Error,
    },
    /// A file that marks a project is not a regular file, such as a symlink.
    #[error("{file} must be a regular file, not a symlink or anything else")]
    NotRegular {
        /// The file.
        file: &'static str,
    },
    /// A file is larger than it may be.
    #[error("{file} is larger than {limit} bytes")]
    TooLarge {
        /// The file.
        file: &'static str,
        /// The limit.
        limit: u64,
    },
    /// A file is not what its format says.
    #[error("{file} is not valid (line {line}, column {column})")]
    Invalid {
        /// The file.
        file: &'static str,
        /// Where, counted from 1, or 0 when not known.
        line: usize,
        /// Where, counted from 1, or 0 when not known.
        column: usize,
    },
    /// A Node project without `package-lock.json`, which `npm ci` needs.
    #[error("package-lock.json is missing: the build runs npm ci, which needs it")]
    NoLockfile,
    /// A Node project with no start script, no `main` and no `server.js`.
    #[error(
        "nothing to start: package.json has no start script or main, and there is no server.js"
    )]
    NothingToStart,
    /// A value from `package.json` cannot be a command argument.
    #[error("package.json names a file to start that cannot be an argument")]
    BadArgument,
    /// A Go module without a main package at its root or a single one under
    /// `cmd/`.
    #[error("no main package: none at the top of the module, and not exactly one under cmd/")]
    NoMainPackage,
    /// `go.mod` asks for a newer Go than any pinned one.
    #[error("go.mod asks for Go {wanted}, and the newest Rakitra has is {newest}")]
    GoTooNew {
        /// What `go.mod` asks for.
        wanted: Version,
        /// The newest pinned Go.
        newest: Version,
    },
}

/// Makes the plan for the source in `source`.
///
/// # Errors
///
/// [`DetectError`]: an unknown kind of project, a file that cannot be read
/// or is not valid, or a project that cannot be built or started.
pub fn detect(source: &Path) -> Result<Plan, DetectError> {
    if let Some(go_mod) = read_marker(source, "go.mod", MAX_GO_MOD)? {
        return go(source, &go_mod);
    }
    if let Some(package) = read_marker(source, "package.json", MAX_PACKAGE_JSON)? {
        return node(source, &package);
    }
    if is_regular(source, "index.html")? {
        return Ok(Plan {
            kind: ProjectKind::Static,
            toolchain: None,
            steps: Vec::new(),
            start: None,
        });
    }
    Err(DetectError::Unrecognized)
}

/// Whether `name` in `dir` is a regular file; `false` when it is missing.
///
/// # Errors
///
/// [`DetectError::NotRegular`] when it is something else, such as a
/// symlink, and [`DetectError::Read`] when looking failed.
fn is_regular(dir: &Path, name: &'static str) -> Result<bool, DetectError> {
    match fs::symlink_metadata(dir.join(name)) {
        Ok(meta) if meta.file_type().is_file() => Ok(true),
        Ok(_) => Err(DetectError::NotRegular { file: name }),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(DetectError::Read { file: name, source }),
    }
}

/// Reads at most `limit` bytes of the regular file `name` in `dir`, without
/// following a symlink.
fn read_regular(dir: &Path, name: &'static str, limit: u64) -> Result<Vec<u8>, DetectError> {
    let read = |source| DetectError::Read { file: name, source };
    let file = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(dir.join(name))
        .map_err(read)?;
    if !file.metadata().map_err(read)?.file_type().is_file() {
        return Err(DetectError::NotRegular { file: name });
    }
    let mut bytes = Vec::new();
    file.take(limit.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(read)?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > limit {
        return Err(DetectError::TooLarge { file: name, limit });
    }
    Ok(bytes)
}

/// The marker file `name`, if the source has one.
fn read_marker(dir: &Path, name: &'static str, limit: u64) -> Result<Option<Vec<u8>>, DetectError> {
    if !is_regular(dir, name)? {
        return Ok(None);
    }
    read_regular(dir, name, limit).map(Some)
}

/// The Go plan.
fn go(source: &Path, go_mod: &[u8]) -> Result<Plan, DetectError> {
    let toolchain = Toolchain::go();
    if let Some(wanted) = go_directive(go_mod)?
        && wanted > toolchain.version()
    {
        return Err(DetectError::GoTooNew {
            wanted,
            newest: toolchain.version(),
        });
    }
    let package = main_package(source)?;
    Ok(Plan {
        kind: ProjectKind::Go,
        toolchain: Some(toolchain),
        steps: vec![Step::GoBuild { package }],
        start: Some(Start {
            program: Program::Release(crate::fixed(GO_OUTPUT)),
            args: Vec::new(),
        }),
    })
}

/// The version in `go.mod`'s `go` line, if it has one: `go 1.22`,
/// `go 1.22.3` or `go 1.23rc1` (a pre-release counts as its release).
fn go_directive(go_mod: &[u8]) -> Result<Option<Version>, DetectError> {
    let invalid = |line| DetectError::Invalid {
        file: "go.mod",
        line,
        column: 0,
    };
    let text = std::str::from_utf8(go_mod).map_err(|_| invalid(0))?;
    for (index, line) in text.lines().enumerate() {
        let line_number = index.saturating_add(1);
        let line = line.split("//").next().unwrap_or_default().trim();
        let Some(version) = line
            .strip_prefix("go")
            .filter(|rest| rest.starts_with([' ', '\t']))
        else {
            continue;
        };
        let version = version.trim();
        let release = version
            .find(|c: char| !(c.is_ascii_digit() || c == '.'))
            .map_or(version, |end| version.get(..end).unwrap_or_default());
        let mut parts = release.split('.').map(str::parse::<u32>);
        let (Some(Ok(major)), Some(Ok(minor))) = (parts.next(), parts.next()) else {
            return Err(invalid(line_number));
        };
        let patch = match parts.next() {
            None => 0,
            Some(Ok(patch)) => patch,
            Some(Err(_)) => return Err(invalid(line_number)),
        };
        if parts.next().is_some() {
            return Err(invalid(line_number));
        }
        return Ok(Some(Version::new(major, minor, patch)));
    }
    Ok(None)
}

/// The main package: the module's root when a top-level `.go` file says
/// `package main`, otherwise the only directory under `cmd/`.
fn main_package(source: &Path) -> Result<Option<ReleasePath>, DetectError> {
    for (name, _) in entries(source, ".")? {
        let Some(name) = name.strip_suffix(".go").filter(|n| !n.ends_with("_test")) else {
            continue;
        };
        if is_main(source, &format!("{name}.go"))? {
            return Ok(None);
        }
    }
    let cmd = source.join("cmd");
    match fs::symlink_metadata(&cmd) {
        Ok(meta) if meta.file_type().is_dir() => {}
        Ok(_) => return Err(DetectError::NoMainPackage),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(DetectError::NoMainPackage);
        }
        Err(source) => {
            return Err(DetectError::Read {
                file: "cmd",
                source,
            });
        }
    }
    let dirs: Vec<String> = entries(&cmd, "cmd")?
        .into_iter()
        .filter_map(|(name, kind)| kind.is_dir().then_some(name))
        .collect();
    match dirs.as_slice() {
        // The name goes into a command line: plain names only, so that no
        // `$` or `%` is ever read as a variable or a specifier there.
        [only] if !plain_name(only) => Err(DetectError::NoMainPackage),
        [only] => format!("cmd/{only}")
            .parse()
            .map(Some)
            .map_err(|_| DetectError::NoMainPackage),
        _ => Err(DetectError::NoMainPackage),
    }
}

/// The entries in `dir` whose names are valid UTF-8, with their types
/// (a symlink is a symlink, not what it points at), at most
/// [`MAX_DIR_ENTRIES`].
fn entries(dir: &Path, what: &'static str) -> Result<Vec<(String, fs::FileType)>, DetectError> {
    let read = |source| DetectError::Read { file: what, source };
    let mut found = Vec::new();
    for entry in fs::read_dir(dir).map_err(read)?.take(MAX_DIR_ENTRIES) {
        let entry = entry.map_err(read)?;
        let kind = entry.file_type().map_err(read)?;
        if let Ok(name) = entry.file_name().into_string() {
            found.push((name, kind));
        }
    }
    found.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    Ok(found)
}

/// Whether `name` has only letters, digits and `._-`.
fn plain_name(name: &str) -> bool {
    name.bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

/// Whether the top-level Go file `name` is in package `main`. A file that
/// is not regular is skipped, not followed.
fn is_main(source: &Path, name: &str) -> Result<bool, DetectError> {
    let read = |source| DetectError::Read {
        file: "a .go file",
        source,
    };
    let file = match File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(source.join(name))
    {
        Ok(file) => file,
        Err(error) if error.raw_os_error() == Some(libc::ELOOP) => return Ok(false),
        Err(error) => return Err(read(error)),
    };
    if !file.metadata().map_err(read)?.file_type().is_file() {
        return Ok(false);
    }
    let mut head = Vec::new();
    file.take(GO_HEADER).read_to_end(&mut head).map_err(read)?;
    Ok(String::from_utf8_lossy(&head)
        .lines()
        .any(|line| line.trim() == "package main" || line.starts_with("package main ")))
}

/// What a build reads from `package.json`; other keys are ignored.
#[derive(Debug, Deserialize)]
struct PackageJson {
    main: Option<String>,
    #[serde(default)]
    scripts: BTreeMap<String, String>,
    engines: Option<Engines>,
}

/// The `engines` object.
#[derive(Debug, Deserialize)]
struct Engines {
    node: Option<String>,
}

/// The Node plan.
fn node(source: &Path, package: &[u8]) -> Result<Plan, DetectError> {
    let package: PackageJson =
        serde_json::from_slice(package).map_err(|error| DetectError::Invalid {
            file: "package.json",
            line: error.line(),
            column: error.column(),
        })?;
    if !is_regular(source, "package-lock.json")? {
        return Err(DetectError::NoLockfile);
    }
    let range = package.engines.and_then(|engines| engines.node);
    let toolchain = Toolchain::node(range.as_deref());
    let mut steps = vec![Step::NpmCi];
    if package.scripts.contains_key("build") {
        steps.push(Step::NpmRunBuild);
    }
    let node = toolchain.file("bin/node");
    let start = if let Some(script) = package.scripts.get("start") {
        // A plain `node <args>` runs node itself: no npm process stays
        // around, which matters at 512 MB. Anything else goes to npm.
        match plain_node_args(script) {
            Some(args) => Start {
                program: Program::Toolchain(node),
                args,
            },
            None => Start {
                program: Program::Toolchain(toolchain.file("bin/npm")),
                args: vec![crate::fixed("start")],
            },
        }
    } else {
        let main = match package.main {
            Some(main) => main,
            None if is_regular(source, "server.js")? => "server.js".to_owned(),
            None => return Err(DetectError::NothingToStart),
        };
        Start {
            program: Program::Toolchain(node),
            args: vec![main.parse().map_err(|_| DetectError::BadArgument)?],
        }
    };
    Ok(Plan {
        kind: ProjectKind::Node,
        toolchain: Some(toolchain),
        steps,
        start: Some(start),
    })
}

/// The arguments of a start script that is only `node` and plain words:
/// letters, digits and `._/@=:,+-`. A script with anything a shell would
/// read differently, or `node` with no arguments, gives `None`.
fn plain_node_args(script: &str) -> Option<Vec<CommandArg>> {
    let mut words = script.split(' ').filter(|word| !word.is_empty());
    if words.next() != Some("node") {
        return None;
    }
    let plain = |word: &str| {
        word.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._/@=:,+-".contains(&b))
    };
    let args: Vec<CommandArg> = words
        .map(|word| plain(word).then(|| word.parse().ok()).flatten())
        .collect::<Option<_>>()?;
    (!args.is_empty()).then_some(args)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
