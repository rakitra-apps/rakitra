//! `rakitra server-management`: shows the management level of this server,
//! and sets it (ADR 0048). Only root raises it, so the command writes the
//! level file itself and asks nobody.

use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _, PermissionsExt as _};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use clap::{Arg, ArgMatches, Command};
use rakitra_core::{
    DEFAULT_FULL_SECONDS, LEVEL_FILE, MAX_FULL_SECONDS, ManagementLevel, ManagementState,
};

use crate::{Failure, LOCAL, Options, usage};

/// `rakitra server-management`, as clap parses it.
pub(crate) fn command() -> Command {
    Command::new("server-management")
        .about("Show or set how far this server may be managed (run on the server)")
        .arg(
            Arg::new("level")
                .value_name("LEVEL")
                .value_parser(["off", "view", "manage", "full"])
                .help("The new level; without it, the level now is shown"),
        )
        .arg(
            Arg::new("for")
                .long("for")
                .value_name("DURATION")
                .help("How long `full` lasts, such as 30m or 2h [default: 1h, at most 24h]"),
        )
}

/// `rakitra server-management ...`.
pub(crate) fn server_management(
    options: &Options,
    matches: &ArgMatches,
) -> Result<Vec<u8>, Failure> {
    let root = rustix::process::geteuid().is_root();
    run(options, matches, Path::new(LEVEL_FILE), root)
}

/// The command on the level file at `path`; only `root` changes it.
fn run(
    options: &Options,
    matches: &ArgMatches,
    path: &Path,
    root: bool,
) -> Result<Vec<u8>, Failure> {
    if options
        .remote
        .as_deref()
        .is_some_and(|remote| remote != LOCAL)
    {
        return Err(usage(
            "server-management works on the server it runs on: log in there".to_owned(),
        ));
    }
    let level = matches.get_one::<String>("level");
    let duration = matches.get_one::<String>("for");
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(u64::MAX, |age| age.as_secs());
    let Some(level) = level else {
        if duration.is_some() {
            return Err(usage("--for goes with `full`".to_owned()));
        }
        return Ok(shown(read(path).at(now), now, options.json));
    };
    let state = wanted(level, duration.map(String::as_str), now)?;
    if !root {
        return Err(usage(
            "setting the level takes root: run it with sudo".to_owned(),
        ));
    }
    write(path, state).map_err(|error| Failure {
        exit: crate::EXIT_FAILURE,
        code: "management_failed".to_owned(),
        message: format!("cannot write {}: {error}", path.display()),
    })?;
    Ok(shown(state, now, options.json))
}

/// The state that `level` and `--for` ask for, from `now`.
fn wanted(level: &str, duration: Option<&str>, now: u64) -> Result<ManagementState, Failure> {
    let level: ManagementLevel = level
        .parse()
        .map_err(|error| usage(format!("LEVEL: {error}")))?;
    if level != ManagementLevel::Full {
        return match duration {
            None => Ok(ManagementState::of(level)),
            Some(_) => Err(usage("--for goes with `full`".to_owned())),
        };
    }
    let seconds = match duration {
        None => DEFAULT_FULL_SECONDS,
        Some(text) => seconds(text)
            .filter(|seconds| (1..=MAX_FULL_SECONDS).contains(seconds))
            .ok_or_else(|| usage("--for takes a time such as 30m or 2h, at most 24h".to_owned()))?,
    };
    Ok(ManagementState::full(now, seconds))
}

/// The seconds of `text`: digits followed by `s`, `m` or `h`.
fn seconds(text: &str) -> Option<u64> {
    let unit = match text.chars().last()? {
        's' => 1,
        'm' => 60,
        'h' => 60 * 60,
        _ => return None,
    };
    // The unit is one byte, so the cut is on a character boundary.
    let digits = text.get(..text.len().checked_sub(1)?)?;
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u64>().ok()?.checked_mul(unit)
}

/// What the file says; a file that cannot be read is `off`, as the helper
/// takes it.
fn read(path: &Path) -> ManagementState {
    fs::read_to_string(path).map_or_else(
        |_| ManagementState::default(),
        |text| ManagementState::from_text(&text),
    )
}

/// Writes `state` to `path` with mode `0644`: a new file beside it, synced
/// and renamed over the old one.
fn write(path: &Path, state: ManagementState) -> io::Result<()> {
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    };
    DirBuilder::new().recursive(true).mode(0o755).create(dir)?;
    let mut staged = name.to_os_string();
    staged.push(format!(".{}.tmp", std::process::id()));
    let staged = dir.join(staged);
    let written = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o644)
            .open(&staged)?;
        // The umask of the shell must not hide the level from its readers.
        file.set_permissions(fs::Permissions::from_mode(0o644))?;
        file.write_all(state.to_line().as_bytes())?;
        file.sync_all()?;
        fs::rename(&staged, path)
    })();
    if written.is_err() {
        // The rename did not happen; a leftover is only clutter.
        let _ = fs::remove_file(&staged);
        return written;
    }
    // Makes the rename survive a crash; the level holds already without it.
    let _ = File::open(dir).and_then(|dir| dir.sync_all());
    Ok(())
}

/// The answer printed for `state` at `now`.
fn shown(state: ManagementState, now: u64, json: bool) -> Vec<u8> {
    let left = state.full_until.map(|until| until.saturating_sub(now));
    let text = match (json, state.full_until, left) {
        (true, Some(until), _) => format!(
            "{{\"level\":\"{}\",\"full_until_unix_ms\":{}}}\n",
            state.level,
            until.saturating_mul(1000)
        ),
        (true, None, _) => format!(
            "{{\"level\":\"{}\",\"full_until_unix_ms\":null}}\n",
            state.level
        ),
        (false, _, Some(left)) => format!(
            "{} (ends in {} min)\n",
            state.level,
            left.saturating_add(59) / 60
        ),
        (false, _, None) => format!("{}\n", state.level),
    };
    text.into_bytes()
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    fn ran(args: &[&str], remote: Option<&str>, path: &Path, root: bool) -> Result<String, String> {
        let options = Options {
            json: false,
            no_input: false,
            remote: remote.map(str::to_owned),
        };
        let matches = command()
            .try_get_matches_from([&["server-management"], args].concat())
            .unwrap();
        run(&options, &matches, path, root)
            .map(|out| String::from_utf8(out).unwrap())
            .map_err(|failure| failure.message)
    }

    #[test]
    fn root_sets_the_level_and_anyone_reads_it() {
        let dir = rakitra_testkit::private_dir().unwrap();
        let path = dir.path().join("server-management");

        assert_eq!(ran(&[], None, &path, false).unwrap(), "off\n");
        assert_eq!(ran(&["view"], None, &path, true).unwrap(), "view\n");
        assert_eq!(ran(&[], Some(LOCAL), &path, false).unwrap(), "view\n");
        let full = ran(&["full", "--for", "2m"], None, &path, true).unwrap();
        assert_eq!(full, "full (ends in 2 min)\n");
    }

    #[test]
    fn the_command_refuses_what_it_cannot_do_here() {
        let dir = rakitra_testkit::private_dir().unwrap();
        let path = dir.path().join("server-management");
        let refused =
            |args: &[&str], remote, path: &Path, root| ran(args, remote, path, root).unwrap_err();

        assert!(refused(&[], Some("web1"), &path, true).contains("log in there"));
        assert!(refused(&["--for", "1h"], None, &path, true).contains("full"));
        assert!(refused(&["view"], None, &path, false).contains("sudo"));
        assert!(refused(&["full", "--for", "x"], None, &path, true).contains("30m"));
        // A directory where the file belongs cannot be replaced.
        assert!(refused(&["view"], None, dir.path(), true).starts_with("cannot write"));
        assert!(refused(&["view"], None, Path::new("/"), true).starts_with("cannot write"));
        assert!(!path.exists());
    }

    #[test]
    fn a_duration_is_digits_and_a_unit() {
        assert_eq!(seconds("45s"), Some(45));
        assert_eq!(seconds("30m"), Some(1800));
        assert_eq!(seconds("24h"), Some(MAX_FULL_SECONDS));
        for bad in [
            "",
            "h",
            "30",
            "-1h",
            "+1h",
            "1.5h",
            "1d",
            "1 h",
            "1é",
            "99999999999999999999h",
            "18446744073709551615h",
        ] {
            assert_eq!(seconds(bad), None, "{bad}");
        }
    }

    #[test]
    fn only_full_takes_a_time_within_its_bounds() {
        let full = |text| wanted("full", text, 100);
        assert_eq!(
            full(None).ok(),
            Some(ManagementState::full(100, DEFAULT_FULL_SECONDS))
        );
        assert_eq!(
            full(Some("2h")).ok(),
            Some(ManagementState::full(100, 7200))
        );
        assert!(full(Some("0m")).is_err());
        assert!(full(Some("25h")).is_err());
        assert!(wanted("view", Some("1h"), 100).is_err());
        assert_eq!(
            wanted("manage", None, 100).ok(),
            Some(ManagementState::of(ManagementLevel::Manage))
        );
    }

    #[test]
    fn a_written_level_reads_back_and_is_world_readable() {
        let dir = rakitra_testkit::private_dir().unwrap();
        let path = dir.path().join("etc/server-management");
        assert_eq!(read(&path), ManagementState::default());
        let state = ManagementState::full(100, 60);
        write(&path, state).unwrap();
        assert_eq!(read(&path), state);
        write(&path, ManagementState::of(ManagementLevel::Off)).unwrap();
        assert_eq!(read(&path).level, ManagementLevel::Off);
        let mode = fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o644);
        assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
    }

    #[test]
    fn the_answer_says_when_full_ends() {
        let state = ManagementState::full(100, 90);
        assert_eq!(shown(state, 100, false), b"full (ends in 2 min)\n");
        assert_eq!(
            shown(state, 100, true),
            b"{\"level\":\"full\",\"full_until_unix_ms\":190000}\n"
        );
        let off = ManagementState::default();
        assert_eq!(shown(off, 100, false), b"off\n");
    }
}
