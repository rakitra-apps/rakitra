//! The app's env file, which holds its secrets (ADR 0010, ADR 0015).
//!
//! systemd reads the same file for its units; here `rakitra-run` reads it,
//! as root, before it gives up root. Each line is `NAME="value"`. Inside the
//! quotes a backslash before `\`, `"`, `` ` `` or `$` stands for that
//! character; everything else, a newline included, stands for itself.

use std::fs::File;
use std::io::{self, Read as _};
use std::path::Path;

use rustix::fs::{FileType, Mode, OFlags};
use zeroize::Zeroizing;

/// The most an env file may hold: twice the 1 MiB the API allows.
pub const MAX_ENV_LEN: u64 = 2 * 1024 * 1024;

/// One variable: its name and its secret value.
pub type Var = (String, Zeroizing<String>);

/// Why the env file was not accepted.
#[derive(Debug, thiserror::Error)]
pub enum EnvFileError {
    /// The file could not be opened or read.
    #[error("reading the env file: {0}")]
    Io(#[from] io::Error),
    /// The file is not one only root can have written and read.
    #[error("the env file is {0}")]
    Untrusted(&'static str),
    /// A line is not `NAME="value"`.
    #[error("line {0} of the env file is malformed")]
    Malformed(usize),
}

/// Reads the env file at `path`: a regular file, reached without following
/// a symlink, owned by root and closed to group and others.
///
/// # Errors
///
/// An [`EnvFileError`] for each way the file can be refused.
pub fn load(path: &Path) -> Result<Vec<Var>, EnvFileError> {
    let fd = rustix::fs::open(
        path,
        OFlags::RDONLY
            .union(OFlags::NOFOLLOW)
            .union(OFlags::NONBLOCK)
            .union(OFlags::CLOEXEC),
        Mode::empty(),
    )
    .map_err(io::Error::from)?;
    let stat = rustix::fs::fstat(&fd).map_err(io::Error::from)?;
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
        return Err(EnvFileError::Untrusted("not a regular file"));
    }
    if stat.st_uid != 0 {
        return Err(EnvFileError::Untrusted("not owned by root"));
    }
    if stat.st_mode & 0o077 != 0 {
        return Err(EnvFileError::Untrusted("open to group or others"));
    }
    let mut bytes = Zeroizing::new(Vec::new());
    File::from(fd)
        .take(MAX_ENV_LEN.saturating_add(1))
        .read_to_end(&mut bytes)?;
    check_len(bytes.len())?;
    parse(&bytes)
}

/// The variables of the connections of `app` in `dir`: none when the helper
/// wrote no file.
///
/// # Errors
///
/// As [`load`], except for a missing file.
pub fn load_connections(dir: &Path, app: &str) -> Result<Vec<Var>, EnvFileError> {
    match load(&dir.join(format!("{app}.env"))) {
        Err(EnvFileError::Io(error)) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        outcome => outcome,
    }
}

/// Refuses a file of more than [`MAX_ENV_LEN`] bytes.
fn check_len(len: usize) -> Result<(), EnvFileError> {
    if u64::try_from(len).map_or(true, |len| len > MAX_ENV_LEN) {
        return Err(EnvFileError::Untrusted("too large"));
    }
    Ok(())
}

/// Parses the text of an env file.
///
/// # Errors
///
/// [`EnvFileError::Malformed`] with the line number of the first bad line.
pub fn parse(bytes: &[u8]) -> Result<Vec<Var>, EnvFileError> {
    let mut vars = Vec::new();
    let mut rest = bytes;
    let mut line = 0usize;
    while !rest.is_empty() {
        line = line.saturating_add(1);
        let bad = EnvFileError::Malformed(line);
        let Some(eq) = rest.iter().position(|&byte| byte == b'=') else {
            return Err(bad);
        };
        let (name, after) = rest.split_at(eq);
        let valid_name = !name.is_empty()
            && name
                .iter()
                .all(|&byte| byte.is_ascii_alphanumeric() || byte == b'_')
            && !name.first().is_some_and(u8::is_ascii_digit);
        let Some(body) = after.strip_prefix(b"=\"") else {
            return Err(bad);
        };
        if !valid_name {
            return Err(bad);
        }
        let mut value = Zeroizing::new(Vec::new());
        let mut cursor = body.iter().enumerate();
        let mut end = None;
        while let Some((index, &byte)) = cursor.next() {
            match byte {
                b'\\' => match cursor.next() {
                    Some((_, &next)) if b"\\\"`$".contains(&next) => value.push(next),
                    Some((_, &next)) => {
                        value.push(b'\\');
                        value.push(next);
                    }
                    None => return Err(bad),
                },
                b'"' => {
                    end = Some(index);
                    break;
                }
                other => value.push(other),
            }
        }
        let Some(end) = end else { return Err(bad) };
        let tail = body.get(end.saturating_add(1)..).unwrap_or_default();
        let Some(next) = tail.strip_prefix(b"\n") else {
            return Err(bad);
        };
        let value = String::from_utf8(std::mem::take(&mut *value))
            .map_err(|_| EnvFileError::Malformed(line))?;
        vars.push((
            String::from_utf8_lossy(name).into_owned(),
            Zeroizing::new(value),
        ));
        rest = next;
    }
    Ok(vars)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn an_env_file_of_exactly_the_most_bytes_is_read_and_one_more_is_not() {
        assert_eq!(MAX_ENV_LEN, 2_097_152);
        assert!(check_len(2_097_152).is_ok());
        assert!(matches!(
            check_len(2_097_153),
            Err(EnvFileError::Untrusted("too large"))
        ));
    }

    fn pairs(vars: &[Var]) -> Vec<(&str, &str)> {
        vars.iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect()
    }

    #[test]
    fn an_empty_file_has_no_variables() {
        assert!(parse(b"").unwrap().is_empty(), "{:?}", parse(b"").unwrap());
    }

    #[test]
    fn quoted_values_come_back_as_they_were_stored() {
        let text = b"A=\"plain\"\nB=\"say \\\"hi\\\" \\\\ \\$HOME \\`x\\`\"\nC=\"two\nlines\"\nD=\"\"\nE_1=\"a=b\"\n";

        let vars = parse(text).unwrap();

        assert_eq!(
            pairs(&vars),
            [
                ("A", "plain"),
                ("B", "say \"hi\" \\ $HOME `x`"),
                ("C", "two\nlines"),
                ("D", ""),
                ("E_1", "a=b"),
            ]
        );
    }

    #[test]
    fn a_backslash_before_another_character_stays() {
        let vars = parse(b"A=\"a\\nb\"\n").unwrap();

        assert_eq!(pairs(&vars), [("A", "a\\nb")]);
    }

    #[test]
    fn malformed_lines_are_refused_with_their_number() {
        for (text, line) in [
            (&b"A=plain\n"[..], 1),
            (b"A=\"x\"\nB\n", 2),
            (b"A=\"unterminated\n", 1),
            (b"A=\"x\" trailing\n", 1),
            (b"A=\"x\"", 1),
            (b"=\"x\"\n", 1),
            (b"1A=\"x\"\n", 1),
            (b"A B=\"x\"\n", 1),
            (b"A=\"x\\", 1),
            (b"A=\"\xff\"\n", 1),
        ] {
            assert!(
                matches!(parse(text), Err(EnvFileError::Malformed(n)) if n == line),
                "{text:?}"
            );
        }
    }

    #[test]
    fn a_file_not_owned_by_root_is_refused() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("web.env");
        std::fs::write(&path, "A=\"1\"\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();

        let outcome = load(&path);

        if rustix::process::getuid().is_root() {
            assert_eq!(pairs(&outcome.unwrap()), [("A", "1")]);
        } else {
            assert!(matches!(
                outcome,
                Err(EnvFileError::Untrusted("not owned by root"))
            ));
        }
        assert!(matches!(
            load(&dir.path().join("none")),
            Err(EnvFileError::Io(_))
        ));
        assert!(matches!(
            load(dir.path()),
            Err(EnvFileError::Untrusted("not a regular file"))
        ));
    }
}
