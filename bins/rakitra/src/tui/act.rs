//! A change asked of rakitrad. It is a value, so that it can be asked
//! about first and sent again after sudo mode.

use rakitra_api::{EnvValue, EnvValueRequest, Secret, ServerConfigValue, ServerItemValueRequest};
use rakitra_client::{Client, Error};
use secrecy::{ExposeSecret, SecretString};
use serde::Serialize;
use serde_json::Value;
use zeroize::Zeroizing;

use super::screen::Page;

#[derive(Debug, Clone)]
pub(super) enum Verb {
    Post(Value),
    PostEmpty,
    Put(Value),
    /// `{"value": ...}`, built only as it is sent.
    PutValue(SecretString),
    /// The same for a secret or config of a server.
    PutItem(SecretString),
    /// Read a config and show it.
    RevealConfig(String),
    Delete,
    /// Read an env var and show it.
    Reveal(String),
}

#[derive(Debug, Clone)]
pub(super) struct Action {
    pub(super) path: String,
    pub(super) verb: Verb,
    /// What to say once it is done.
    pub(super) done: String,
    /// The page to show then, instead of the one it was asked from.
    pub(super) then: Option<Page>,
    /// Whether sudo mode was already re-entered for it.
    pub(super) reauthed: bool,
}

/// A value to show until a key is pressed.
pub(super) struct Shown {
    pub(super) title: String,
    pub(super) text: Zeroizing<String>,
}

impl Action {
    pub(super) const fn new(verb: Verb, path: String, done: String) -> Self {
        Self {
            path,
            verb,
            done,
            then: None,
            reauthed: false,
        }
    }

    pub(super) fn post(
        path: String,
        body: &impl Serialize,
        done: String,
    ) -> Result<Self, serde_json::Error> {
        Ok(Self::new(
            Verb::Post(serde_json::to_value(body)?),
            path,
            done,
        ))
    }

    pub(super) fn put(
        path: String,
        body: &impl Serialize,
        done: String,
    ) -> Result<Self, serde_json::Error> {
        Ok(Self::new(
            Verb::Put(serde_json::to_value(body)?),
            path,
            done,
        ))
    }

    pub(super) async fn send(&self, client: &mut Client) -> Result<Option<Shown>, Error> {
        match &self.verb {
            Verb::Post(body) => client.post_done(&self.path, body).await?,
            Verb::PostEmpty => client.post_empty_done(&self.path).await?,
            Verb::Put(body) => client.put(&self.path, body).await?,
            Verb::PutValue(value) => {
                let body = EnvValueRequest {
                    value: Secret::new(value.expose_secret().to_owned()),
                };
                client.put(&self.path, &body).await?;
            }
            Verb::PutItem(value) => {
                let body = ServerItemValueRequest {
                    value: Secret::new(value.expose_secret().to_owned()),
                };
                client.put(&self.path, &body).await?;
            }
            Verb::Delete => client.delete(&self.path).await?,
            Verb::RevealConfig(title) => {
                let shown: ServerConfigValue = client.get(&self.path).await?;
                return Ok(Some(Shown {
                    title: title.clone(),
                    text: Zeroizing::new(shown.value),
                }));
            }
            Verb::Reveal(title) => {
                let shown: EnvValue = client.get(&self.path).await?;
                return Ok(Some(Shown {
                    title: title.clone(),
                    text: Zeroizing::new(shown.value.expose()),
                }));
            }
        }
        Ok(None)
    }
}
