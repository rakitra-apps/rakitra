//! Domain types shared by every Rakitra crate.
//!
//! Values that come from outside (HTTP, IPC, the database, the command
//! line) are parsed into these types once, at the boundary, so the rest of
//! the code only ever sees values that are already valid.

// Lets the branch coverage job leave test code out (docs/dev/testing.md#coverage).
#![cfg_attr(all(coverage_nightly, test), feature(coverage_attribute))]

mod id;

pub use id::{AuditEventId, ParseIdError, RequestId};
