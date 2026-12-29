//! A Compose file given to a server rather than to an app (ADR 0050): the
//! same accepted part, plus published ports, restarting, and Rakitra's
//! secrets and configs. Nothing is built, as there is no source.

use std::net::IpAddr;
use std::path::Path;

use rakitra_core::{ImageRef, Service, Services};

use super::{
    BTreeSet, ComposeError, Declared, ImageSource, MAX_COMPOSE, Node, Value, document, ordered,
    refused, service_of, volumes_of,
};

/// A published port of a service.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StackPort {
    /// The address of the server it listens on, or the default.
    pub address: Option<IpAddr>,
    /// The port of the server.
    pub host: u16,
    /// The port of the container.
    pub container: u16,
    /// UDP rather than TCP.
    pub udp: bool,
}

/// When a service is started again.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum StackRestart {
    /// Never.
    #[default]
    No,
    /// After it fails.
    OnFailure,
    /// Unless it was stopped.
    UnlessStopped,
    /// Always.
    Always,
}

/// One service of a stack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackService {
    /// What an app's service has too. Every variable has a value.
    pub service: Service<ImageRef>,
    /// Its published ports.
    pub ports: Vec<StackPort>,
    /// When it is started again.
    pub restart: StackRestart,
    /// Names of the server's secrets it reads.
    pub secrets: Vec<String>,
    /// Names of the server's configs it reads.
    pub configs: Vec<String>,
}

#[derive(Default)]
struct Extra {
    ports: Vec<StackPort>,
    restart: StackRestart,
    secrets: Vec<String>,
    configs: Vec<String>,
}

/// `[address:]host:container[/protocol]`.
fn port_of(node: &Node) -> Result<StackPort, ComposeError> {
    let why = "a port is written host:container, optionally after an address and before /udp";
    let refuse = || refused(node.line, why);
    let text = node.text(why)?;
    let (rest, udp) = match text.split_once('/') {
        Some((rest, "tcp")) => (rest, false),
        Some((rest, "udp")) => (rest, true),
        Some(_) => return Err(refuse()),
        None => (text, false),
    };
    let (rest, container) = rest.rsplit_once(':').ok_or_else(refuse)?;
    let (address, host) = match rest.rsplit_once(':') {
        Some((address, host)) => {
            let bare = address
                .strip_prefix('[')
                .and_then(|a| a.strip_suffix(']'))
                .unwrap_or(address);
            (Some(bare.parse().map_err(|_| refuse())?), host)
        }
        None => (None, rest),
    };
    let number = |text: &str| match text.parse::<u16>() {
        Ok(number) if number > 0 => Ok(number),
        _ => Err(refuse()),
    };
    Ok(StackPort {
        address,
        host: number(host)?,
        container: number(container)?,
        udp,
    })
}

fn names_of(node: &Node) -> Result<Vec<String>, ComposeError> {
    let why = "secrets and configs are lists of names of the server's own";
    node.list(why)?
        .iter()
        .map(|item| item.text(why).map(str::to_owned))
        .collect()
}

fn claim(extra: &mut Extra, key: &str, value: &Node) -> Result<bool, ComposeError> {
    match key {
        "ports" => {
            extra.ports = value
                .list("ports is a list")?
                .iter()
                .map(port_of)
                .collect::<Result<_, _>>()?;
        }
        "restart" => {
            let why = "restart is no, on-failure, unless-stopped or always";
            extra.restart = match value.text(why)? {
                "no" => StackRestart::No,
                "on-failure" => StackRestart::OnFailure,
                "unless-stopped" => StackRestart::UnlessStopped,
                "always" => StackRestart::Always,
                _ => return Err(refused(value.line, why)),
            };
        }
        "secrets" => extra.secrets = names_of(value)?,
        "configs" => extra.configs = names_of(value)?,
        "build" => {
            return Err(refused(
                value.line,
                "a stack has no source to build from; give an image",
            ));
        }
        _ => return Ok(false),
    }
    Ok(true)
}

/// `secrets:` and `configs:` at the top, which may only say that each is the
/// server's.
fn external(node: &Node) -> Result<(), ComposeError> {
    let why = "a secret or config is the server's own: write external: true";
    for (_, options) in node.map("secrets and configs are mappings")? {
        let plain = options.is_null()
            || matches!(&options.value, Value::Map(entries) if entries.iter().all(|(key, value)| {
                key == "external" && matches!(value.text(why), Ok("true"))
            }));
        if !plain {
            return Err(refused(options.line, why));
        }
    }
    Ok(())
}

/// The services of the stack `text` describes, each after those it depends on.
///
/// # Errors
///
/// [`ComposeError`] for a file that is too large or says what Rakitra does
/// not accept.
pub fn stack(text: &str) -> Result<Vec<StackService>, ComposeError> {
    if u64::try_from(text.len()).unwrap_or(u64::MAX) > MAX_COMPOSE {
        return Err(refused(1, "the file is over 64 KiB"));
    }
    let root = document(text)?;
    let (mut services, mut volumes) = (None, BTreeSet::new());
    for (key, value) in root.map("the file is a mapping with services")? {
        match key.as_str() {
            "services" => services = Some(value),
            "volumes" => volumes = volumes_of(value)?,
            "secrets" | "configs" => external(value)?,
            "version" | "name" => {}
            _ => {
                return Err(refused(
                    value.line,
                    "only services, volumes, secrets and configs are supported",
                ));
            }
        }
    }
    let services = services.ok_or_else(|| refused(root.line, "the file has no services"))?;
    let mut extras = Vec::new();
    let mut declared: Vec<Declared> = Vec::new();
    for (name, node) in services.map("services is a mapping")? {
        let mut extra = Extra::default();
        // `build` is claimed, so the source is never looked at.
        let service = service_of(Path::new("/"), name, node, &volumes, &mut |key, value| {
            claim(&mut extra, key, value)
        })?;
        if service.service.env.iter().any(|var| var.value.is_none()) {
            return Err(refused(node.line, "a variable of a stack needs a value"));
        }
        extras.push((service.service.name.clone(), extra));
        declared.push(service);
    }
    // Counts, repeats and limits are those of an app.
    let checked = Services::<ImageSource>::try_from(ordered(declared)?)?;
    checked
        .as_slice()
        .iter()
        .map(|service| {
            let extra = extras
                .iter()
                .position(|(name, _)| name == &service.name)
                .map_or_default(|at| extras.swap_remove(at).1);
            let ImageSource::Pull(image) = &service.image else {
                return Err(refused(1, "a stack builds nothing"));
            };
            Ok(StackService {
                service: Service {
                    name: service.name.clone(),
                    image: image.clone(),
                    command: service.command.clone(),
                    env: service.env.clone(),
                    volumes: service.volumes.clone(),
                },
                ports: extra.ports,
                restart: extra.restart,
                secrets: extra.secrets,
                configs: extra.configs,
            })
        })
        .collect()
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn a_stack_keeps_its_order_ports_and_names() {
        let services = stack(
            "services:\n  web:\n    image: docker.io/library/nginx:1.27\n    \
             depends_on: [db]\n    restart: unless-stopped\n    \
             ports: [\"8080:80\", \"0.0.0.0:53:53/udp\"]\n    secrets: [pw]\n  \
             db:\n    image: docker.io/library/redis:7\n    volumes: [\"data:/data\"]\n\
             volumes:\n  data:\nsecrets:\n  pw:\n    external: true\n",
        )
        .unwrap();

        let names: Vec<_> = services.iter().map(|s| s.service.name.as_str()).collect();
        assert_eq!(names, ["db", "web"]);
        let web = services.last().unwrap();
        assert_eq!(web.restart, StackRestart::UnlessStopped);
        assert_eq!(web.secrets, ["pw"]);
        assert_eq!(web.ports.len(), 2);
        assert_eq!(
            web.ports.first(),
            Some(&StackPort {
                address: None,
                host: 8080,
                container: 80,
                udp: false
            })
        );
        assert!(
            web.ports
                .iter()
                .any(|port| port.udp && port.address.is_some())
        );
    }

    #[test]
    fn what_a_stack_cannot_do_is_refused() {
        let with = |line: &str| {
            format!("services:\n  a:\n    image: docker.io/library/redis:7\n    {line}\n")
        };
        for line in [
            "build: .",
            "privileged: true",
            "network_mode: host",
            "environment: [A]",
            "ports: [\"80\"]",
            "ports: [\"0:80\"]",
            "ports: [\"80:80/sctp\"]",
            "ports: [\"host:80:80\"]",
            "restart: sometimes",
            "volumes: [\"/etc:/etc\"]",
        ] {
            assert!(stack(&with(line)).is_err(), "{line}");
        }
        assert!(stack("services: {}\n").is_err());
        assert!(stack(&"#".repeat(65_537)).is_err());
        let not_ours = "services:\n  a:\n    image: docker.io/library/redis:7\n\
                        secrets:\n  pw:\n    file: ./pw\n";
        assert!(stack(not_ours).is_err());
    }

    #[test]
    fn every_restart_and_form_of_a_port_is_read() {
        for (text, restart) in [
            ("no", StackRestart::No),
            ("on-failure", StackRestart::OnFailure),
            ("always", StackRestart::Always),
        ] {
            let services = stack(&format!(
                "services:\n  a:\n    image: docker.io/library/redis:7\n    \
                 restart: \"{text}\"\n    ports: [\"[::1]:80:80/tcp\"]\n    \
                 configs: [c]\nconfigs:\n  c:\n"
            ))
            .unwrap();
            let service = services.first().unwrap();

            assert_eq!(service.restart, restart);
            assert_eq!(service.configs, ["c"]);
            assert!(!service.ports.first().unwrap().udp);
        }
    }

    #[test]
    fn a_stack_of_the_wrong_shape_is_refused() {
        let with = |line: &str| {
            format!("services:\n  a:\n    image: docker.io/library/redis:7\n    {line}\n")
        };
        for line in [
            "ports: \"80:80\"",
            "ports: [[a]]",
            "ports: [\"80:x\"]",
            "restart: [no]",
            "secrets: pw",
            "secrets: [[pw]]",
            "configs: c",
        ] {
            assert!(stack(&with(line)).is_err(), "{line}");
        }
        for text in [
            "[a]\n",
            "name: x\n",
            "services: []\n",
            "services:\n  a: x\n",
            "services: {}\nnetworks: {}\n",
            "services: {}\nvolumes: []\n",
            "services: {}\nsecrets: []\n",
            "services: {}\nsecrets: {pw: {external: false}}\n",
            "services: \"\n",
        ] {
            assert!(stack(text).is_err(), "{text:?}");
        }
    }
}
