//! Giving up root: the app's user and group, and no capabilities (ADR 0039).
//!
//! The order matters. The bounding set can only be changed while root still
//! holds `CAP_SETPCAP`, and the IDs only while it holds `CAP_SETUID` and
//! `CAP_SETGID`; the capabilities go with the change to a non-root UID.

use std::io;

use rustix::process::{Gid, Uid};
use rustix::thread::{self, CapabilitySet};

use crate::passwd::Account;

/// Why the identity was not changed.
#[derive(Debug, thiserror::Error)]
pub enum IdentityError {
    /// A system call failed.
    #[error("{what}: {source}")]
    Call {
        /// What was being done.
        what: &'static str,
        /// What the system said.
        source: io::Error,
    },
    /// The process still has what it should have given up.
    #[error("after dropping privileges, {0}")]
    StillPrivileged(&'static str),
}

fn call<T>(
    what: &'static str,
    result: Result<T, impl Into<io::Error>>,
) -> Result<T, IdentityError> {
    result.map_err(|source| IdentityError::Call {
        what,
        source: source.into(),
    })
}

/// Becomes `account`: `no_new_privs`, an empty bounding set, no
/// supplementary groups, the account's GID and UID (real, effective, and
/// saved), and no ambient capabilities. Then it checks that root and every
/// capability are really gone.
///
/// # Errors
///
/// An [`IdentityError`] for a failed call, or for anything left over.
pub fn drop_privileges(account: &Account) -> Result<(), IdentityError> {
    let gid = Gid::from_raw(account.gid);
    let uid = Uid::from_raw(account.uid);
    let steps: [(&'static str, &dyn Fn() -> rustix::io::Result<()>); 6] = [
        ("setting no_new_privs", &|| thread::set_no_new_privs(true)),
        (
            "dropping a capability from the bounding set",
            &drop_bounding,
        ),
        ("clearing supplementary groups", &|| {
            thread::set_thread_groups(&[])
        }),
        ("setting the group", &|| {
            thread::set_thread_res_gid(gid, gid, gid)
        }),
        ("setting the user", &|| {
            thread::set_thread_res_uid(uid, uid, uid)
        }),
        ("clearing ambient capabilities", &|| {
            thread::clear_ambient_capability_set()
        }),
    ];
    for (what, step) in steps {
        call(what, step())?;
    }
    verify(uid)
}

/// What `newuidmap` and `newgidmap`, which are setuid, need to map a
/// rootless container's users, as in the systemd sandbox of `podman`.
const PODMAN_BOUNDING: CapabilitySet = CapabilitySet::SETUID
    .union(CapabilitySet::SETGID)
    .union(CapabilitySet::SYS_ADMIN)
    .union(CapabilitySet::DAC_OVERRIDE);

/// Becomes `account` to run rootless `podman` (ADR 0045). Unlike
/// [`drop_privileges`] it leaves `no_new_privs` off, without which the user
/// namespace could not be mapped, and keeps [`PODMAN_BOUNDING`] in the
/// bounding set. The process itself has no capability left.
///
/// # Errors
///
/// An [`IdentityError`] for a failed call, or for anything left over.
pub fn drop_to_podman_user(account: &Account) -> Result<(), IdentityError> {
    let gid = Gid::from_raw(account.gid);
    let uid = Uid::from_raw(account.uid);
    let steps: [(&'static str, &dyn Fn() -> rustix::io::Result<()>); 5] = [
        ("dropping a capability from the bounding set", &|| {
            drop_bounding_except(PODMAN_BOUNDING)
        }),
        ("clearing supplementary groups", &|| {
            thread::set_thread_groups(&[])
        }),
        ("setting the group", &|| {
            thread::set_thread_res_gid(gid, gid, gid)
        }),
        ("setting the user", &|| {
            thread::set_thread_res_uid(uid, uid, uid)
        }),
        ("clearing ambient capabilities", &|| {
            thread::clear_ambient_capability_set()
        }),
    ];
    for (what, step) in steps {
        call(what, step())?;
    }
    verify(uid)
}

/// Empties the bounding set.
fn drop_bounding() -> rustix::io::Result<()> {
    drop_bounding_except(CapabilitySet::empty())
}

/// Removes from the bounding set every capability not in `keep`.
fn drop_bounding_except(keep: CapabilitySet) -> rustix::io::Result<()> {
    for capability in CapabilitySet::all().difference(keep).iter() {
        // A capability the kernel does not know is an error here: skipped.
        if thread::capability_is_in_bounding_set(capability) == Ok(true) {
            thread::remove_capability_from_bounding_set(capability)?;
        }
    }
    Ok(())
}

/// Checks the result: the UID is the account's, root cannot be had back,
/// and no capability remains.
pub(crate) fn verify(uid: Uid) -> Result<(), IdentityError> {
    if (rustix::process::getuid(), rustix::process::geteuid()) != (uid, uid) {
        return Err(IdentityError::StillPrivileged("the UID is not the app's"));
    }
    if thread::set_thread_uid(Uid::ROOT).is_ok() {
        return Err(IdentityError::StillPrivileged("root can be had back"));
    }
    let sets = call("reading capabilities", thread::capabilities(None))?;
    if [sets.effective, sets.permitted, sets.inheritable]
        .iter()
        .any(|set| !set.is_empty())
    {
        return Err(IdentityError::StillPrivileged("capabilities remain"));
    }
    Ok(())
}
