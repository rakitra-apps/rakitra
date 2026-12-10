//! Rakitra's SQLite store (`docs/08-data.md`, ADR 0003).
//!
//! - The data directory is `0700` and the database file `0600` from the
//!   moment they exist; links are never followed.
//! - One writer thread takes work from a bounded channel; reads run on a
//!   few read-only connections. WAL lets them run side by side.
//! - Every connection is hardened: defensive mode, no double-quoted string
//!   literals, `trusted_schema=OFF`, a busy timeout.
//! - The schema comes from forward-only migrations embedded in the binary.
//! - `audit_log` is append-only, enforced by triggers in the database.
//! - SQL is a fixed set of statements with bound parameters only.

// Lets the branch coverage job leave test code out (docs/dev/testing.md#coverage).
#![cfg_attr(all(coverage_nightly, test), feature(coverage_attribute))]

mod connection;
mod database;
mod error;
mod files;
mod migrate;
mod model;
#[cfg(test)]
mod schema_tests;
mod sql;

pub use database::{Database, MAX_AUDIT_PAGE};
pub use error::DbError;
pub use migrate::SCHEMA_VERSION;
pub use model::{
    AuditEvent, MAX_AUDIT_TEXT_LEN, MAX_SETTING_KEY_LEN, MAX_SETTING_VALUE_LEN, NewAuditEvent,
    SettingKey,
};
