//! Where backups go (ADR 0063): an S3 compatible storage, parsed once.

use std::fmt;
use std::net::Ipv4Addr;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::Hostname;
use crate::text::decimal;

/// The hours between two backups of a schedule: at least one, at most 30
/// days.
pub const BACKUP_INTERVAL_HOURS: std::ops::RangeInclusive<u32> = 1..=720;

/// The backups a schedule may keep.
pub const BACKUP_KEEP: std::ops::RangeInclusive<u32> = 1..=365;

/// A value of the backup storage that does not parse.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ParseBackupError {
    /// The endpoint.
    #[error("an endpoint is https://host or https://host:port, without a path")]
    Endpoint,
    /// The region.
    #[error("a region is 1 to 64 lowercase letters, digits and hyphens")]
    Region,
    /// The bucket.
    #[error(
        "a bucket is 3 to 63 lowercase letters, digits, dots and hyphens, and starts and ends \
         with a letter or digit"
    )]
    Bucket,
    /// The prefix.
    #[error(
        "a prefix is at most 256 bytes: parts of letters, digits, `.`, `_` and `-` joined by `/`, \
         none of them `.` or `..`"
    )]
    Prefix,
    /// The access key id.
    #[error("an access key id is 1 to 128 visible characters without `/` and `,`")]
    AccessKey,
}

/// A newtype of a string that `$valid` accepts.
macro_rules! text_value {
    ($(#[$doc:meta])* $name:ident, $error:ident, $valid:expr) => {
        $(#[$doc])*
        #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(try_from = "String", into = "String")]
        pub struct $name(String);

        impl $name {
            /// The text.
            #[must_use]
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl FromStr for $name {
            type Err = ParseBackupError;

            fn from_str(text: &str) -> Result<Self, Self::Err> {
                let valid: fn(&str) -> bool = $valid;
                if valid(text) {
                    Ok(Self(text.to_owned()))
                } else {
                    Err(ParseBackupError::$error)
                }
            }
        }

        impl TryFrom<String> for $name {
            type Error = ParseBackupError;

            fn try_from(text: String) -> Result<Self, Self::Error> {
                text.parse()
            }
        }

        impl From<$name> for String {
            fn from(value: $name) -> Self {
                value.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
    };
}

text_value!(
    /// The region requests are signed for, such as `us-east-1` or `auto`.
    BackupRegion,
    Region,
    |text| {
        (1..=64).contains(&text.len())
            && text
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
    }
);

text_value!(
    /// The bucket backups go to.
    BackupBucket,
    Bucket,
    |text| {
        let edge = |byte: Option<u8>| {
            byte.is_some_and(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        };
        (3..=63).contains(&text.len())
            && edge(text.bytes().next())
            && edge(text.bytes().next_back())
            && text.bytes().all(|byte| {
                byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'-')
            })
    }
);

text_value!(
    /// What the names of the objects start with, before a `/`; may be empty.
    BackupPrefix,
    Prefix,
    |text| {
        text.is_empty()
            || (text.len() <= 256
                && text.split('/').all(|part| {
                    !matches!(part, "" | "." | "..")
                        && part.bytes().all(|byte| {
                            byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-')
                        })
                }))
    }
);

text_value!(
    /// The id of the key that signs requests; the secret is kept apart.
    AccessKeyId,
    AccessKey,
    |text| {
        (1..=128).contains(&text.len())
            && text
                .bytes()
                .all(|byte| byte.is_ascii_graphic() && !matches!(byte, b'/' | b','))
    }
);

/// The HTTPS address of a storage. Plain HTTP is not accepted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct S3Endpoint {
    host: String,
    port: u16,
}

impl S3Endpoint {
    /// The host name or IPv4 address.
    #[must_use]
    pub fn host(&self) -> &str {
        &self.host
    }

    /// The port.
    #[must_use]
    pub const fn port(&self) -> u16 {
        self.port
    }

    /// The host as the `Host` header has it: with the port unless it is 443.
    #[must_use]
    pub fn authority(&self) -> String {
        if self.port == 443 {
            self.host.clone()
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }
}

impl FromStr for S3Endpoint {
    type Err = ParseBackupError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let rest = text
            .strip_prefix("https://")
            .ok_or(ParseBackupError::Endpoint)?;
        let rest = rest.strip_suffix('/').unwrap_or(rest);
        let (host, port) = match rest.split_once(':') {
            Some((host, port)) => {
                let port = decimal(port)
                    .ok()
                    .and_then(|port| u16::try_from(port).ok())
                    .filter(|port| *port > 0)
                    .ok_or(ParseBackupError::Endpoint)?;
                (host, port)
            }
            None => (rest, 443),
        };
        if host.parse::<Ipv4Addr>().is_err() && host.parse::<Hostname>().is_err() {
            return Err(ParseBackupError::Endpoint);
        }
        Ok(Self {
            host: host.to_owned(),
            port,
        })
    }
}

impl TryFrom<String> for S3Endpoint {
    type Error = ParseBackupError;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        text.parse()
    }
}

impl From<S3Endpoint> for String {
    fn from(endpoint: S3Endpoint) -> Self {
        endpoint.to_string()
    }
}

impl fmt::Display for S3Endpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "https://{}", self.authority())
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn an_endpoint_is_https_without_a_path() {
        for text in [
            "https://s3.example.com",
            "https://s3.example.com/",
            "https://192.0.2.1:9000",
        ] {
            assert!(text.parse::<S3Endpoint>().is_ok(), "{text}");
        }
        for text in [
            "",
            "http://s3.example.com",
            "https://",
            "https://s3.example.com/bucket",
            "https://user@s3.example.com",
            "https://s3.example.com:0",
            "https://s3.example.com:65536",
            "https://s3.example.com?x",
        ] {
            assert!(text.parse::<S3Endpoint>().is_err(), "{text}");
        }
        let custom: S3Endpoint = "https://s3.example.com:9000".parse().unwrap();
        assert_eq!(custom.authority(), "s3.example.com:9000");
    }

    #[test]
    fn a_prefix_cannot_climb() {
        for text in ["", "rakitra", "a/b.c/d_e-f"] {
            assert!(text.parse::<BackupPrefix>().is_ok(), "{text}");
        }
        for text in ["/a", "a/", "a//b", "a/../b", ".", "a b", "a%2e"] {
            assert!(text.parse::<BackupPrefix>().is_err(), "{text}");
        }
        assert!("a".repeat(257).parse::<BackupPrefix>().is_err());
    }

    #[test]
    fn a_bucket_region_and_access_key_keep_their_rules() {
        assert!("my-bucket.1".parse::<BackupBucket>().is_ok());
        for text in ["ab", "-abc", "abc.", "Abc", "a/b"] {
            assert!(text.parse::<BackupBucket>().is_err(), "{text}");
        }
        assert!("auto".parse::<BackupRegion>().is_ok());
        assert!("US".parse::<BackupRegion>().is_err());
        assert!("AKIAEXAMPLE".parse::<AccessKeyId>().is_ok());
        for text in ["", "a/b", "a,b", "a b", "a\n"] {
            assert!(text.parse::<AccessKeyId>().is_err(), "{text}");
        }
    }
}
