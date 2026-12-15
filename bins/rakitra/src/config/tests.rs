use std::fs::Permissions;
use std::os::unix::fs::{PermissionsExt, symlink};

use rakitra_testkit::PrivateDir;

use super::*;

pub(crate) const TOKEN: &str =
    "rks1_0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn with_token() -> String {
    format!(r#"{{"remotes":{{"local":{{"token":"{TOKEN}"}}}}}}"#)
}

#[test]
fn a_config_keeps_the_token_of_local() {
    let config = Config::parse(with_token().as_bytes()).unwrap();

    assert_eq!(config.token(LOCAL).map(SessionToken::expose), Some(TOKEN));
    assert!(config.token("other").is_none());
}

#[test]
fn an_empty_config_has_no_token() {
    for text in [r"{}", r#"{"remotes":{}}"#, r#"{"remotes":{"local":{}}}"#] {
        let config = Config::parse(text.as_bytes()).unwrap();
        assert!(config.token(LOCAL).is_none(), "{text}");
    }
    let config = Config::parse(br#"{"remotes":{"local":{"token":null}}}"#).unwrap();
    assert!(config.token(LOCAL).is_none());
}

#[test]
fn anything_this_build_does_not_know_is_refused() {
    let short = &TOKEN[..TOKEN.len() - 1];
    let upper = TOKEN.to_ascii_uppercase();
    let cases = [
        String::new(),
        "{".to_owned(),
        r#"{"remotes":[]}"#.to_owned(),
        r#"{"current":"local"}"#.to_owned(),
        r#"{"remotes":{"local":{"address":"local"}}}"#.to_owned(),
        r#"{"remotes":{"prod":{}}}"#.to_owned(),
        r#"{"remotes":{"Local":{}}}"#.to_owned(),
        r#"{"remotes":{"local":{"token":7}}}"#.to_owned(),
        format!(r#"{{"remotes":{{"local":{{"token":"{short}"}}}}}}"#),
        format!(r#"{{"remotes":{{"local":{{"token":"{upper}"}}}}}}"#),
        format!(r#"{{"remotes":{{"local":{{"token":"{TOKEN}"}}}}}}x"#),
    ];
    for text in cases {
        assert!(Config::parse(text.as_bytes()).is_err(), "{text}");
    }
}

#[test]
fn a_refused_token_is_not_repeated_in_the_message() {
    let secret = TOKEN.replace('a', "g");
    let text = format!(r#"{{"remotes":{{"local":{{"token":"{secret}"}}}}}}"#);

    let error = Config::parse(text.as_bytes()).unwrap_err().to_string();

    assert_eq!(error, "the token of `local` is not a session token");
    assert!(!error.contains("gbcdef"));
}

#[test]
fn a_config_is_written_as_it_is_read() {
    let mut config = Config::default();
    assert_eq!(config.to_bytes(), b"{\n  \"remotes\": {}\n}\n");

    config.set_token(LOCAL, Some(token()));
    let bytes = config.to_bytes();
    assert_eq!(
        String::from_utf8(bytes.clone()).unwrap(),
        format!(
            "{{\n  \"remotes\": {{\n    \"local\": {{\n      \"token\": \"{TOKEN}\"\n    }}\n  }}\n}}\n"
        )
    );
    let again = Config::parse(&bytes).unwrap();
    assert_eq!(again.token(LOCAL).map(SessionToken::expose), Some(TOKEN));

    config.set_token(LOCAL, None);
    assert!(config.token(LOCAL).is_none());
    assert_eq!(config.to_bytes(), b"{\n  \"remotes\": {}\n}\n");
}

pub(crate) fn token() -> SessionToken {
    SessionToken::new(SecretString::from(TOKEN)).unwrap()
}

#[test]
fn the_path_follows_xdg_and_home() {
    let some = |text: &str| Some(OsString::from(text));
    let cases = [
        (some("/x"), some("/home/a"), Some("/x/rakitra/config.json")),
        (
            some("x"),
            some("/home/a"),
            Some("/home/a/.config/rakitra/config.json"),
        ),
        (
            some(""),
            some("/home/a"),
            Some("/home/a/.config/rakitra/config.json"),
        ),
        (
            None,
            some("/home/a"),
            Some("/home/a/.config/rakitra/config.json"),
        ),
        (some("/x"), None, Some("/x/rakitra/config.json")),
        (None, some("home"), None),
        (None, some(""), None),
        (some("x"), None, None),
        (None, None, None),
    ];
    for (xdg, home, path) in cases {
        assert_eq!(
            default_path(xdg.clone(), home.clone()),
            path.map(PathBuf::from),
            "{xdg:?} {home:?}"
        );
    }
}

/// A private directory and the config path in it.
fn place() -> (PrivateDir, PathBuf) {
    let dir = rakitra_testkit::private_dir().unwrap();
    let path = dir.path().join("rakitra").join("config.json");
    (dir, path)
}

fn put(path: &Path, bytes: &[u8], mode: u32) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let _ = fs::remove_file(path);
    fs::write(path, bytes).unwrap();
    fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
}

#[test]
fn a_missing_file_is_an_empty_config() {
    let (_dir, path) = place();

    let config = load(&path).unwrap();

    assert!(config.token(LOCAL).is_none());
}

#[test]
fn a_private_file_of_the_user_is_read() {
    let (_dir, path) = place();
    for mode in [0o600, 0o400, 0o700] {
        put(&path, with_token().as_bytes(), mode);
        let config = load(&path).unwrap();
        assert_eq!(config.token(LOCAL).map(SessionToken::expose), Some(TOKEN));
    }
}

#[test]
fn a_file_open_to_others_is_refused_with_the_fix() {
    let (_dir, path) = place();
    for mode in [0o640, 0o604, 0o620, 0o602, 0o610, 0o601, 0o644] {
        put(&path, with_token().as_bytes(), mode);
        let error = load(&path).unwrap_err().to_string();
        assert_eq!(
            error,
            format!(
                "{0} is open to the group or others; fix it with: chmod 600 {0}",
                path.display()
            ),
            "{mode:o}"
        );
        // Never fixed silently.
        let meta = fs::metadata(&path).unwrap();
        assert_eq!(meta.mode() & 0o777, mode);
    }
}

#[test]
fn a_symlink_is_refused_even_to_a_good_file() {
    let (dir, path) = place();
    let real = dir.path().join("real.json");
    put(&real, with_token().as_bytes(), 0o600);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    symlink(&real, &path).unwrap();

    let error = load(&path).unwrap_err().to_string();

    assert!(
        error.ends_with("is a symbolic link; put the file itself there"),
        "{error}"
    );
}

#[test]
fn a_directory_is_refused() {
    let (_dir, path) = place();
    fs::create_dir_all(&path).unwrap();
    fs::set_permissions(&path, Permissions::from_mode(0o700)).unwrap();

    let error = load(&path).unwrap_err().to_string();

    assert!(error.ends_with("is not a regular file"), "{error}");
}

#[test]
fn a_file_of_another_user_is_refused() {
    let (_dir, path) = place();
    put(&path, with_token().as_bytes(), 0o600);
    let meta = fs::symlink_metadata(&path).unwrap();

    vet(&meta, meta.uid(), &path).unwrap();
    let error = vet(&meta, meta.uid() + 1, &path).unwrap_err().to_string();

    assert_eq!(
        error,
        format!(
            "{} belongs to user {}, not to you ({}); remove it or change its owner",
            path.display(),
            meta.uid(),
            meta.uid() + 1
        )
    );
}

#[test]
fn the_current_user_owns_what_it_creates() {
    let (_dir, path) = place();
    put(&path, b"{}", 0o600);

    assert_eq!(current_uid().unwrap(), fs::metadata(&path).unwrap().uid());
}

#[test]
fn a_file_over_the_cap_is_refused() {
    let (_dir, path) = place();
    // 64 KiB, as ADR 0016 says.
    let mut largest = vec![b' '; 64 * 1024];
    largest[..2].copy_from_slice(b"{}");
    put(&path, &largest, 0o600);
    load(&path).unwrap();

    largest.push(b' ');
    put(&path, &largest, 0o600);
    let error = load(&path).unwrap_err().to_string();

    assert_eq!(
        error,
        format!("{} is larger than 65536 bytes", path.display())
    );
}

#[test]
fn a_file_that_is_not_a_config_names_its_path() {
    let (_dir, path) = place();
    put(&path, br#"{"remotes":{"prod":{}}}"#, 0o600);

    let error = load(&path).unwrap_err().to_string();

    assert_eq!(
        error,
        format!("{}: it names a remote other than `local`", path.display())
    );
}

#[test]
fn a_file_that_cannot_be_opened_is_an_error() {
    let (_dir, path) = place();
    put(&path, b"{}", 0o200);

    let error = load(&path).unwrap_err().to_string();

    // Root reads it anyway; anyone else is refused at the open.
    assert!(
        error.starts_with(&format!("cannot read {}", path.display()))
            || current_uid().unwrap() == 0,
        "{error}"
    );
}

#[test]
fn a_path_under_a_file_cannot_be_read_or_written() {
    let (dir, _) = place();
    let file = dir.path().join("file");
    fs::write(&file, b"").unwrap();
    let path = file.join("config.json");

    let read = load(&path).unwrap_err().to_string();
    let write = save(&path, &Config::default()).unwrap_err().to_string();

    assert!(
        read.starts_with(&format!("cannot read {}: ", path.display())),
        "{read}"
    );
    assert!(
        write.starts_with(&format!("cannot write {}: ", path.display())),
        "{write}"
    );
}

#[test]
fn save_makes_a_private_directory_and_file() {
    let (dir, path) = place();
    let mut config = Config::default();
    config.set_token(LOCAL, Some(token()));

    save(&path, &config).unwrap();

    let parent = fs::metadata(path.parent().unwrap()).unwrap();
    let file = fs::metadata(&path).unwrap();
    assert_eq!(parent.mode() & 0o777, 0o700);
    assert_eq!(file.mode() & 0o777, 0o600);
    assert_eq!(fs::read(&path).unwrap(), config.to_bytes());
    assert_eq!(
        load(&path).unwrap().token(LOCAL).map(SessionToken::expose),
        Some(TOKEN)
    );
    drop(dir);
}

#[test]
fn save_replaces_the_old_file_and_leaves_nothing_behind() {
    let (_dir, path) = place();
    put(&path, with_token().as_bytes(), 0o600);

    save(&path, &Config::default()).unwrap();

    assert_eq!(fs::read(&path).unwrap(), Config::default().to_bytes());
    let names: Vec<_> = fs::read_dir(path.parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(names, [OsString::from("config.json")]);
}

#[test]
fn a_failed_save_removes_its_new_file() {
    let (_dir, path) = place();
    // A non-empty directory where the file goes: the rename fails.
    fs::create_dir_all(path.join("x")).unwrap();

    let error = save(&path, &Config::default()).unwrap_err().to_string();

    assert!(
        error.starts_with(&format!("cannot write {}: ", path.display())),
        "{error}"
    );
    let names: Vec<_> = fs::read_dir(path.parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(names, [OsString::from("config.json")]);
}

#[test]
fn a_leftover_new_file_is_not_followed() {
    let (dir, path) = place();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let staged = path
        .parent()
        .unwrap()
        .join(format!(".config.json.{}.tmp", std::process::id()));
    let target = dir.path().join("target");
    symlink(&target, &staged).unwrap();

    let error = save(&path, &Config::default()).unwrap_err().to_string();

    assert!(error.starts_with("cannot write "), "{error}");
    assert!(!target.exists());
    assert!(!path.exists());
}

#[test]
fn a_path_that_names_no_file_cannot_be_written() {
    let error = save(Path::new("/"), &Config::default())
        .unwrap_err()
        .to_string();

    assert_eq!(error, "cannot write /: not a file path");
}
