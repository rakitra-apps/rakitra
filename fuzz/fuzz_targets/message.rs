//! A message type shaped like the real ones: unit and struct variants,
//! optional, nested and repeated fields, strings and numbers.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Message {
    Ping,
    WriteUnit {
        name: String,
        #[serde(deserialize_with = "Option::deserialize")]
        memory: Option<u64>,
        args: Vec<String>,
        limits: Limits,
    },
    Count(u64),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    pub cpu: u16,
    pub tasks: u32,
}
