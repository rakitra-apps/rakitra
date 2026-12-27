//! The names of Rakitra's own secrets and configs (ADR 0052).

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::ServerId;

/// What a server item is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServerItemKind {
    /// Written and never read back.
    Secret,
    /// May be read.
    Config,
}

impl ServerItemKind {
    /// The word for it, in paths, the database and sealed data.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Secret => "secret",
            Self::Config => "config",
        }
    }
}

/// A text that does not name a secret or a config.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error(
    "a name is 1 to 63 lowercase letters, digits, `.`, `-` and `_`, starting with a letter or digit"
)]
pub struct ParseServerItemError;

/// The name of a secret or config. It becomes a file name, so it holds no
/// `/` and does not start with a dot.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ServerItemName(Box<str>);

impl ServerItemName {
    /// The most bytes a name may have.
    pub const MAX_LEN: usize = 63;

    /// The name as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for ServerItemName {
    type Err = ParseServerItemError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let plain = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
        let fits = text.len() <= Self::MAX_LEN
            && text.bytes().next().is_some_and(plain)
            && text
                .bytes()
                .all(|byte| plain(byte) || matches!(byte, b'.' | b'-' | b'_'));
        fits.then(|| Self(text.into())).ok_or(ParseServerItemError)
    }
}

impl TryFrom<String> for ServerItemName {
    type Error = ParseServerItemError;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        text.parse()
    }
}

impl From<ServerItemName> for String {
    fn from(name: ServerItemName) -> Self {
        name.0.into()
    }
}

impl fmt::Display for ServerItemName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Which secret or config of which server: what a sealed value is bound to.
/// Its text is `<server id>/<kind>/<name>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerItem {
    /// The server.
    pub server: ServerId,
    /// Secret or config.
    pub kind: ServerItemKind,
    /// Its name.
    pub name: ServerItemName,
}

impl fmt::Display for ServerItem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}/{}", self.server, self.kind.as_str(), self.name)
    }
}

impl FromStr for ServerItem {
    type Err = ParseServerItemError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let mut parts = text.splitn(3, '/');
        let (Some(server), Some(kind), Some(name)) = (parts.next(), parts.next(), parts.next())
        else {
            return Err(ParseServerItemError);
        };
        let kind = match kind {
            "secret" => ServerItemKind::Secret,
            "config" => ServerItemKind::Config,
            _ => return Err(ParseServerItemError),
        };
        Ok(Self {
            server: server.parse().map_err(|_| ParseServerItemError)?,
            kind,
            name: name.parse()?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{ServerItem, ServerItemKind, ServerItemName};

    #[test]
    fn a_name_is_a_plain_file_name() {
        for good in ["a", "0", "db.password", "tls_key-2", &"a".repeat(63)] {
            assert!(good.parse::<ServerItemName>().is_ok(), "{good}");
        }
        for bad in [
            "",
            ".",
            "..",
            ".env",
            "-x",
            "_x",
            "a/b",
            "A",
            "a b",
            "a\0",
            "é",
            &"a".repeat(64),
        ] {
            assert!(bad.parse::<ServerItemName>().is_err(), "{bad:?}");
        }
    }

    #[test]
    fn an_item_reads_back_from_its_text() {
        let text = "01890a5d-ac96-774b-bcce-b302099a8057/config/nginx.conf";
        let item: ServerItem = text.parse().unwrap();
        assert_eq!(item.kind, ServerItemKind::Config);
        assert_eq!(item.to_string(), text);
    }

    #[test]
    fn a_broken_item_is_refused() {
        let id = "01890a5d-ac96-774b-bcce-b302099a8057";
        for bad in [
            String::new(),
            id.to_owned(),
            format!("{id}/secret"),
            format!("{id}/other/a"),
            format!("{id}/secret/a/b"),
            "x/secret/a".to_owned(),
        ] {
            assert!(bad.parse::<ServerItem>().is_err(), "{bad:?}");
        }
    }
}
