//! What the HTTP API providers share: parsing of the setup, the mapping of
//! answers to [`DnsError`], and the names they write (ADR 0042).
//!
//! No sandbox account was available, so the recorded exchanges in the tests
//! are written by hand from each provider's API documentation. They pin what
//! rakitra sends and how it reads an answer; they do not prove the provider
//! still answers that way (docs/dev/testing.md).

pub(crate) mod cloudflare;
pub(crate) mod desec;
pub(crate) mod digitalocean;
pub(crate) mod gcloud;
pub(crate) mod hetzner;
pub(crate) mod linode;
pub(crate) mod route53;
pub(crate) mod vultr;

use serde_json::Value;
use zeroize::Zeroizing;

use crate::http::{error_for, transport_error};
use crate::{BuildError, DnsError, Http, HttpRequest, HttpResponse, RecordName, ZoneName};

/// The TTL of a challenge record, in seconds.
pub(crate) const TTL: u32 = 60;

pub(crate) fn invalid(what: &str) -> BuildError {
    BuildError::Invalid(what.to_owned())
}

/// Checks that `config` is an empty JSON object (or blank).
pub(crate) fn no_config(config: &str) -> Result<(), BuildError> {
    if config.trim().is_empty() {
        return Ok(());
    }
    // Only an object: serde would take `[]` for a struct without fields.
    match serde_json::from_str::<serde_json::Value>(config) {
        Ok(serde_json::Value::Object(fields)) if fields.is_empty() => Ok(()),
        _ => Err(invalid("the config is not valid: this kind takes none")),
    }
}

/// A token: 8 to 4096 printable ASCII bytes, no space.
pub(crate) fn token(credentials: &str) -> Result<Zeroizing<String>, BuildError> {
    let text = credentials.trim();
    let fits = (8..=4096).contains(&text.len()) && text.bytes().all(|b| (0x21..=0x7e).contains(&b));
    if fits {
        Ok(Zeroizing::new(text.to_owned()))
    } else {
        Err(invalid("the credentials: a token of printable characters"))
    }
}

/// `name` relative to `zone`: `_acme-challenge` for
/// `_acme-challenge.example.com` in `example.com`, `@` for the zone itself.
pub(crate) fn relative(zone: &ZoneName, name: &RecordName) -> String {
    name.as_str()
        .strip_suffix(zone.as_str())
        .map(|rest| rest.trim_end_matches('.'))
        .filter(|rest| !rest.is_empty())
        .map_or_else(|| "@".to_owned(), str::to_owned)
}

/// A TXT value as zone files write it.
pub(crate) fn quoted(value: &str) -> String {
    format!("\"{value}\"")
}

/// Sends `request`, and returns the answer when its status is 2xx.
pub(crate) async fn send(http: &dyn Http, request: HttpRequest) -> Result<HttpResponse, DnsError> {
    let response = http.call(request).await.map_err(transport_error)?;
    if (200..300).contains(&response.status) {
        Ok(response)
    } else {
        Err(error_for(response.status))
    }
}

/// [`send`] and read the body as JSON.
pub(crate) async fn send_json(http: &dyn Http, request: HttpRequest) -> Result<Value, DnsError> {
    send(http, request)
        .await?
        .json()
        .ok_or(DnsError::Unavailable)
}

/// A delete: a record that is already gone (404) is a success.
pub(crate) async fn send_delete(http: &dyn Http, request: HttpRequest) -> Result<(), DnsError> {
    let response = http.call(request).await.map_err(transport_error)?;
    match response.status {
        200..=299 | 404 => Ok(()),
        status => Err(error_for(status)),
    }
}

/// The zones named by `key` of every object in the array `list`.
pub(crate) fn zone_names(list: &Value, key: &str) -> Vec<ZoneName> {
    let mut zones: Vec<ZoneName> = list
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| item.get(key)?.as_str())
        .filter_map(|name| ZoneName::parse(name.trim_end_matches('.')).ok())
        .collect();
    zones.sort_by(|a, b| a.as_str().cmp(b.as_str()));
    zones.dedup();
    zones
}

/// A text field of `value`, as long as it is a plain id: it goes into a path.
pub(crate) fn id_of(value: &Value) -> Result<String, DnsError> {
    let text = match value {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        _ => return Err(DnsError::Unavailable),
    };
    let plain = !text.is_empty()
        && text.len() <= 128
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
    if plain {
        Ok(text)
    } else {
        Err(DnsError::Unavailable)
    }
}

/// Splits a handle made as `format!("{a}/{b}")`.
pub(crate) fn split_handle(handle: &str) -> Result<(&str, &str), DnsError> {
    handle.split_once('/').ok_or(DnsError::Rejected)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    fn zone() -> ZoneName {
        ZoneName::parse("example.com").unwrap()
    }

    #[test]
    fn names_are_relative_to_their_zone() {
        let name = RecordName::challenge("example.com").unwrap();
        assert_eq!(relative(&zone(), &name), "_acme-challenge");
        let deep = RecordName::challenge("a.b.example.com").unwrap();
        assert_eq!(relative(&zone(), &deep), "_acme-challenge.a.b");
        let apex = RecordName::parse("example.com").unwrap();
        assert_eq!(relative(&zone(), &apex), "@");
    }

    #[test]
    fn a_token_is_printable_and_not_tiny() {
        assert!(token("abcd1234").is_ok());
        assert!(token("  abcd1234\n").is_ok());
        assert!(token("short").is_err());
        assert!(token("has space inside").is_err());
        assert!(token("tab\tbed12345").is_err());
        assert!(token(&"a".repeat(4097)).is_err());
        assert!(!token("tiny").unwrap_err().to_string().contains("tiny"));
    }

    #[test]
    fn only_an_empty_config_is_accepted() {
        assert!(no_config("").is_ok());
        assert!(no_config("{}").is_ok());
        assert!(no_config(r#"{"a":1}"#).is_err());
        assert!(no_config("[]").is_err());
    }

    #[test]
    fn zone_lists_skip_what_is_not_a_zone() {
        let list = serde_json::json!([
            {"name": "b.example"}, {"name": "a.example."}, {"name": "com"},
            {"name": "bad zone"}, {"other": "x.example"}, {"name": 5}, {"name": "b.example"}
        ]);
        let names: Vec<_> = zone_names(&list, "name")
            .iter()
            .map(|z| z.as_str().to_owned())
            .collect();
        assert_eq!(names, ["a.example", "b.example"]);
        assert!(
            zone_names(&Value::Null, "name").is_empty(),
            "{:?}",
            zone_names(&Value::Null, "name")
        );
    }

    #[test]
    fn ids_are_plain_or_refused() {
        assert_eq!(id_of(&serde_json::json!("ab-1_2.3")).unwrap(), "ab-1_2.3");
        assert_eq!(id_of(&serde_json::json!(42)).unwrap(), "42");
        for bad in [
            serde_json::json!(""),
            serde_json::json!("../x"),
            serde_json::json!("a/b"),
            serde_json::json!("a?b"),
            serde_json::json!("a".repeat(129)),
            serde_json::json!(null),
            serde_json::json!(["a"]),
        ] {
            assert_eq!(id_of(&bad), Err(DnsError::Unavailable), "{bad}");
        }
    }

    #[test]
    fn a_handle_has_two_parts() {
        assert_eq!(split_handle("a/b").unwrap(), ("a", "b"));
        assert_eq!(split_handle("ab"), Err(DnsError::Rejected));
    }

    #[test]
    fn values_are_quoted() {
        assert_eq!(quoted("abc"), "\"abc\"");
    }
}
