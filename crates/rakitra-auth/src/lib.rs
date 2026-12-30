//! Rakitra's sign-in primitives (step 2.1, `docs/04-security.md`).
//!
//! - Passwords are hashed with Argon2id, m = 12 MiB, t = 3, p = 1 (owner
//!   decision 2026-12-11), into a versioned 49-byte [`PasswordHash`]: the
//!   version names the parameters, so a stored hash can never ask for more
//!   memory than this crate allows.
//! - TOTP follows RFC 6238 with HMAC-SHA1, 6 digits and 30-second steps,
//!   taking one step either side of now and never the same step twice.
//! - Recovery codes are 80 random bits each, shown once and stored as
//!   SHA-256 hashes; each opens a single sign-in.
//! - Sessions are named by 256 random bits; only a labelled SHA-256 of the
//!   token is stored, and the CSRF token is derived from it under another
//!   label.
//! - Webhook secrets are 256 random bits, shown once as `rkh1_` and hex;
//!   GitHub signatures (HMAC-SHA256) and GitLab tokens are checked against
//!   that text.
//! - Every comparison of a guess against a secret is constant-time.
//! - Secrets live in `secrecy` and `zeroize` wrappers; errors name what
//!   went wrong, never a password, code or secret.
//!
//! This crate does no I/O except reading the system's random source. Hashing
//! a password takes 12 MiB and a noticeable time: one hash runs at a time
//! in the whole process, at most 8 calls are let in at once, the running
//! one included ([`AuthError::Busy`] beyond that), and callers run it off
//! the async runtime.

// Lets the branch coverage job leave test code out (docs/dev/testing.md#coverage).
#![cfg_attr(all(coverage_nightly, test), feature(coverage_attribute))]
// Security code never relies on wrapping or overflow (coding-standards).
#![deny(clippy::arithmetic_side_effects)]

// Linked only to turn on blake2's zeroize feature for argon2.
use blake2 as _;

mod api_token;
mod base32;
mod error;
mod password;
mod random;
mod recovery;
mod session;
mod totp;
mod webhook;

pub use api_token::{API_TOKEN_PREFIX, ApiToken};
pub use error::AuthError;
pub use password::{
    MAX_PASSWORD_LEN, MIN_PASSWORD_LEN, NewPassword, PASSWORD_HASH_LEN, PasswordHash,
};
pub use recovery::{RECOVERY_CODE_COUNT, RecoveryCode, RecoveryHash, generate_recovery_codes};
pub use session::{
    CSRF_TOKEN_PREFIX, SESSION_TOKEN_LEN, SESSION_TOKEN_PREFIX, SessionToken, SessionTokenHash,
};
pub use totp::{TOTP_DIGITS, TOTP_SECRET_LEN, TOTP_STEP_SECS, TotpCode, TotpSecret};
pub use webhook::{WEBHOOK_SECRET_LEN, WEBHOOK_SECRET_PREFIX, WebhookSecret};
