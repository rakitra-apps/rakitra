//! The Linux account an app runs as, read from `/etc/passwd`.
//!
//! No NSS: the launcher is a static binary, and `rk-<app>` is a local user
//! that `rakitra-helper` made.

use std::fs;
use std::io;
use std::path::Path;

/// The most `/etc/passwd` the launcher reads, in bytes.
const MAX_PASSWD_LEN: u64 = 1024 * 1024;

/// An account that is not root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    /// The user ID, never 0.
    pub uid: u32,
    /// The primary group ID, never 0.
    pub gid: u32,
    /// The home directory, for `HOME`.
    pub home: String,
}

/// Why the account was not found or not accepted.
#[derive(Debug, thiserror::Error)]
pub enum AccountError {
    /// `/etc/passwd` could not be read.
    #[error("reading the passwd file: {0}")]
    Io(#[from] io::Error),
    /// The user is not in the file.
    #[error("the user {0} does not exist")]
    Missing(String),
    /// The entry is malformed, or it is root's.
    #[error("the entry of {0} is not usable: {1}")]
    Unusable(String, &'static str),
}

/// Looks `user` up in the passwd file at `path`.
///
/// # Errors
///
/// An [`AccountError`] when the file is unreadable, the user is missing, or
/// the entry is malformed or gives UID 0 or GID 0.
pub fn lookup(path: &Path, user: &str) -> Result<Account, AccountError> {
    let file = fs::File::open(path)?;
    let mut text = String::new();
    io::Read::read_to_string(&mut io::Read::take(file, MAX_PASSWD_LEN), &mut text)?;
    parse(&text, user)
}

/// Finds `user` in the text of a passwd file.
///
/// # Errors
///
/// [`AccountError::Missing`] when no line names the user, and
/// [`AccountError::Unusable`] when its line is malformed or root's.
pub fn parse(text: &str, user: &str) -> Result<Account, AccountError> {
    let line = text
        .lines()
        .find(|line| line.split(':').next() == Some(user))
        .ok_or_else(|| AccountError::Missing(user.to_owned()))?;
    let unusable = |why| AccountError::Unusable(user.to_owned(), why);
    let fields: Vec<&str> = line.split(':').collect();
    let [_, _, uid, gid, _, home, _] = fields.as_slice() else {
        return Err(unusable("not seven fields"));
    };
    let uid: u32 = uid
        .parse()
        .map_err(|_| unusable("the UID is not a number"))?;
    let gid: u32 = gid
        .parse()
        .map_err(|_| unusable("the GID is not a number"))?;
    if uid == 0 || gid == 0 {
        return Err(unusable("UID or GID 0"));
    }
    if uid == u32::MAX || gid == u32::MAX {
        return Err(unusable("UID or GID is -1"));
    }
    Ok(Account {
        uid,
        gid,
        home: (*home).to_owned(),
    })
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn the_passwd_file_is_read_up_to_a_mebibyte() {
        assert_eq!(MAX_PASSWD_LEN, 1_048_576);
    }

    const PASSWD: &str = "root:x:0:0:root:/root:/bin/sh\nrk-web:x:101:102::/var/lib/rakitra-apps/web:/sbin/nologin\nrk-web2:x:103:104::/nonexistent:/sbin/nologin\n";

    #[test]
    fn an_account_is_found_by_its_exact_name() {
        let account = parse(PASSWD, "rk-web").unwrap();

        assert_eq!(
            account,
            Account {
                uid: 101,
                gid: 102,
                home: "/var/lib/rakitra-apps/web".to_owned()
            }
        );
        assert_eq!(parse(PASSWD, "rk-web2").unwrap().uid, 103);
    }

    #[test]
    fn a_missing_user_a_prefix_and_an_empty_file_are_missing() {
        for (text, user) in [
            (PASSWD, "rk-we"),
            (PASSWD, "nobody"),
            ("", "rk-web"),
            (PASSWD, ""),
        ] {
            assert!(
                matches!(parse(text, user), Err(AccountError::Missing(_))),
                "{user}"
            );
        }
    }

    #[test]
    fn root_and_malformed_entries_are_refused() {
        for line in [
            "rk-a:x:0:5::/h:/s",
            "rk-a:x:5:0::/h:/s",
            "rk-a:x:abc:5::/h:/s",
            "rk-a:x:5:xyz::/h:/s",
            "rk-a:x:5:5::/h",
            "rk-a:x:5:5::/h:/s:extra",
            "rk-a:x:4294967295:5::/h:/s",
            "rk-a:x:5:4294967295::/h:/s",
            "rk-a:x:-1:5::/h:/s",
        ] {
            assert!(
                matches!(parse(line, "rk-a"), Err(AccountError::Unusable(..))),
                "{line}"
            );
        }
    }

    #[test]
    fn the_file_is_read_from_disk() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("passwd");
        fs::write(&path, PASSWD).unwrap();

        assert_eq!(lookup(&path, "rk-web").unwrap().gid, 102);
        assert!(matches!(
            lookup(&dir.path().join("none"), "rk-web"),
            Err(AccountError::Io(_))
        ));
    }

    #[test]
    fn a_passwd_path_that_cannot_be_read_is_an_io_error() {
        let dir = tempfile::tempdir().unwrap();

        assert!(matches!(
            lookup(dir.path(), "rk-web"),
            Err(AccountError::Io(_))
        ));
        assert!(matches!(
            lookup(&dir.path().join("none"), "rk-web"),
            Err(AccountError::Io(_))
        ));
    }
}
