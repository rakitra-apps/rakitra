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

use rakitra_core::{CommandArg, HealthPath, ReleasePath};
use serde::Deserialize;

use crate::config::{self, BuildKind, CONFIG_FILE, Config, ConfigError, MAX_CONFIG};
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
    /// A finished program, copied into the release as it is, with no
    /// build and no toolchain (ADR 0013).
    Binary,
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
    /// How to start it, or `None` for a static site. The program of a
    /// binary is a file of the source, not of a build.
    pub start: Option<Start>,
    /// For a static site, the folder of the source it serves, or `None`
    /// for the source itself.
    pub dir: Option<ReleasePath>,
    /// The path the deploy's HTTP health check asks for, or `None` to only
    /// connect (ADR 0021). Always `None` for a static site.
    pub health: Option<HealthPath>,
}

/// Why no plan could be made for a source. The messages are shown to the
/// app's owner; they name files, never their contents.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum DetectError {
    /// None of the files that mark a project is at the top of the source.
    #[error("no rakitra.toml, go.mod, package.json or index.html at the top of the source")]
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
    /// `rakitra.toml` breaks a rule of its schema (ADR 0013); the rule says
    /// which.
    #[error("rakitra.toml: {0}")]
    Config(&'static str),
    /// The Dockerfile of a container app is not a file of the source.
    #[error("the source has no regular file {path} to build the image from")]
    NoDockerfile {
        /// The path looked for.
        path: String,
    },
    /// The folder `[static] dir` names is not a folder of the source with an
    /// `index.html` in it.
    #[error("[static] dir {dir} must be a folder of the source with a regular index.html in it")]
    StaticDir {
        /// The folder, as `rakitra.toml` wrote it.
        dir: String,
    },
    /// `rakitra.toml` asks for a Node version none of the pinned ones is.
    #[error("rakitra.toml asks for a Node version Rakitra does not have; it has {pinned}")]
    NodeVersion {
        /// The pinned versions, such as `22.24.0, 24.24.0, 26.15.0`.
        pinned: String,
    },
    /// `go.mod` asks for a newer Go than any pinned one.
    #[error("go.mod asks for Go {wanted}, and the newest Rakitra has is {newest}")]
    GoTooNew {
        /// What `go.mod` asks for.
        wanted: Version,
        /// The newest pinned Go.
        newest: Version,
    },
}

/// The Dockerfile of a container app's source: `Dockerfile`, or the one
/// `[container] dockerfile` names. Every folder on the way to it is a real
/// one, and it is a regular file.
///
/// # Errors
///
/// [`DetectError`]: a `rakitra.toml` that is not valid or says anything a
/// container app does not take, or no such file.
pub fn dockerfile(source: &Path) -> Result<ReleasePath, DetectError> {
    let config = match read_marker(source, CONFIG_FILE, MAX_CONFIG)? {
        Some(bytes) => config::parse(&bytes).map_err(config_error)?,
        None => Config::default(),
    };
    if config.app.build != BuildKind::Auto
        || config.app.start.is_some()
        || config.node.is_some()
        || config.go.is_some()
        || config.static_site.is_some()
        || config.healthcheck.is_some()
    {
        return Err(DetectError::Config(
            "a container app takes only [container]; its image says how it is built and started",
        ));
    }
    let named = config
        .container
        .and_then(|table| table.dockerfile)
        .unwrap_or_else(|| "Dockerfile".to_owned());
    let path: ReleasePath = named.parse().map_err(|_| {
        DetectError::Config(
            "[container] dockerfile must be a path inside the source, without a leading /, . or ..",
        )
    })?;
    if !regular_file(source, &path)? {
        return Err(DetectError::NoDockerfile {
            path: path.as_str().to_owned(),
        });
    }
    Ok(path)
}

/// Whether `path` of the source is a regular file, reached through real
/// folders only.
pub(crate) fn regular_file(source: &Path, path: &ReleasePath) -> Result<bool, DetectError> {
    let mut at = source.to_path_buf();
    let mut parts = path.as_str().split('/').peekable();
    while let Some(part) = parts.next() {
        at.push(part);
        let wanted_file = parts.peek().is_none();
        match fs::symlink_metadata(&at) {
            Ok(meta) if wanted_file => return Ok(meta.file_type().is_file()),
            Ok(meta) if meta.file_type().is_dir() => {}
            Ok(_) => return Ok(false),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(source) => {
                return Err(DetectError::Read {
                    file: "the Dockerfile",
                    source,
                });
            }
        }
    }
    Ok(false)
}

/// Makes the plan for the source in `source`.
///
/// # Errors
///
/// [`DetectError`]: an unknown kind of project, a file that cannot be read
/// or is not valid, or a project that cannot be built or started.
pub fn detect(source: &Path) -> Result<Plan, DetectError> {
    let config = match read_marker(source, CONFIG_FILE, MAX_CONFIG)? {
        Some(bytes) => config::parse(&bytes).map_err(config_error)?,
        None => Config::default(),
    };
    if config.container.is_some() {
        return Err(DetectError::Config(
            "[container] is only for a container app",
        ));
    }
    let static_dir = config
        .static_site
        .as_ref()
        .and_then(|table| table.dir.as_deref())
        .map(|dir| {
            dir.parse::<ReleasePath>().map_err(|_| {
                DetectError::Config(
                    "[static] dir must be a path inside the source, without a leading /, . or ..",
                )
            })
        })
        .transpose()?;
    let health = config
        .healthcheck
        .as_ref()
        .and_then(|table| table.path.as_deref())
        .map(|path| {
            path.parse::<HealthPath>().map_err(|_| {
                DetectError::Config(
                    "[healthcheck] path starts with / and has at most 256 letters, digits or / . _ - ~",
                )
            })
        })
        .transpose()?;
    let kind = match config.app.build {
        BuildKind::Auto
            if config.static_site.is_some() && has_index(source, static_dir.as_ref())? =>
        {
            Marker::Static
        }
        BuildKind::Auto => detect_kind(source)?,
        BuildKind::Node => Marker::Node(
            read_marker(source, "package.json", MAX_PACKAGE_JSON)?.ok_or(DetectError::Config(
                "build = \"node\" needs package.json at the top of the source",
            ))?,
        ),
        BuildKind::Go => Marker::Go(read_marker(source, "go.mod", MAX_GO_MOD)?.ok_or(
            DetectError::Config("build = \"go\" needs go.mod at the top of the source"),
        )?),
        BuildKind::Binary => Marker::Binary,
        BuildKind::Static => Marker::Static,
    };
    if config.node.is_some() && !matches!(kind, Marker::Node(_)) {
        return Err(DetectError::Config("[node] is only for a Node project"));
    }
    if config.go.is_some() && !matches!(kind, Marker::Go(_)) {
        return Err(DetectError::Config("[go] is only for a Go project"));
    }
    if config.static_site.is_some() && !matches!(kind, Marker::Static) {
        return Err(DetectError::Config("[static] is only for a static site"));
    }
    if config.healthcheck.is_some() && matches!(kind, Marker::Static) {
        return Err(DetectError::Config(
            "[healthcheck] is only for a project that runs a process",
        ));
    }
    let start = config
        .app
        .start
        .as_ref()
        .map(|start| start.words().map_err(config_error))
        .transpose()?;
    let plan = match kind {
        Marker::Go(go_mod) => go(source, &go_mod, config.go.unwrap_or_default(), start),
        Marker::Node(package) => node(source, &package, config.node.unwrap_or_default(), start),
        Marker::Binary => binary(source, start),
        Marker::Static if start.is_some() => Err(DetectError::Config(
            "start is not allowed for a static site, which runs no process",
        )),
        Marker::Static => {
            if let Some(dir) = &static_dir
                && !has_index(source, Some(dir))?
            {
                return Err(DetectError::StaticDir {
                    dir: dir.to_string(),
                });
            }
            Ok(Plan {
                kind: ProjectKind::Static,
                toolchain: None,
                steps: Vec::new(),
                start: None,
                dir: static_dir,
                health: None,
            })
        }
    };
    plan.map(|plan| Plan { health, ..plan })
}

/// What the source is, with the file that says so.
enum Marker {
    Go(Vec<u8>),
    Node(Vec<u8>),
    Binary,
    Static,
}

/// Whether `dir` of the source, or the source itself, is a folder with a
/// regular `index.html`, every folder on the way a real one and not a
/// symlink.
fn has_index(source: &Path, dir: Option<&ReleasePath>) -> Result<bool, DetectError> {
    let read = |source| DetectError::Read {
        file: "the static folder",
        source,
    };
    let mut at = source.to_path_buf();
    for part in dir.iter().flat_map(|dir| dir.as_str().split('/')) {
        at.push(part);
        match fs::symlink_metadata(&at) {
            Ok(meta) if meta.file_type().is_dir() => {}
            Ok(_) => return Ok(false),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(read(error)),
        }
    }
    is_regular(&at, "index.html").or_else(|error| match error {
        DetectError::NotRegular { .. } => Ok(false),
        other => Err(other),
    })
}

/// The kind of project from the files that mark one (ADR 0012).
fn detect_kind(source: &Path) -> Result<Marker, DetectError> {
    if let Some(go_mod) = read_marker(source, "go.mod", MAX_GO_MOD)? {
        return Ok(Marker::Go(go_mod));
    }
    if let Some(package) = read_marker(source, "package.json", MAX_PACKAGE_JSON)? {
        return Ok(Marker::Node(package));
    }
    if is_regular(source, "index.html")? {
        return Ok(Marker::Static);
    }
    Err(DetectError::Unrecognized)
}

/// The error for a refused `rakitra.toml`.
fn config_error(error: ConfigError) -> DetectError {
    match error {
        ConfigError::Invalid { line, column } => DetectError::Invalid {
            file: CONFIG_FILE,
            line,
            column,
        },
        ConfigError::StartQuoted => DetectError::Config(
            "a start line may not have quotes or a backslash; write start as an array",
        ),
        ConfigError::StartLength => {
            DetectError::Config("start has a program and at most 64 arguments")
        }
        ConfigError::StartTooLong => DetectError::Config("start may be at most 8 KiB in all"),
    }
}

/// The start command from `rakitra.toml`'s words. `node` and `npm` are the
/// Node toolchain's, when there is one; any other program is a file in the
/// release.
fn start_from(words: &[&str], node: Option<Toolchain>) -> Result<Start, DetectError> {
    let (program, args) = match words {
        [program, args @ ..] => (*program, args),
        [] => return Err(config_error(ConfigError::StartLength)),
    };
    let program = match (program, node) {
        ("node", Some(node)) => Program::Toolchain(node.file("bin/node")),
        ("npm", Some(node)) => Program::Toolchain(node.file("bin/npm")),
        ("node" | "npm", None) => {
            return Err(DetectError::Config(
                "node and npm in start name the Node toolchain, only for a Node project; a program of that name goes in a directory, such as bin/node",
            ));
        }
        (path, _) => Program::Release(path.parse().map_err(|_| {
            DetectError::Config(
                "the start program must be a path inside the release, without a leading /, . or ..",
            )
        })?),
    };
    let args = args
        .iter()
        .map(|arg| arg.parse())
        .collect::<Result<_, _>>()
        .map_err(|_| {
            DetectError::Config(
                "an argument of start is empty, too long or has a control character",
            )
        })?;
    Ok(Start { program, args })
}

/// The plan for a finished program: no build, no toolchain, and the
/// program must be an executable regular file of the source, reached
/// through real directories only.
fn binary(source: &Path, start: Option<Vec<&str>>) -> Result<Plan, DetectError> {
    let words = start.ok_or(DetectError::Config("build = \"binary\" needs start"))?;
    let start = start_from(&words, None)?;
    // Without a toolchain, start_from gives a program in the release.
    if let Program::Release(program) = &start.program
        && !is_executable(source, program).map_err(|source| DetectError::Read {
            file: "the start program",
            source,
        })?
    {
        return Err(DetectError::Config(
            "the start program is not an executable regular file in the source",
        ));
    }
    Ok(Plan {
        kind: ProjectKind::Binary,
        toolchain: None,
        steps: Vec::new(),
        start: Some(start),
        dir: None,
        health: None,
    })
}

/// Whether `path` in `source` is a regular file with an execute bit, with
/// every directory on the way a real one, not a symlink.
fn is_executable(source: &Path, path: &ReleasePath) -> io::Result<bool> {
    use std::os::unix::fs::PermissionsExt;

    let mut at = source.to_path_buf();
    let mut parts = path.as_str().split('/').peekable();
    while let Some(part) = parts.next() {
        at.push(part);
        let meta = match fs::symlink_metadata(&at) {
            Ok(meta) => meta,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error),
        };
        let wanted = if parts.peek().is_some() {
            meta.file_type().is_dir()
        } else {
            meta.file_type().is_file() && meta.permissions().mode() & 0o111 != 0
        };
        if !wanted {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Whether `name` in `dir` is a regular file; `false` when it is missing.
///
/// # Errors
///
/// [`DetectError::NotRegular`] when it is something else, such as a
/// symlink, and [`DetectError::Read`] when looking failed.
pub(crate) fn is_regular(dir: &Path, name: &'static str) -> Result<bool, DetectError> {
    match fs::symlink_metadata(dir.join(name)) {
        Ok(meta) if meta.file_type().is_file() => Ok(true),
        Ok(_) => Err(DetectError::NotRegular { file: name }),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(DetectError::Read { file: name, source }),
    }
}

/// Reads at most `limit` bytes of the regular file `name` in `dir`, without
/// following a symlink.
pub(crate) fn read_regular(
    dir: &Path,
    name: &'static str,
    limit: u64,
) -> Result<Vec<u8>, DetectError> {
    let read = |source| DetectError::Read { file: name, source };
    // Only a regular file gets here (`is_regular`), so the open cannot wait
    // on a FIFO; O_NOFOLLOW keeps it off a symlink all the same.
    let file = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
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
fn go(
    source: &Path,
    go_mod: &[u8],
    config: config::GoTable,
    start: Option<Vec<&str>>,
) -> Result<Plan, DetectError> {
    let toolchain = Toolchain::go();
    if let Some(wanted) = go_directive(go_mod)?
        && wanted > toolchain.version()
    {
        return Err(DetectError::GoTooNew {
            wanted,
            newest: toolchain.version(),
        });
    }
    let package = match config.package {
        Some(package) => go_package(&package)?,
        None => main_package(source)?,
    };
    let start = match start {
        Some(words) => start_from(&words, None)?,
        None => Start {
            program: Program::Release(crate::fixed(GO_OUTPUT)),
            args: Vec::new(),
        },
    };
    Ok(Plan {
        kind: ProjectKind::Go,
        toolchain: Some(toolchain),
        steps: vec![Step::GoBuild { package }],
        start: Some(start),
        dir: None,
        health: None,
    })
}

/// `[go] package` from `rakitra.toml`: plain names separated by `/`, the
/// same rule as the helper's (ADR 0013). `.` is the module's root.
fn go_package(package: &str) -> Result<Option<ReleasePath>, DetectError> {
    if package == "." {
        return Ok(None);
    }
    // The helper takes at most 128 bytes.
    let plain = package.len() <= 128 && package.split('/').all(go_name);
    if !plain {
        return Err(DetectError::Config(
            "[go] package must be names of letters, digits and ._- separated by /, each starting with a letter or digit and without ..",
        ));
    }
    Ok(Some(crate::fixed(package)))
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
/// `package main`, otherwise the only directory under `cmd/`. Only regular
/// files and real directories count: symlinks are not followed.
fn main_package(source: &Path) -> Result<Option<ReleasePath>, DetectError> {
    let top = entries(source, ".")?;
    for (name, kind) in &top {
        let is_go = name
            .strip_suffix(".go")
            .is_some_and(|stem| !stem.ends_with("_test"));
        if is_go && kind.is_file() && is_main(source, name)? {
            return Ok(None);
        }
    }
    if !top
        .iter()
        .any(|(name, kind)| name == "cmd" && kind.is_dir())
    {
        return Err(DetectError::NoMainPackage);
    }
    let dirs: Vec<String> = entries(&source.join("cmd"), "cmd")?
        .into_iter()
        .filter_map(|(name, kind)| kind.is_dir().then_some(name))
        .collect();
    match dirs.as_slice() {
        // The name goes into a command line: the helper's rule, so that no
        // `$` or `%` is ever read as a variable or a specifier there and no
        // `...` as a pattern.
        [only] if go_name(only) => Ok(Some(crate::fixed(&format!("cmd/{only}")))),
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

/// Whether `name` is a name the helper takes in a Go package: plain,
/// starting with a letter or digit, and without `..`, so never a pattern.
fn go_name(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && !name.contains("..")
        && plain_name(name)
}

/// Whether `name` has only letters, digits and `._-`.
fn plain_name(name: &str) -> bool {
    name.bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

/// Whether the top-level Go file `name`, a regular file, is in package
/// `main`.
fn is_main(source: &Path, name: &str) -> Result<bool, DetectError> {
    let read = |source| DetectError::Read {
        file: "a .go file",
        source,
    };
    let file = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(source.join(name))
        .map_err(read)?;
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
fn node(
    source: &Path,
    package: &[u8],
    config: config::NodeTable,
    start: Option<Vec<&str>>,
) -> Result<Plan, DetectError> {
    let package: PackageJson =
        serde_json::from_slice(package).map_err(|error| DetectError::Invalid {
            file: "package.json",
            line: error.line(),
            column: error.column(),
        })?;
    if !is_regular(source, "package-lock.json")? {
        return Err(DetectError::NoLockfile);
    }
    let toolchain = match config.version {
        Some(range) => Toolchain::node_in(&range).ok_or_else(|| DetectError::NodeVersion {
            pinned: Toolchain::node_versions()
                .map(|version| version.to_string())
                .collect::<Vec<_>>()
                .join(", "),
        })?,
        None => Toolchain::node(package.engines.and_then(|engines| engines.node).as_deref()),
    };
    let mut steps = vec![Step::NpmCi];
    if config
        .run_build
        .unwrap_or_else(|| package.scripts.contains_key("build"))
    {
        steps.push(Step::NpmRunBuild);
    }
    let node = toolchain.file("bin/node");
    let start = if let Some(words) = start {
        start_from(&words, Some(toolchain))?
    } else if let Some(script) = package.scripts.get("start") {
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
        dir: None,
        health: None,
    })
}

/// The arguments of a start script that is only `node` and plain words:
/// letters, digits and `._/@=:,+-`. A script with anything a shell would
/// read differently, `node` with no arguments, or one over the limits of a
/// start, gives `None`.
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
    // The same limits as a start in rakitra.toml; a longer script goes to
    // npm, which reads it itself.
    let bytes: usize = args.iter().map(|arg| arg.as_str().len()).sum();
    let room = config::MAX_START_BYTES.saturating_sub("node".len());
    (!args.is_empty() && args.len() < config::MAX_START_WORDS && bytes <= room).then_some(args)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
