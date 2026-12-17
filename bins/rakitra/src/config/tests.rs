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
    assert_eq!(config.current().as_str(), LOCAL);
}

#[test]
fn an_empty_config_has_no_token() {
    for text in [
        r"{}",
        r#"{"remotes":{}}"#,
        r#"{"remotes":{"local":{}}}"#,
        r#"{"current":"local"}"#,
    ] {
        let config = Config::parse(text.as_bytes()).unwrap();
        assert!(config.token(LOCAL).is_none(), "{text}");
        assert_eq!(config.to_bytes(), b"{\n  \"remotes\": {}\n}\n", "{text}");
    }
    let config = Config::parse(br#"{"remotes":{"local":{"token":null}}}"#).unwrap();
    assert!(config.token(LOCAL).is_none());
}

#[test]
fn a_config_keeps_ssh_remotes_and_the_default() {
    let text = format!(
        r#"{{"current":"prod","remotes":{{
            "prod":{{"address":"ssh://deploy@Prod.example.com:2222","token":"{TOKEN}"}},
            "eu":{{"address":"ssh://eu"}}
        }}}}"#
    );

    let config = Config::parse(text.as_bytes()).unwrap();

    assert_eq!(config.current().as_str(), "prod");
    let prod = config.remote("prod").unwrap();
    assert_eq!(
        prod.address.to_string(),
        "ssh://deploy@prod.example.com:2222"
    );
    assert_eq!(prod.token.as_ref().map(SessionToken::expose), Some(TOKEN));
    assert_eq!(config.token("prod").map(SessionToken::expose), Some(TOKEN));
    assert!(config.token("eu").is_none());
    assert_eq!(config.remote(LOCAL).unwrap().address, Address::Local);
    assert!(config.remote("other").is_none());
    let names: Vec<_> = config
        .remotes()
        .into_iter()
        .map(|(name, remote)| format!("{name} {}", remote.address))
        .collect();
    assert_eq!(
        names,
        [
            "local local",
            "eu ssh://eu",
            "prod ssh://deploy@prod.example.com:2222"
        ]
    );
    let again = Config::parse(&config.to_bytes()).unwrap();
    assert_eq!(again.to_bytes(), config.to_bytes());
    assert_eq!(again.current().as_str(), "prod");
}

#[test]
fn anything_this_build_does_not_know_is_refused() {
    let short = &TOKEN[..TOKEN.len() - 1];
    let upper = TOKEN.to_ascii_uppercase();
    let cases = [
        (String::new(), "it is not a config"),
        ("{".to_owned(), "it is not a config"),
        (r#"{"remotes":[]}"#.to_owned(), "it is not a config"),
        (r#"{"other":1}"#.to_owned(), "it is not a config"),
        (r#"{"current":7}"#.to_owned(), "it is not a config"),
        (
            r#"{"remotes":{"local":{"address":"local"}}}"#.to_owned(),
            "`local` has an address",
        ),
        (
            r#"{"remotes":{"local":{"address":"ssh://x"}}}"#.to_owned(),
            "`local` has an address",
        ),
        (
            r#"{"remotes":{"prod":{}}}"#.to_owned(),
            "`prod` has no address",
        ),
        (
            r#"{"remotes":{"prod":{"address":"local"}}}"#.to_owned(),
            "`prod` has the address of `local`",
        ),
        (
            r#"{"remotes":{"prod":{"address":"https://x.example"}}}"#.to_owned(),
            "the address of `prod`: https://",
        ),
        (
            r#"{"remotes":{"prod":{"address":"ssh://-x"}}}"#.to_owned(),
            "the address of `prod`: the host",
        ),
        (
            r#"{"remotes":{"prod":{"address":"ssh://x","other":1}}}"#.to_owned(),
            "it is not a config",
        ),
        (
            r#"{"remotes":{"Local":{}}}"#.to_owned(),
            "it lists a remote with a name that is not valid: a remote name",
        ),
        (
            r#"{"current":"Prod","remotes":{}}"#.to_owned(),
            "the default remote has a name that is not valid: a remote name",
        ),
        (
            r#"{"current":"prod","remotes":{}}"#.to_owned(),
            "the default remote `prod` is not in the list",
        ),
        (
            r#"{"remotes":{"local":{"token":7}}}"#.to_owned(),
            "it is not a config",
        ),
        (
            format!(r#"{{"remotes":{{"local":{{"token":"{short}"}}}}}}"#),
            "the token of `local`",
        ),
        (
            format!(r#"{{"remotes":{{"prod":{{"address":"ssh://p","token":"{upper}"}}}}}}"#),
            "the token of `prod`",
        ),
        (
            format!(r#"{{"remotes":{{"local":{{"token":"{TOKEN}"}}}}}}x"#),
            "it is not a config",
        ),
    ];
    for (text, message) in cases {
        let error = Config::parse(text.as_bytes()).unwrap_err().to_string();
        assert!(error.starts_with(message), "{text}: {error}");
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

fn prod() -> SshAddress {
    match "ssh://ana@prod".parse() {
        Ok(Address::Ssh(ssh)) => ssh,
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_remote_is_added_signed_out_and_removed() {
    let mut config = Config::default();
    let name: RemoteName = "prod".parse().unwrap();

    config.set_token("prod", Some(token()));
    assert!(config.remote("prod").is_none(), "no token without a remote");

    config.add(name.clone(), prod());
    assert!(config.token("prod").is_none());
    config.set_token("prod", Some(token()));
    config.set_current(name.clone());
    assert_eq!(
        String::from_utf8(config.to_bytes()).unwrap(),
        format!(
            "{{\n  \"current\": \"prod\",\n  \"remotes\": {{\n    \"prod\": {{\n      \
             \"address\": \"ssh://ana@prod\",\n      \"token\": \"{TOKEN}\"\n    }}\n  }}\n}}\n"
        )
    );

    config.add(name, prod());
    assert!(
        config.token("prod").is_none(),
        "a re-added remote starts signed out"
    );
    config.set_token("prod", Some(token()));
    config.set_token("prod", None);
    assert!(config.remote("prod").unwrap().token.is_none());

    let removed = config.remove("prod").unwrap();
    assert_eq!(removed.address.to_string(), "ssh://ana@prod");
    assert!(config.remote("prod").is_none());
    assert_eq!(config.current().as_str(), LOCAL);
    assert!(config.remove("prod").is_none());
}

#[test]
fn removing_another_remote_keeps_the_default() {
    let mut config = Config::default();
    config.add("prod".parse().unwrap(), prod());
    config.add("eu".parse().unwrap(), prod());
    config.set_current("prod".parse().unwrap());

    config.remove("eu");

    assert_eq!(config.current().as_str(), "prod");
}

#[test]
fn local_as_the_default_is_not_written() {
    let mut config = Config::default();
    config.add("prod".parse().unwrap(), prod());
    config.set_current("prod".parse().unwrap());

    config.set_current(RemoteName::local());

    assert_eq!(config.current().as_str(), LOCAL);
    assert!(
        !String::from_utf8(config.to_bytes())
            .unwrap()
            .contains("current")
    );
}

#[test]
fn removing_local_only_forgets_its_token() {
    let mut config = Config::default();
    config.set_token(LOCAL, Some(token()));

    assert!(config.remove(LOCAL).is_some());

    assert!(config.token(LOCAL).is_none());
    assert_eq!(config.remote(LOCAL).unwrap().address, Address::Local);
    assert_eq!(config.remotes().len(), 1);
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
fn root_reading_the_file_of_another_user_is_told_to_use_its_own_home() {
    // sudo that keeps HOME points root at the config of the user who ran
    // it: root must not take that user's session, nor be told to delete
    // the file.
    let (_dir, path) = place();
    put(&path, with_token().as_bytes(), 0o600);
    let meta = fs::symlink_metadata(&path).unwrap();
    assert_ne!(meta.uid(), 0, "the tests run as a user");

    let error = vet(&meta, 0, &path).unwrap_err().to_string();

    assert_eq!(
        error,
        format!(
            "{} belongs to user {}, not to root; run rakitra as root with root's own \
             home, such as with sudo -i",
            path.display(),
            meta.uid()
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

    assert_eq!(error, format!("{}: `prod` has no address", path.display()));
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

#[test]
fn the_lock_is_held_by_one_run_at_a_time() {
    let (dir, path) = place();

    let first = lock(&path, Duration::ZERO, true).unwrap();
    let second = lock(&path, Duration::ZERO, true).unwrap();

    assert!(first.is_some());
    assert!(second.is_none());
    let made = fs::metadata(path.parent().unwrap()).unwrap();
    assert_eq!(made.permissions().mode() & 0o777, 0o700);
    drop(first);
    assert!(lock(&path, Duration::ZERO, true).unwrap().is_some());
    drop(dir);
}

#[test]
fn a_busy_lock_is_waited_for_until_the_deadline() {
    let (dir, path) = place();
    let held = lock(&path, Duration::ZERO, true).unwrap();
    let start = Instant::now();

    let waited = lock(&path, Duration::from_millis(30), true).unwrap();

    assert!(held.is_some());
    assert!(waited.is_none());
    assert!(start.elapsed() >= Duration::from_millis(30));
    drop(dir);
}

#[test]
fn a_retry_goes_on_until_the_attempt_gives_a_value() {
    let mut calls = 0;

    let taken = retry_until(Duration::from_secs(60), || {
        calls += 1;
        Ok((calls == 3).then_some(calls))
    });

    assert_eq!(taken.unwrap(), Some(3));
    assert_eq!(calls, 3);
}

#[test]
fn a_retry_past_its_deadline_tries_once() {
    let mut calls = 0;

    let taken = retry_until(Duration::ZERO, || {
        calls += 1;
        Ok(None::<()>)
    });

    assert_eq!(taken.unwrap(), None);
    assert_eq!(calls, 1);
}

#[test]
fn a_retry_stops_at_an_error() {
    let mut calls = 0;

    let taken = retry_until(Duration::from_secs(60), || {
        calls += 1;
        Err::<Option<()>, _>(io::Error::other("broken"))
    });

    assert_eq!(taken.unwrap_err().to_string(), "broken");
    assert_eq!(calls, 1);
}

#[test]
fn a_lock_that_may_not_create_skips_a_missing_directory() {
    let (dir, path) = place();

    let first = lock(&path, Duration::ZERO, false).unwrap();
    let second = lock(&path, Duration::ZERO, false).unwrap();

    assert!(first.is_some());
    assert!(second.is_some());
    assert!(!path.parent().unwrap().exists());
    fs::create_dir(path.parent().unwrap()).unwrap();
    let held = lock(&path, Duration::ZERO, false).unwrap();
    assert!(held.is_some());
    assert!(lock(&path, Duration::ZERO, false).unwrap().is_none());
    drop(dir);
}

#[test]
fn a_lock_needs_a_directory() {
    let (dir, _) = place();
    let file = dir.path().join("file");
    fs::write(&file, b"").unwrap();
    let path = file.join("config.json");

    let under_a_file = lock(&path, Duration::ZERO, true).unwrap_err().to_string();
    let deeper = file.join("rakitra").join("config.json");
    let not_made = lock(&deeper, Duration::ZERO, false)
        .unwrap_err()
        .to_string();
    let no_parent = lock(Path::new("/"), Duration::ZERO, true)
        .unwrap_err()
        .to_string();

    assert!(
        under_a_file.starts_with(&format!("cannot lock {}: ", path.display())),
        "{under_a_file}"
    );
    assert!(
        not_made.starts_with(&format!("cannot lock {}: ", deeper.display())),
        "{not_made}"
    );
    assert_eq!(no_parent, "cannot lock /: not a file path");
}

#[test]
fn root_writes_nowhere_in_the_home_of_another_user() {
    // sudo that keeps HOME, with no config yet: root's directory would
    // land in that user's home, owned by root.
    let (dir, path) = place();
    let config_dir = path.parent().unwrap();
    let owner = fs::metadata(dir.path()).unwrap().uid();
    assert_ne!(owner, 0, "the tests run as a user");
    let refusal = |shown: &Path| {
        format!(
            "{} belongs to user {owner}, not to root; run rakitra as root with root's own \
             home, such as with sudo -i",
            shown.display()
        )
    };

    let missing = owned_by_root(config_dir, 0).unwrap_err().to_string();
    fs::create_dir(config_dir).unwrap();
    let present = owned_by_root(config_dir, 0).unwrap_err().to_string();

    assert_eq!(missing, refusal(dir.path()));
    assert_eq!(present, refusal(config_dir));
}

#[test]
fn root_writes_where_root_owns_the_nearest_directory() {
    let missing = Path::new("/rakitra-test-missing/rakitra");
    assert!(!missing.parent().unwrap().exists());

    owned_by_root(missing, 0).unwrap();
    // Without any part that exists, nothing belongs to another user.
    owned_by_root(Path::new("rakitra-test-missing/rakitra"), 0).unwrap();
}

#[test]
fn only_root_is_kept_out_of_the_home_of_another_user() {
    let (dir, _path) = place();

    owned_by_root(Path::new("/"), 1000).unwrap();
    owned_by_root(dir.path(), fs::metadata(dir.path()).unwrap().uid()).unwrap();
}

#[test]
fn root_is_told_when_a_directory_cannot_be_read() {
    let (dir, _path) = place();
    let closed = dir.path().join("closed");
    fs::create_dir(&closed).unwrap();
    fs::set_permissions(&closed, Permissions::from_mode(0o000)).unwrap();
    let inside = closed.join("rakitra");

    let error = owned_by_root(&inside, 0).unwrap_err().to_string();

    fs::set_permissions(&closed, Permissions::from_mode(0o700)).unwrap();
    assert!(
        error.starts_with(&format!("cannot read {}: ", inside.display())),
        "{error}"
    );
}

#[test]
fn root_judges_a_link_by_its_own_owner() {
    // A link of the user's to a directory of root's: the user could point
    // it elsewhere once root wrote through it.
    let (dir, _path) = place();
    let link = dir.path().join("config");
    symlink("/", &link).unwrap();
    let owner = fs::symlink_metadata(&link).unwrap().uid();

    let error = owned_by_root(&link.join("rakitra"), 0)
        .unwrap_err()
        .to_string();

    assert_eq!(
        error,
        format!(
            "{} belongs to user {owner}, not to root; run rakitra as root with root's own \
             home, such as with sudo -i",
            link.display()
        )
    );
}
