//! Remotes: the servers the CLI speaks to, and how it reaches them
//! ([ADR 0016]).
//!
//! - [`Address::Local`] is rakitrad's socket on this machine.
//! - [`Address::Ssh`], written `ssh://[user@]host[:port]`, is a server
//!   reached through `ssh <host> rakitra bridge`. Every part is checked
//!   before it goes near `ssh`: the host is a hostname (a single label too,
//!   as an alias from `~/.ssh/config` is), an IPv4 address, or an IPv6
//!   address in `[...]`, so it never starts with `-`; the user follows
//!   Linux's rules for user names; the port is 1 to 65535. Anything else in
//!   the address is refused.
//! - `https://` is refused until the proxy brings TLS (M5).
//!
//! The messages never repeat the refused text: it comes from the person
//! or from the config file.
//!
//! [ADR 0016]: https://github.com/rakitra-apps/rakitra/blob/develop/docs/adr/0016-cli.md#transport

use std::ffi::OsString;
use std::fmt;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::str::FromStr;

/// The remote that always exists: rakitrad's socket on this machine.
pub const LOCAL: &str = "local";

/// The longest remote name.
const MAX_NAME: usize = 63;

/// The longest Linux user name.
const MAX_USER: usize = 32;

/// The longest hostname (RFC 1035, without the dot that ends a fully
/// qualified name).
const MAX_HOST: usize = 253;

/// The longest hostname label.
const MAX_LABEL: usize = 63;

/// What `ssh` runs on the server: always this text, never input.
const BRIDGE: [&str; 2] = ["rakitra", "bridge"];

/// The name of a remote: 1 to 63 lowercase letters, digits, `.`, `_` and
/// `-`, starting with a letter and ending with a letter or digit. Names
/// are typed as `--remote <name>`, so one spelling is one remote.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RemoteName(Box<str>);

impl RemoteName {
    /// The name as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The name of the local remote.
    #[must_use]
    pub fn local() -> Self {
        Self(LOCAL.into())
    }

    /// Whether this is the local remote.
    #[must_use]
    pub fn is_local(&self) -> bool {
        &*self.0 == LOCAL
    }
}

impl std::borrow::Borrow<str> for RemoteName {
    fn borrow(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for RemoteName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for RemoteName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "RemoteName({:?})", self.0)
    }
}

/// The text is not a remote name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidName;

impl fmt::Display for InvalidName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(
            "a remote name has 1 to 63 lowercase letters, digits, ., _ and -, \
             starting with a letter and ending with a letter or digit",
        )
    }
}

impl std::error::Error for InvalidName {}

impl FromStr for RemoteName {
    type Err = InvalidName;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let bytes = text.as_bytes();
        let valid = (1..=MAX_NAME).contains(&bytes.len())
            && bytes.first().is_some_and(u8::is_ascii_lowercase)
            && bytes
                .last()
                .is_some_and(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
            && bytes.iter().all(|&byte| {
                byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"._-".contains(&byte)
            });
        if valid {
            Ok(Self(text.into()))
        } else {
            Err(InvalidName)
        }
    }
}

/// Where a remote is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Address {
    /// rakitrad's socket on this machine.
    Local,
    /// A server reached through `ssh`.
    Ssh(SshAddress),
}

impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Local => f.write_str(LOCAL),
            Self::Ssh(ssh) => ssh.fmt(f),
        }
    }
}

/// Why a text is not an address. The messages never repeat the text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ParseAddressError {
    /// `https://` or `http://`: not until the proxy (M5).
    Https,
    /// Not `local`, and not `ssh://`.
    Scheme,
    /// A path, query or fragment after the host.
    Path,
    /// The user is not a Linux user name.
    User,
    /// The host is not a hostname, an IPv4 address, or an IPv6 address in
    /// `[...]`.
    Host,
    /// The port is not a number from 1 to 65535.
    Port,
}

impl fmt::Display for ParseAddressError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Https => {
                "https:// addresses come with the proxy in a later release; \
                 use ssh://[user@]host[:port] for now"
            }
            Self::Scheme => "an address is `local` or ssh://[user@]host[:port]",
            Self::Path => "an ssh:// address has no path, query or fragment",
            Self::User => {
                "the user of an ssh:// address has 1 to 32 lowercase letters, digits, _ and -, \
                 starting with a letter or _"
            }
            Self::Host => {
                "the host of an ssh:// address is a hostname, an IPv4 address, \
                 or an IPv6 address in [...]"
            }
            Self::Port => "the port of an ssh:// address is a number from 1 to 65535",
        })
    }
}

impl std::error::Error for ParseAddressError {}

impl FromStr for Address {
    type Err = ParseAddressError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        if text == LOCAL {
            return Ok(Self::Local);
        }
        let Some((scheme, rest)) = text.split_once("://") else {
            return Err(ParseAddressError::Scheme);
        };
        match scheme.to_ascii_lowercase().as_str() {
            "ssh" => rest.parse().map(Self::Ssh),
            "https" | "http" => Err(ParseAddressError::Https),
            _ => Err(ParseAddressError::Scheme),
        }
    }
}

/// A server reached through `ssh`: `ssh://[user@]host[:port]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshAddress {
    user: Option<Box<str>>,
    host: Host,
    port: Option<u16>,
}

/// The host of an [`SshAddress`].
#[derive(Debug, Clone, PartialEq, Eq)]
enum Host {
    /// A hostname or an alias from `~/.ssh/config`, in lowercase.
    Name(Box<str>),
    V4(Ipv4Addr),
    V6(Ipv6Addr),
}

impl SshAddress {
    /// The arguments of `ssh` that run the bridge on this server: no
    /// terminal, no X11 or agent forwarding, no forwarding from the
    /// person's `~/.ssh/config`, and the host after `--`.
    #[must_use]
    pub fn ssh_args(&self) -> Vec<OsString> {
        let mut args: Vec<OsString> = ["-T", "-x", "-a", "-o", "ClearAllForwardings=yes"]
            .into_iter()
            .map(OsString::from)
            .collect();
        if let Some(user) = &self.user {
            args.push("-l".into());
            args.push((**user).into());
        }
        if let Some(port) = self.port {
            args.push("-p".into());
            args.push(port.to_string().into());
        }
        args.push("--".into());
        args.push(match &self.host {
            Host::Name(name) => (**name).into(),
            Host::V4(ip) => ip.to_string().into(),
            Host::V6(ip) => ip.to_string().into(),
        });
        args.extend(BRIDGE.map(OsString::from));
        args
    }

    /// The name a remote at this address gets when none is given: its
    /// hostname, when that is a valid name and not `local`.
    #[must_use]
    pub fn default_name(&self) -> Option<RemoteName> {
        match &self.host {
            Host::Name(name) => name
                .parse()
                .ok()
                .filter(|name: &RemoteName| !name.is_local()),
            Host::V4(_) | Host::V6(_) => None,
        }
    }
}

impl fmt::Display for SshAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ssh://")?;
        if let Some(user) = &self.user {
            write!(f, "{user}@")?;
        }
        match &self.host {
            Host::Name(name) => f.write_str(name)?,
            Host::V4(ip) => write!(f, "{ip}")?,
            Host::V6(ip) => write!(f, "[{ip}]")?,
        }
        if let Some(port) = self.port {
            write!(f, ":{port}")?;
        }
        Ok(())
    }
}

impl FromStr for SshAddress {
    type Err = ParseAddressError;

    /// Parses what follows `ssh://`.
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        if text.contains(['/', '?', '#']) {
            return Err(ParseAddressError::Path);
        }
        let (user, rest) = match text.split_once('@') {
            Some((user, rest)) => (Some(parse_user(user)?), rest),
            None => (None, text),
        };
        let (host, port) = if let Some(bracketed) = rest.strip_prefix('[') {
            let (ip, after) = bracketed.split_once(']').ok_or(ParseAddressError::Host)?;
            let ip = ip.parse().map_err(|_| ParseAddressError::Host)?;
            let port = match after {
                "" => None,
                after => Some(after.strip_prefix(':').ok_or(ParseAddressError::Host)?),
            };
            (Host::V6(ip), port)
        } else {
            let (host, port) = match rest.split_once(':') {
                Some((host, port)) => (host, Some(port)),
                None => (rest, None),
            };
            (parse_host(host)?, port)
        };
        let port = port.map(parse_port).transpose()?;
        Ok(Self { user, host, port })
    }
}

/// A Linux user name: 1 to 32 lowercase letters, digits, `_` and `-`,
/// starting with a letter or `_`.
fn parse_user(text: &str) -> Result<Box<str>, ParseAddressError> {
    let bytes = text.as_bytes();
    let valid = (1..=MAX_USER).contains(&bytes.len())
        && bytes
            .first()
            .is_some_and(|&byte| byte.is_ascii_lowercase() || byte == b'_')
        && bytes.iter().all(|&byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"_-".contains(&byte)
        });
    if valid {
        Ok(text.into())
    } else {
        Err(ParseAddressError::User)
    }
}

/// A hostname, in lowercase, or an IPv4 address. Labels have 1 to 63
/// letters, digits, `_` and `-`, not starting or ending with `-`; a name
/// whose last label is all digits must be an IPv4 address.
fn parse_host(text: &str) -> Result<Host, ParseAddressError> {
    if text.is_empty() || text.len() > MAX_HOST {
        return Err(ParseAddressError::Host);
    }
    let name = text.to_ascii_lowercase();
    let mut last = "";
    for label in name.split('.') {
        let bytes = label.as_bytes();
        let valid = (1..=MAX_LABEL).contains(&bytes.len())
            && bytes.first() != Some(&b'-')
            && bytes.last() != Some(&b'-')
            && bytes.iter().all(|&byte| {
                byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"_-".contains(&byte)
            });
        if !valid {
            return Err(ParseAddressError::Host);
        }
        last = label;
    }
    if last.bytes().all(|byte| byte.is_ascii_digit()) {
        return name
            .parse()
            .map(Host::V4)
            .map_err(|_| ParseAddressError::Host);
    }
    Ok(Host::Name(name.into_boxed_str()))
}

/// A port from 1 to 65535, in digits only.
fn parse_port(text: &str) -> Result<u16, ParseAddressError> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(ParseAddressError::Port);
    }
    text.parse()
        .ok()
        .filter(|&port| port != 0)
        .ok_or(ParseAddressError::Port)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
