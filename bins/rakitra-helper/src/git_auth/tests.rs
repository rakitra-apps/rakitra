use std::os::unix::fs::PermissionsExt as _;

use super::*;
use crate::system::tests::{Fixture, app, own};

fn auth(username: &str, token: &str) -> GitAuth {
    GitAuth {
        username: username.parse().unwrap(),
        token: token.parse().unwrap(),
    }
}

fn encode(bytes: &[u8]) -> String {
    let mut out = String::new();
    encode_base64(bytes, &mut out);
    out
}

/// Decodes base64 independently of the encoder: through the position of
/// each character in RFC 4648's table.
fn decode(text: &str) -> Vec<u8> {
    let table = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut bits = 0u32;
    let mut count = 0u32;
    let mut out = Vec::new();
    for character in text.chars().filter(|character| *character != '=') {
        bits = (bits << 6) | u32::try_from(table.find(character).unwrap()).unwrap();
        count = count.wrapping_add(6);
        if count >= 8 {
            count = count.wrapping_sub(8);
            out.push(u8::try_from((bits >> count) & 0xff).unwrap());
        }
    }
    out
}

fn mode(path: &Path) -> u32 {
    std::fs::symlink_metadata(path)
        .unwrap()
        .permissions()
        .mode()
        & 0o7777
}

/// A credentials file a helper that stopped left behind.
fn left_behind(fixture: &Fixture, app: &str) -> PathBuf {
    let path = dir(fixture).join(format!("{app}.env"));
    std::fs::write(&path, "GIT_CONFIG_KEY_5=http.extraHeader\n").unwrap();
    path
}

fn dir(fixture: &Fixture) -> PathBuf {
    fixture.system.paths.git_auth.clone()
}

#[test]
fn base64_follows_the_rfc_4648_vectors() {
    for (plain, encoded) in [
        ("", ""),
        ("f", "Zg=="),
        ("fo", "Zm8="),
        ("foo", "Zm9v"),
        ("foob", "Zm9vYg=="),
        ("fooba", "Zm9vYmE="),
        ("foobar", "Zm9vYmFy"),
    ] {
        assert_eq!(encode(plain.as_bytes()), encoded, "{plain:?}");
    }
}

#[test]
fn base64_of_every_byte_decodes_back() {
    let every: Vec<u8> = (0..=255).collect();
    for length in 0..=every.len() {
        let bytes = &every[..length];
        let encoded = encode(bytes);
        assert_eq!(encoded.len(), length.div_ceil(3) * 4);
        assert_eq!(decode(&encoded), bytes);
    }
    for byte in 0..=255u8 {
        for bytes in [vec![byte], vec![byte, !byte], vec![!byte, byte, byte]] {
            assert_eq!(decode(&encode(&bytes)), bytes);
        }
    }
    assert_eq!(encode(&[0xfb, 0xff, 0xbf]), "+/+/");
}

#[test]
fn the_file_sets_the_header_after_the_helpers_own_configuration() {
    let text = contents(&auth("x-access-token", "ghp_abc"));

    assert_eq!(
        text.as_str(),
        "GIT_CONFIG_KEY_5=http.extraHeader\n\
         GIT_CONFIG_VALUE_5=\"Authorization: Basic eC1hY2Nlc3MtdG9rZW46Z2hwX2FiYw==\"\n"
    );
    assert_eq!(CONFIG_INDEX, 5);
}

#[test]
fn the_file_is_written_in_one_allocation_whatever_the_length() {
    // A buffer that grows leaves a copy of the secret behind.
    for length in [1, 2, 3, 4, 100, 1022, 1023, 1024] {
        for username in ["a", "ab", "abc", &"u".repeat(64)] {
            let token = "t".repeat(length);
            let text = contents(&auth(username, &token));
            assert_eq!(text.capacity(), text.len(), "{username} {length}");
            let value = text
                .split("Basic ")
                .nth(1)
                .unwrap()
                .trim_end_matches("\"\n");
            assert_eq!(decode(value), format!("{username}:{token}").as_bytes());
        }
    }
}

#[test]
fn the_tokens_characters_never_need_escaping() {
    // `"`, `\`, `$`, `%` and `'` in a token stay inside the base64.
    let text = contents(&auth("bot", r#"a"b\c$d%e'f`g"#));

    let value = text.lines().nth(1).unwrap();
    let encoded = value
        .strip_prefix("GIT_CONFIG_VALUE_5=\"Authorization: Basic ")
        .unwrap()
        .strip_suffix('"')
        .unwrap();
    assert!(
        encoded
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/' | b'='))
    );
    assert_eq!(text.lines().count(), 2);
}

#[tokio::test]
async fn credentials_are_written_root_only_and_removed_once_dropped() {
    let fixture = Fixture::new();

    let credentials = write(&fixture.system, &app(), &auth("bot", "ghp_abc"))
        .await
        .unwrap();

    let path = dir(&fixture).join("web.env");
    assert_eq!(credentials.path(), path);
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        contents(&auth("bot", "ghp_abc")).as_str()
    );
    assert_eq!(mode(&path), 0o600);
    assert_eq!(mode(&dir(&fixture)), 0o700);
    assert_eq!(mode(dir(&fixture).parent().unwrap()), 0o700);
    drop(credentials);
    assert!(!path.exists());
    // Dropping once the file is gone is fine.
    drop(Credentials { path });
}

#[tokio::test]
async fn credentials_replace_a_file_left_behind_without_following_a_link() {
    let fixture = Fixture::new();
    // The directories, as a first clone makes them.
    drop(
        write(&fixture.system, &app(), &auth("bot", "ghp_one"))
            .await
            .unwrap(),
    );
    let path = left_behind(&fixture, "web");
    let elsewhere = fixture.dir.path().join("elsewhere");
    std::fs::write(&elsewhere, "keep").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();

    let second = write(&fixture.system, &app(), &auth("bot", "ghp_two"))
        .await
        .unwrap();
    assert!(
        std::fs::read_to_string(&path)
            .unwrap()
            .contains(&encode(b"bot:ghp_two"))
    );
    assert_eq!(mode(&path), 0o600);
    drop(second);

    std::os::unix::fs::symlink(&elsewhere, &path).unwrap();
    let third = write(&fixture.system, &app(), &auth("bot", "ghp_three"))
        .await
        .unwrap();
    assert!(std::fs::symlink_metadata(&path).unwrap().is_file());
    assert_eq!(std::fs::read_to_string(&elsewhere).unwrap(), "keep");
    drop(third);
}

#[tokio::test]
async fn credentials_are_refused_in_a_directory_others_may_enter() {
    let fixture = Fixture::new();
    let parent = dir(&fixture).parent().unwrap().to_owned();
    std::fs::create_dir_all(dir(&fixture)).unwrap();
    std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::set_permissions(dir(&fixture), std::fs::Permissions::from_mode(0o755)).unwrap();

    let failure = write(&fixture.system, &app(), &auth("bot", "ghp_abc"))
        .await
        .unwrap_err();

    assert_eq!(failure.reason, HelperFailure::Io);
    assert_eq!(
        failure.detail,
        format!(
            "{} is not a directory only the helper may enter",
            dir(&fixture).display()
        )
    );
    assert!(!dir(&fixture).join("web.env").exists());

    // The parent is checked as well.
    std::fs::set_permissions(dir(&fixture), std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o711)).unwrap();
    let failure = write(&fixture.system, &app(), &auth("bot", "ghp_abc"))
        .await
        .unwrap_err();
    assert!(failure.detail.starts_with(&parent.display().to_string()));
}

#[tokio::test]
async fn credentials_are_refused_through_a_symlinked_directory() {
    let fixture = Fixture::new();
    let parent = dir(&fixture).parent().unwrap().to_owned();
    let real = fixture.dir.path().join("real");
    std::fs::create_dir(&real).unwrap();
    std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::create_dir(&parent).unwrap();
    std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::os::unix::fs::symlink(&real, dir(&fixture)).unwrap();

    let failure = write(&fixture.system, &app(), &auth("bot", "ghp_abc"))
        .await
        .unwrap_err();

    assert_eq!(failure.reason, HelperFailure::Io);
    assert_eq!(std::fs::read_dir(&real).unwrap().count(), 0);
}

#[tokio::test]
async fn credentials_are_refused_in_a_directory_of_another_owner() {
    let mut fixture = Fixture::new();
    fixture.system.helper_uid = own().uid.wrapping_add(1);

    let failure = write(&fixture.system, &app(), &auth("bot", "ghp_abc"))
        .await
        .unwrap_err();

    assert_eq!(failure.reason, HelperFailure::Io);
}

#[tokio::test]
async fn credentials_that_cannot_be_written_are_an_io_failure() {
    let mut fixture = Fixture::new();
    // A file where a directory above the parent should be.
    let file = fixture.dir.path().join("file");
    std::fs::write(&file, "").unwrap();
    fixture.system.paths.git_auth = file.join("run/git");

    let failure = write(&fixture.system, &app(), &auth("bot", "ghp_abc"))
        .await
        .unwrap_err();

    assert_eq!(failure.reason, HelperFailure::Io);
    assert!(
        failure.detail.starts_with("creating "),
        "{}",
        failure.detail
    );
}

#[tokio::test]
async fn starting_removes_every_credential_left_behind() {
    let fixture = Fixture::new();
    drop(
        write(&fixture.system, &app(), &auth("bot", "ghp_abc"))
            .await
            .unwrap(),
    );
    for app in ["web", "api"] {
        left_behind(&fixture, app);
    }
    assert_eq!(std::fs::read_dir(dir(&fixture)).unwrap().count(), 2);

    fixture.system.tidy().await.unwrap();

    assert_eq!(std::fs::read_dir(dir(&fixture)).unwrap().count(), 0);
    // Without the directory there is nothing to remove.
    std::fs::remove_dir(dir(&fixture)).unwrap();
    fixture.system.tidy().await.unwrap();
}

#[tokio::test]
async fn starting_removes_credentials_even_when_other_leftovers_fail() {
    let fixture = Fixture::new();
    drop(
        write(&fixture.system, &app(), &auth("bot", "ghp_abc"))
            .await
            .unwrap(),
    );
    let path = left_behind(&fixture, "web");
    // A units "directory" that cannot be listed.
    std::fs::remove_dir(&fixture.system.paths.units).unwrap();
    std::fs::write(&fixture.system.paths.units, "").unwrap();

    assert!(fixture.system.tidy().await.is_err());

    assert!(!path.exists());
}

#[test]
fn leftovers_behind_a_link_or_an_open_directory_are_left_alone() {
    let root = tempfile::tempdir().unwrap();
    let uid = own().uid;
    let parent = root.path().join("run");
    let git = parent.join("git");
    let real = root.path().join("real");
    for made in [&parent, &real] {
        std::fs::create_dir(made).unwrap();
        std::fs::set_permissions(made, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    std::fs::write(real.join("keep.env"), "").unwrap();
    std::os::unix::fs::symlink(&real, &git).unwrap();

    remove_left(&git, uid).unwrap();
    assert!(real.join("keep.env").exists());

    std::fs::remove_file(&git).unwrap();
    std::fs::create_dir(&git).unwrap();
    std::fs::write(git.join("web.env"), "").unwrap();
    std::fs::set_permissions(&git, std::fs::Permissions::from_mode(0o755)).unwrap();
    remove_left(&git, uid).unwrap();
    assert!(git.join("web.env").exists());

    std::fs::set_permissions(&git, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o755)).unwrap();
    remove_left(&git, uid).unwrap();
    assert!(git.join("web.env").exists());

    std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o700)).unwrap();
    remove_left(&git, uid).unwrap();
    assert!(!git.join("web.env").exists());
}

#[test]
fn leftovers_that_cannot_go_keep_none_of_the_others() {
    let root = tempfile::tempdir().unwrap();
    let parent = root.path().join("run");
    let git = parent.join("git");
    for made in [&parent, &git] {
        std::fs::create_dir(made).unwrap();
        std::fs::set_permissions(made, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    // A directory is no file to remove.
    for name in ["a.env", "m.env", "z.env"] {
        std::fs::write(git.join(name), "").unwrap();
    }
    std::fs::create_dir(git.join("b.env")).unwrap();
    std::fs::create_dir(git.join("y.env")).unwrap();

    let failure = remove_left(&git, own().uid).unwrap_err();

    assert_eq!(failure.reason, HelperFailure::Io);
    assert!(
        failure.detail.starts_with("removing "),
        "{}",
        failure.detail
    );
    let mut left: Vec<_> = std::fs::read_dir(&git)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    left.sort();
    assert_eq!(left, ["b.env", "y.env"]);
}

#[test]
fn leftovers_under_a_path_that_cannot_be_looked_at_are_a_failure() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("file");
    std::fs::write(&file, "").unwrap();

    // The parent's own parent is a file: not "missing", but unreadable.
    let failure = remove_left(&file.join("run/git"), own().uid).unwrap_err();

    assert_eq!(failure.reason, HelperFailure::Io);
    assert!(
        failure.detail.starts_with("looking at "),
        "{}",
        failure.detail
    );
}

#[test]
fn dropping_credentials_warns_only_when_the_file_stays() {
    let root = tempfile::tempdir().unwrap();
    let log = rakitra_testkit::log::capture();

    let written = root.path().join("web.env");
    std::fs::write(&written, "secret").unwrap();
    drop(Credentials {
        path: written.clone(),
    });
    assert!(!written.exists());
    drop(Credentials {
        path: root.path().join("gone.env"),
    });
    assert_eq!(log.text(), "");

    // A directory is no file to remove.
    let stuck = root.path().join("stuck.env");
    std::fs::create_dir(&stuck).unwrap();
    drop(Credentials {
        path: stuck.clone(),
    });
    let text = log.text();
    assert!(text.contains("WARN"), "{text}");
    assert!(
        text.contains("removing a repository's credentials failed"),
        "{text}"
    );
    assert!(text.contains(&stuck.display().to_string()), "{text}");
}

#[test]
fn the_real_directory_is_on_run() {
    assert_eq!(DIR, "/run/rakitra-helper/git");
    assert_eq!(
        file_path(Path::new(DIR), &app()),
        Path::new("/run/rakitra-helper/git/web.env")
    );
}
