//! Reads the Compose file of a source (ADR 0046).
//!
//! The file is untrusted, and only a small part of Compose is accepted: what
//! is not listed here is refused with its line, never ignored in silence.
//! YAML anchors, aliases and tags are refused too, so no file can expand
//! into more than it shows.
//!
//! Errors never repeat what the file says.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use rakitra_core::{
    CommandArg, ImageRef, Mount, MountPath, PlainValue, ReleasePath, Service, ServiceName,
    ServiceVar, Services, ServicesError, VolumeName,
};
use saphyr_parser::{Event, Parser, ScalarStyle};

use crate::detect::{DetectError, is_regular, read_regular, regular_file};

/// The names a Compose file may have, at the top of the source.
const COMPOSE_FILES: [&str; 4] = [
    "compose.yaml",
    "compose.yml",
    "docker-compose.yaml",
    "docker-compose.yml",
];

/// The largest Compose file read.
const MAX_COMPOSE: u64 = 64 * 1024;

/// How deep its lists and mappings may nest.
const MAX_DEPTH: usize = 6;

/// Where the image of a service comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageSource {
    /// Pulled from a registry.
    Pull(ImageRef),
    /// Built from the source.
    Build {
        /// The folder of the source given to the build, or all of it.
        context: Option<ReleasePath>,
        /// The Dockerfile, from the top of the source.
        dockerfile: ReleasePath,
    },
}

/// Why the Compose file of a source cannot be run.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ComposeError {
    /// A file of the source cannot be read.
    #[error(transparent)]
    File(#[from] DetectError),
    /// The source has no Compose file.
    #[error("the source has no compose.yaml")]
    Missing,
    /// The source has more than one.
    #[error("the source has more than one Compose file; keep one")]
    Several,
    /// The file is not YAML.
    #[error("the Compose file is not valid YAML at line {line}")]
    Syntax {
        /// Where.
        line: usize,
    },
    /// The file says something Rakitra does not accept.
    #[error("Compose file, line {line}: {why}")]
    Refused {
        /// Where.
        line: usize,
        /// What, without the file's words.
        why: &'static str,
    },
    /// The services together cannot be those of an app.
    #[error(transparent)]
    Services(#[from] ServicesError),
}

fn refused(line: usize, why: &'static str) -> ComposeError {
    ComposeError::Refused { line, why }
}

/// A part of the file and the line it starts on.
struct Node {
    line: usize,
    value: Value,
}

enum Value {
    /// A scalar; `plain` when it is not quoted, so that it may be null.
    Text {
        text: String,
        plain: bool,
    },
    List(Vec<Node>),
    Map(Vec<(String, Node)>),
}

impl Node {
    fn is_null(&self) -> bool {
        matches!(&self.value, Value::Text { text, plain: true }
            if matches!(text.as_str(), "" | "~" | "null" | "Null" | "NULL"))
    }

    fn text(&self, why: &'static str) -> Result<&str, ComposeError> {
        match &self.value {
            Value::Text { text, .. } if !self.is_null() => Ok(text),
            _ => Err(refused(self.line, why)),
        }
    }

    fn list(&self, why: &'static str) -> Result<&[Node], ComposeError> {
        match &self.value {
            Value::List(items) => Ok(items),
            _ => Err(refused(self.line, why)),
        }
    }

    fn map(&self, why: &'static str) -> Result<&[(String, Node)], ComposeError> {
        match &self.value {
            Value::Map(entries) => Ok(entries),
            _ => Err(refused(self.line, why)),
        }
    }
}

/// The events of a file, one at a time.
struct Events<'a> {
    parser: Parser<'a, saphyr_parser::StrInput<'a>>,
}

impl<'a> Events<'a> {
    fn next(&mut self) -> Result<(Event<'a>, usize), ComposeError> {
        match self.parser.next() {
            Some(Ok((event, span))) => Ok((event, span.start.line())),
            Some(Err(error)) => Err(ComposeError::Syntax {
                line: error.marker().line(),
            }),
            None => Err(ComposeError::Syntax { line: 0 }),
        }
    }

    /// The node that begins with `event`, at most `depth` collections deep.
    fn node(&mut self, event: Event<'a>, line: usize, depth: usize) -> Result<Node, ComposeError> {
        let marked = "anchors, aliases and tags are not supported";
        let value = match event {
            Event::Scalar(text, style, 0, None) => Value::Text {
                text: text.into_owned(),
                plain: style == ScalarStyle::Plain,
            },
            Event::SequenceStart(0, None) => {
                let depth = deeper(depth, line)?;
                let mut items = Vec::new();
                loop {
                    let (event, line) = self.next()?;
                    if matches!(event, Event::SequenceEnd) {
                        break;
                    }
                    items.push(self.node(event, line, depth)?);
                }
                Value::List(items)
            }
            Event::MappingStart(0, None) => {
                let depth = deeper(depth, line)?;
                let mut entries = Vec::new();
                let mut keys = BTreeSet::new();
                loop {
                    let (event, line) = self.next()?;
                    if matches!(event, Event::MappingEnd) {
                        break;
                    }
                    let key = match self.node(event, line, depth)?.value {
                        Value::Text { text, .. } => text,
                        _ => return Err(refused(line, "a key must be a word")),
                    };
                    if key == "<<" {
                        return Err(refused(line, marked));
                    }
                    if !keys.insert(key.clone()) {
                        return Err(refused(line, "a key is given twice"));
                    }
                    let (event, line) = self.next()?;
                    entries.push((key, self.node(event, line, depth)?));
                }
                Value::Map(entries)
            }
            _ => return Err(refused(line, marked)),
        };
        Ok(Node { line, value })
    }
}

fn deeper(depth: usize, line: usize) -> Result<usize, ComposeError> {
    depth
        .checked_add(1)
        .filter(|depth| *depth <= MAX_DEPTH)
        .ok_or_else(|| refused(line, "the file is nested too deeply"))
}

/// The one document of `text`.
fn document(text: &str) -> Result<Node, ComposeError> {
    let mut events = Events {
        parser: Parser::new_from_str(text),
    };
    let (mut event, mut line) = events.next()?;
    while matches!(
        event,
        Event::StreamStart | Event::DocumentStart(_) | Event::Nothing
    ) {
        (event, line) = events.next()?;
    }
    if matches!(event, Event::StreamEnd) {
        return Err(refused(line, "the file is empty"));
    }
    let root = events.node(event, line, 0)?;
    loop {
        match events.next()? {
            (Event::DocumentEnd | Event::Nothing, _) => {}
            (Event::StreamEnd, _) => return Ok(root),
            (_, line) => return Err(refused(line, "only one YAML document is read")),
        }
    }
}

/// A value without Compose's `${...}`: Rakitra substitutes nothing, so a
/// `$` is written `$$`.
fn literal(text: &str, line: usize) -> Result<String, ComposeError> {
    let mut parts = text.split("$$");
    let mut out = String::new();
    let mut first = true;
    parts.try_for_each(|part| {
        if part.contains('$') {
            return Err(refused(
                line,
                "variables are not substituted; write $$ for a $ sign",
            ));
        }
        if !first {
            out.push('$');
        }
        first = false;
        out.push_str(part);
        Ok(())
    })?;
    Ok(out)
}

/// A path of the source as Compose writes it, such as `.` or `./web/`;
/// `None` for the top of the source.
fn source_path(text: &str, line: usize) -> Result<Option<ReleasePath>, ComposeError> {
    let mut path = text.strip_prefix("./").unwrap_or(text);
    path = path.strip_suffix('/').unwrap_or(path);
    if matches!(path, "" | ".") {
        return Ok(None);
    }
    path.parse()
        .map(Some)
        .map_err(|_| refused(line, "a path must stay inside the source"))
}

/// Whether every part of `path` is a real folder of `source`.
fn real_folder(source: &Path, path: &ReleasePath) -> bool {
    let mut at = source.to_path_buf();
    path.as_str().split('/').all(|part| {
        at.push(part);
        fs::symlink_metadata(&at).is_ok_and(|meta| meta.file_type().is_dir())
    })
}

fn build_of(source: &Path, node: &Node) -> Result<ImageSource, ComposeError> {
    let why = "build is a folder, or has context and dockerfile";
    let (mut context, mut dockerfile) = (None, "Dockerfile");
    match &node.value {
        Value::Map(entries) => {
            for (key, value) in entries {
                match key.as_str() {
                    "context" => context = source_path(value.text(why)?, value.line)?,
                    "dockerfile" => dockerfile = value.text(why)?,
                    _ => return Err(refused(value.line, why)),
                }
            }
        }
        _ => context = source_path(node.text(why)?, node.line)?,
    }
    if context
        .as_ref()
        .is_some_and(|path| !real_folder(source, path))
    {
        return Err(refused(
            node.line,
            "the build context is no folder of the source",
        ));
    }
    let joined = match &context {
        Some(context) => format!("{}/{dockerfile}", context.as_str()),
        None => dockerfile.to_owned(),
    };
    let dockerfile: ReleasePath = joined
        .parse()
        .map_err(|_| refused(node.line, "a path must stay inside the source"))?;
    if !regular_file(source, &dockerfile)? {
        return Err(refused(node.line, "the source has no such Dockerfile"));
    }
    Ok(ImageSource::Build {
        context,
        dockerfile,
    })
}

fn command_of(node: &Node) -> Result<Vec<CommandArg>, ComposeError> {
    let why = "command is a list of words, such as [\"server\", \"--port=80\"]";
    node.list(why)?
        .iter()
        .map(|item| {
            literal(item.text(why)?, item.line)?
                .parse()
                .map_err(|_| refused(item.line, why))
        })
        .collect()
}

fn env_var(name: &str, value: Option<&str>, line: usize) -> Result<ServiceVar, ComposeError> {
    Ok(ServiceVar {
        name: name
            .parse()
            .map_err(|_| refused(line, "that is not an environment variable name"))?,
        value: value
            .map(|value| {
                literal(value, line)?
                    .parse::<PlainValue>()
                    .map_err(|_| refused(line, "a value is one line of at most 4096 bytes"))
            })
            .transpose()?,
    })
}

fn env_of(node: &Node) -> Result<Vec<ServiceVar>, ComposeError> {
    let why = "environment is a mapping, or a list of NAME or NAME=value";
    match &node.value {
        Value::Map(entries) => entries
            .iter()
            .map(|(name, value)| {
                let text = if value.is_null() {
                    None
                } else {
                    Some(value.text(why)?)
                };
                env_var(name, text, value.line)
            })
            .collect(),
        _ => node
            .list(why)?
            .iter()
            .map(|item| {
                let entry = item.text(why)?;
                match entry.split_once('=') {
                    Some((name, value)) => env_var(name, Some(value), item.line),
                    None => env_var(entry, None, item.line),
                }
            })
            .collect(),
    }
}

fn mounts_of(node: &Node, declared: &BTreeSet<VolumeName>) -> Result<Vec<Mount>, ComposeError> {
    let why = "a volume is written name:/path or name:/path:ro; host paths are not allowed";
    node.list(why)?
        .iter()
        .map(|item| {
            let mut parts = item.text(why)?.split(':');
            let (Some(volume), Some(path), mode, None) =
                (parts.next(), parts.next(), parts.next(), parts.next())
            else {
                return Err(refused(item.line, why));
            };
            let read_only = match mode {
                None | Some("rw") => false,
                Some("ro") => true,
                Some(_) => return Err(refused(item.line, why)),
            };
            let volume: VolumeName = volume.parse().map_err(|_| refused(item.line, why))?;
            if !declared.contains(&volume) {
                return Err(refused(item.line, "the volume is not listed under volumes"));
            }
            let path: MountPath = path
                .parse()
                .map_err(|_| refused(item.line, "a volume cannot be mounted there"))?;
            Ok(Mount {
                volume,
                path,
                read_only,
            })
        })
        .collect()
}

/// A key a caller takes for itself, before the common ones are read.
type Claim<'a> = dyn FnMut(&str, &Node) -> Result<bool, ComposeError> + 'a;

/// A service and the services it starts after.
struct Declared {
    line: usize,
    service: Service<ImageSource>,
    after: Vec<ServiceName>,
}

fn service_name(text: &str, line: usize) -> Result<ServiceName, ComposeError> {
    text.parse().map_err(|_| {
        refused(
            line,
            "a service name is at most 32 lowercase letters and digits, joined by - or _",
        )
    })
}

fn service_of(
    source: &Path,
    name: &str,
    node: &Node,
    declared: &BTreeSet<VolumeName>,
    claim: &mut Claim<'_>,
) -> Result<Declared, ComposeError> {
    let name = service_name(name, node.line)?;
    let (mut image, mut command, mut env) = (None, Vec::new(), Vec::new());
    let (mut volumes, mut after) = (Vec::new(), Vec::new());
    for (key, value) in node.map("a service is a mapping")? {
        if claim(key, value)? {
            continue;
        }
        let found = match key.as_str() {
            "image" => Some(ImageSource::Pull(
                value.text("image is a reference")?.parse().map_err(|_| {
                    refused(
                        value.line,
                        "an image names its registry, such as docker.io/library/redis:7",
                    )
                })?,
            )),
            "build" => Some(build_of(source, value)?),
            "command" => {
                command = command_of(value)?;
                None
            }
            "environment" => {
                env = env_of(value)?;
                None
            }
            "volumes" => {
                volumes = mounts_of(value, declared)?;
                None
            }
            "depends_on" => {
                let why = "depends_on is a list of service names";
                after = value
                    .list(why)?
                    .iter()
                    .map(|item| service_name(item.text(why)?, item.line))
                    .collect::<Result<_, _>>()?;
                None
            }
            // What a pod needs no word for: its services share the loopback,
            // and a service that stops is started again.
            "expose" | "restart" => None,
            "ports" => {
                return Err(refused(
                    value.line,
                    "remove ports: Rakitra publishes the app's port, and services reach \
                     each other by name",
                ));
            }
            _ => {
                return Err(refused(
                    value.line,
                    "this key of a service is not supported",
                ));
            }
        };
        if found.is_some() && std::mem::replace(&mut image, found).is_some() {
            return Err(refused(
                value.line,
                "a service has image or build, not both",
            ));
        }
    }
    Ok(Declared {
        line: node.line,
        service: Service {
            name,
            image: image.ok_or_else(|| refused(node.line, "a service needs image or build"))?,
            command,
            env,
            volumes,
        },
        after,
    })
}

/// The services in an order that starts each after those it depends on, and
/// otherwise as the file has them.
fn ordered(mut pending: Vec<Declared>) -> Result<Vec<Service<ImageSource>>, ComposeError> {
    let names: BTreeSet<_> = pending.iter().map(|d| d.service.name.clone()).collect();
    for declared in &pending {
        if declared.after.iter().any(|name| !names.contains(name)) {
            return Err(refused(declared.line, "depends_on names no service"));
        }
    }
    let mut started = BTreeSet::new();
    let mut order = Vec::with_capacity(pending.len());
    while !pending.is_empty() {
        let next = pending
            .iter()
            .position(|d| d.after.iter().all(|name| started.contains(name)));
        let Some(next) = next else {
            let line = pending.first().map_or(0, |d| d.line);
            return Err(refused(line, "depends_on goes in a circle"));
        };
        let declared = pending.remove(next);
        started.insert(declared.service.name.clone());
        order.push(declared.service);
    }
    Ok(order)
}

/// The volumes the file declares, each a name alone.
fn volumes_of(node: &Node) -> Result<BTreeSet<VolumeName>, ComposeError> {
    let why = "a volume is a name alone, without driver or options";
    node.map("volumes is a mapping")?
        .iter()
        .map(|(name, options)| {
            let plain = options.is_null()
                || matches!(&options.value, Value::Map(entries) if entries.is_empty());
            if !plain {
                return Err(refused(options.line, why));
            }
            name.parse()
                .map_err(|_| refused(options.line, "that is not a volume name"))
        })
        .collect()
}

/// The services `text` describes.
fn parse(source: &Path, text: &str) -> Result<Services<ImageSource>, ComposeError> {
    let root = document(text)?;
    let (mut services, mut volumes) = (None, BTreeSet::new());
    for (key, value) in root.map("the file is a mapping with services")? {
        match key.as_str() {
            "services" => services = Some(value),
            "volumes" => volumes = volumes_of(value)?,
            "version" | "name" => {}
            _ => {
                return Err(refused(
                    value.line,
                    "only services and volumes are supported",
                ));
            }
        }
    }
    let services = services.ok_or_else(|| refused(root.line, "the file has no services"))?;
    let declared = services
        .map("services is a mapping")?
        .iter()
        .map(|(name, node)| service_of(source, name, node, &volumes, &mut |_, _| Ok(false)))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Services::try_from(ordered(declared)?)?)
}

/// The services of the Compose app in `source`.
///
/// # Errors
///
/// [`ComposeError`]: no single Compose file, or one that cannot be read or
/// says what Rakitra does not accept.
pub fn compose(source: &Path) -> Result<Services<ImageSource>, ComposeError> {
    let mut found = None;
    for name in COMPOSE_FILES {
        if is_regular(source, name)? && found.replace(name).is_some() {
            return Err(ComposeError::Several);
        }
    }
    let name = found.ok_or(ComposeError::Missing)?;
    let bytes = read_regular(source, name, MAX_COMPOSE)?;
    let text = std::str::from_utf8(&bytes).map_err(|_| refused(1, "the file is not UTF-8"))?;
    parse(source, text)
}

mod stack;
pub use stack::{StackPort, StackRestart, StackService, stack};

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
