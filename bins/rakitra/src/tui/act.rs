//! A change asked of rakitrad. It is a value, so that it can be asked
//! about first and sent again after sudo mode.

use rakitra_client::{Client, Error};
use serde::Serialize;
use serde_json::Value;

use super::screen::Page;

#[derive(Debug, Clone)]
pub(super) enum Verb {
    Post(Value),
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

impl Action {
    pub(super) fn post(
        path: String,
        body: &impl Serialize,
        done: String,
    ) -> Result<Self, serde_json::Error> {
        Ok(Self {
            path,
            verb: Verb::Post(serde_json::to_value(body)?),
            done,
            then: None,
            reauthed: false,
        })
    }

    pub(super) async fn send(&self, client: &mut Client) -> Result<(), Error> {
        match &self.verb {
            Verb::Post(body) => client.post_done(&self.path, body).await,
        }
    }
}
