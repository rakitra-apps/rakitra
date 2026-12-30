//! Rakitra's secret encryption (ADR 0008, `docs/04-security.md#secrets`).
//!
//! - Env var values are sealed with XChaCha20-Poly1305 under a key derived
//!   with HKDF-SHA256 from a 32-byte master key, and bound by their
//!   associated data to the app and the variable name: a sealed value moved
//!   to another app or name does not open.
//! - A sealed value starts with a version byte and the id of the master key
//!   that sealed it, so keys can be rotated: new values use the newest key,
//!   older ones still open with theirs.
//! - Keys and plaintext live in `secrecy` and `zeroize` wrappers and are
//!   wiped on drop; derived keys are built in place and kept on the heap, so
//!   no move leaves a copy behind. This is best effort: the compiler may
//!   still spill a copy to the stack, which no safe Rust can wipe.
//! - Errors name what went wrong, never a key, value or sealed byte.
//!
//! This crate does no I/O except reading the system's random source.

// Lets the branch coverage job leave test code out (docs/dev/testing.md#coverage).
#![cfg_attr(all(coverage_nightly, test), feature(coverage_attribute))]
// Crypto code never relies on wrapping or overflow (coding-standards).
#![deny(clippy::arithmetic_side_effects)]

mod acme;
mod backup;
mod ca;
mod certificate;
mod database;
mod dns_provider;
mod env;
mod error;
mod fixed;
mod git_token;
mod keyring;
mod server_item;
mod totp;
mod webhook;
mod worker_box;

pub use acme::{MAX_ACME_ACCOUNT_LEN, MAX_SEALED_ACME_ACCOUNT_LEN, MIN_SEALED_ACME_ACCOUNT_LEN};
pub use backup::{
    BACKUP_CHUNK_LEN, BACKUP_HEADER_LEN, BACKUP_TAG_LEN, BackupCipher, MAX_BACKUP_SECRET_LEN,
};
pub use ca::{MAX_CA_KEY_LEN, MAX_SEALED_CA_KEY_LEN, MIN_SEALED_CA_KEY_LEN};
pub use certificate::{
    MAX_CERTIFICATE_KEY_LEN, MAX_SEALED_CERTIFICATE_KEY_LEN, MIN_SEALED_CERTIFICATE_KEY_LEN,
};
pub use database::{
    DATABASE_PASSWORD_LEN, SEALED_DATABASE_PASSWORD_LEN, generate_database_password,
};
pub use dns_provider::{
    MAX_DNS_PROVIDER_LEN, MAX_SEALED_DNS_PROVIDER_LEN, MIN_SEALED_DNS_PROVIDER_LEN,
};
pub use env::{MAX_ENV_VALUE_LEN, MAX_SEALED_LEN, MIN_SEALED_LEN, sealed_key_id};
pub use error::CryptoError;
pub use git_token::{MAX_SEALED_GIT_TOKEN_LEN, MIN_SEALED_GIT_TOKEN_LEN};
pub use keyring::{KeyId, Keyring, MASTER_KEY_LEN, MasterKey};
pub use server_item::{
    MAX_SEALED_SERVER_ITEM_LEN, MAX_SERVER_ITEM_LEN, MIN_SEALED_SERVER_ITEM_LEN,
};
pub use totp::{SEALED_TOTP_LEN, TOTP_SECRET_LEN};
pub use webhook::{SEALED_WEBHOOK_SECRET_LEN, WEBHOOK_SECRET_LEN};
pub use worker_box::{
    BOX_KEY_LEN, MAX_SEALED_BOX_LEN, MIN_SEALED_BOX_LEN, WorkerPublicKey, WorkerSecretKey,
    item_context, secret_context,
};
