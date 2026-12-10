//! Domain types shared by every Rakitra crate.
//!
//! Values that come from outside (HTTP, IPC, the database, the command
//! line) are parsed into these types once, at the boundary, so the rest of
//! the code only ever sees values that are already valid.

// Lets the branch coverage job leave test code out (docs/dev/testing.md#coverage).
#![cfg_attr(all(coverage_nightly, test), feature(coverage_attribute))]

pub mod failpoint;
mod host;
mod id;
mod name;
mod text;

pub use host::{Hostname, ParseHostnameError, ParseWildcardError, WildcardHost};
pub use id::{AuditEventId, ParseIdError, RequestId};
pub use name::{AppName, EnvironmentName, ParseNameError, ProjectName};

// Failpoints are for tests. Test builds keep debug assertions on; a release
// build has them off and stops here.
#[cfg(all(feature = "failpoints", not(debug_assertions)))]
compile_error!("the `failpoints` feature is for tests only and must not be in a release build");
