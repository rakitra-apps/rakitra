//! Builds Rakitra apps (ADR 0012).
//!
//! - [`detect`] reads a source, and its `rakitra.toml` when it has one
//!   (ADR 0013), and makes a [`Plan`]: what kind of project it
//!   is, which pinned [`Toolchain`] it needs, the typed build [`Step`]s and
//!   how to start what they build.
//! - [`Toolchains`] installs a pinned toolchain under
//!   `/srv/rakitra/toolchains`, downloaded with the system's [`Curl`] and
//!   checked against its pinned SHA-256 before it is extracted.
//! - [`extract_tar_gz`] extracts archives that may be hostile: toolchains
//!   now, uploaded artifacts from step 3.5.
//! - [`copy_release`] copies a finished build, made by the app's user, into
//!   a release directory `rakitrad` owns.
//!
//! The steps themselves run in `rakitra-helper`, as the app's user in a
//! transient systemd unit (step 3.4b): nothing here runs user code.

// Lets the branch coverage job leave test code out (docs/dev/testing.md#coverage).
#![cfg_attr(all(coverage_nightly, test), feature(coverage_attribute))]
// It reads hostile archives and counts their bytes: no arithmetic may wrap.
#![deny(clippy::arithmetic_side_effects)]

mod archive;
mod compose;
mod config;
mod copy;
mod detect;
mod fetch;
mod node_range;
mod store;
mod toolchain;
mod tree;

/// A value written in this crate, such as `.rakitra/app`, parsed into its
/// type: it is valid, so failing is a bug here.
fn fixed<T: std::str::FromStr>(text: &str) -> T {
    match text.parse() {
        Ok(value) => value,
        Err(_) => unreachable!("values written in rakitra-build are valid"),
    }
}

pub use archive::{ArchiveError, Extract, Extracted, Symlinks, extract_tar_gz};
pub use compose::{
    ComposeError, ImageSource, StackPort, StackRestart, StackService, compose, stack,
};
pub use copy::{Copied, CopyError, CopyLimits, copy_release};
pub use detect::{
    DetectError, GO_OUTPUT, Plan, Program, ProjectKind, Start, Step, detect, dockerfile,
};
pub use fetch::{CURL, Curl, FetchError};
pub use store::{TOOLCHAINS_DIR, ToolchainError, Toolchains};
pub use toolchain::{Arch, Artifact, Toolchain, ToolchainKind, Version};
