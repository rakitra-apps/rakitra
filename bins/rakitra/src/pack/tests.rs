use std::ffi::OsStr;
use std::fs::{self, File, Permissions};
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::process::Command;

use flate2::read::GzDecoder;
use rakitra_build::{Extract, Symlinks, extract_tar_gz};
use rakitra_testkit::{PrivateDir, private_dir};

use super::{Exact, open, scan, special, stays_inside, write};

/// What rakitrad lets an upload unpack to.
const AS_RAKITRAD: Extract = Extract {
    max_bytes: 2_147_483_648,
    max_entries: 200_000,
    strip: 0,
    symlinks: Symlinks::Inside,
};

fn put(root: &Path, path: &str, content: &[u8]) {
    let file = root.join(path);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, content).unwrap();
}

fn packed(root: &Path) -> Vec<u8> {
    let tree = scan(root).unwrap();
    let mut out = Vec::new();
    write(&tree, &mut out).unwrap();
    out
}

/// The path of each entry, in order, and its mode, uid, gid and mtime.
fn headers(archive: &[u8]) -> Vec<(String, u32, u64, u64, u64)> {
    let mut archive = tar::Archive::new(GzDecoder::new(archive));
    archive
        .entries()
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            let header = entry.header();
            (
                entry.path().unwrap().to_string_lossy().into_owned(),
                header.mode().unwrap(),
                header.uid().unwrap(),
                header.gid().unwrap(),
                header.mtime().unwrap(),
            )
        })
        .collect()
}

fn unpacked(archive: &[u8]) -> PrivateDir {
    let dest = private_dir().unwrap();
    extract_tar_gz(archive, dest.path(), &AS_RAKITRAD).unwrap();
    dest
}

fn failure(root: &Path) -> String {
    scan(root).unwrap_err()
}

// --- what is sent --------------------------------------------------------

#[test]
fn a_directory_unpacks_on_rakitrad_as_it_is_here() {
    let src = private_dir().unwrap();
    let root = src.path();
    put(root, "main.go", b"package main\n");
    put(root, "public/assets/app.css", b"body{}");
    put(root, "bin/start", b"#!/bin/sh\n");
    fs::set_permissions(root.join("bin/start"), Permissions::from_mode(0o750)).unwrap();
    fs::create_dir(root.join("empty")).unwrap();
    symlink("public/assets/app.css", root.join("style.css")).unwrap();
    let long = format!("{}/{}.txt", "d".repeat(90), "f".repeat(90));
    put(root, &long, b"long");
    let target = long.clone();
    symlink(&target, root.join("to-long")).unwrap();

    let dest = unpacked(&packed(root));
    let dest = dest.path();

    assert_eq!(fs::read(dest.join("main.go")).unwrap(), b"package main\n");
    assert_eq!(
        fs::read(dest.join("public/assets/app.css")).unwrap(),
        b"body{}"
    );
    assert_eq!(fs::read(dest.join(&long)).unwrap(), b"long");
    let runs = fs::metadata(dest.join("bin/start"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(runs & 0o111, 0o111, "{runs:o}");
    let plain = fs::metadata(dest.join("main.go"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(plain & 0o111, 0, "{plain:o}");
    assert!(dest.join("empty").is_dir());
    assert_eq!(
        fs::read_link(dest.join("style.css")).unwrap(),
        Path::new("public/assets/app.css")
    );
    assert_eq!(
        fs::read_link(dest.join("to-long")).unwrap(),
        Path::new(&target)
    );
}

#[test]
fn git_data_is_left_out_wherever_it_is() {
    let src = private_dir().unwrap();
    let root = src.path();
    put(root, ".git/HEAD", b"ref: refs/heads/main\n");
    put(root, "vendor/lib/.git", b"gitdir: ../../.git/modules/lib\n");
    put(root, "vendor/lib/lib.go", b"package lib\n");
    put(root, ".gitignore", b"target/\n");

    let paths: Vec<String> = headers(&packed(root)).into_iter().map(|h| h.0).collect();

    assert_eq!(
        paths,
        [".gitignore", "vendor", "vendor/lib", "vendor/lib/lib.go"]
    );
}

#[test]
fn entries_come_by_name_each_directory_before_what_it_holds() {
    let src = private_dir().unwrap();
    let root = src.path();
    put(root, "b/z", b"");
    put(root, "b/a", b"");
    put(root, "a", b"");
    put(root, "c/d/e", b"");

    let paths: Vec<String> = headers(&packed(root)).into_iter().map(|h| h.0).collect();

    assert_eq!(paths, ["a", "b", "b/a", "b/z", "c", "c/d", "c/d/e"]);
}

#[test]
fn headers_carry_no_owner_and_no_time_so_the_same_tree_packs_the_same() {
    let src = private_dir().unwrap();
    let root = src.path();
    put(root, "run", b"x");
    fs::set_permissions(root.join("run"), Permissions::from_mode(0o700)).unwrap();
    put(root, "dir/note", b"y");
    fs::set_permissions(root.join("dir/note"), Permissions::from_mode(0o600)).unwrap();

    let first = packed(root);
    let entries = headers(&first);

    assert_eq!(packed(root), first);
    let mtime = entries[0].4;
    assert_eq!(
        entries,
        [
            ("dir".to_owned(), 0o755, 0, 0, mtime),
            ("dir/note".to_owned(), 0o644, 0, 0, mtime),
            ("run".to_owned(), 0o755, 0, 0, mtime),
        ]
    );
    let file_time = fs::metadata(root.join("run"))
        .unwrap()
        .modified()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    assert_ne!(mtime, file_time);
}

#[test]
fn a_symlinked_directory_is_packed_as_the_directory() {
    let src = private_dir().unwrap();
    put(src.path(), "real/index.html", b"<p>hi</p>");
    let link = src.path().join("site");
    symlink(src.path().join("real"), &link).unwrap();

    let dest = unpacked(&packed(&link));

    assert_eq!(
        fs::read(dest.path().join("index.html")).unwrap(),
        b"<p>hi</p>"
    );
}

// --- what is refused before sending ---------------------------------------

#[test]
fn an_empty_directory_is_refused() {
    let src = private_dir().unwrap();

    assert_eq!(failure(src.path()), "the directory is empty");
}

#[test]
fn a_directory_with_only_git_data_is_refused_as_empty() {
    let src = private_dir().unwrap();
    put(src.path(), ".git/HEAD", b"ref: refs/heads/main\n");

    assert_eq!(failure(src.path()), "the directory is empty");
}

#[test]
fn a_file_that_cannot_be_read_is_refused() {
    let src = private_dir().unwrap();
    put(src.path(), "app/secret", b"x");
    fs::set_permissions(src.path().join("app/secret"), Permissions::from_mode(0o000)).unwrap();

    let error = failure(src.path());

    assert!(error.starts_with("cannot read "), "{error}");
    assert!(error.contains("app/secret: "), "{error}");
}

#[test]
fn a_symlink_out_of_the_directory_is_refused() {
    for target in [
        "/usr/bin/python3",
        "../../outside",
        "a/../../outside",
        "./a",
    ] {
        let src = private_dir().unwrap();
        fs::create_dir(src.path().join("a")).unwrap();
        symlink(target, src.path().join("a/link")).unwrap();

        let error = failure(src.path());

        assert!(
            error.ends_with("a/link leads out of the directory, which rakitrad does not take"),
            "{target}: {error}"
        );
    }
}

#[test]
fn a_symlink_target_that_is_not_utf_8_is_refused() {
    let src = private_dir().unwrap();
    symlink(OsStr::from_bytes(b"\xff"), src.path().join("link")).unwrap();

    let error = failure(src.path());

    assert!(
        error.ends_with("link: the symlink target is not UTF-8"),
        "{error}"
    );
}

#[test]
fn a_symlink_that_climbs_but_stays_inside_is_taken() {
    let src = private_dir().unwrap();
    put(src.path(), "lib/main.js", b"1");
    fs::create_dir_all(src.path().join("node/bin")).unwrap();
    symlink("../../lib/main.js", src.path().join("node/bin/main")).unwrap();

    let dest = unpacked(&packed(src.path()));

    assert_eq!(fs::read(dest.path().join("node/bin/main")).unwrap(), b"1");
}

#[test]
fn symlink_targets_are_held_to_the_rule_rakitrad_unpacks_with() {
    for (depth, target, inside) in [
        (0, "a", true),
        (0, "a/b/c", true),
        (1, "../a", true),
        (2, "../../a", true),
        (1, "../../a", false),
        (0, "../a", false),
        (1, "..", false),
        (0, ".", false),
        (0, "a/./b", false),
        (2, "a/../b", false),
        (0, "a//b", false),
        (0, "a/", false),
        (0, "/etc/passwd", false),
        (0, "a\nb", false),
        (0, &"a".repeat(1024), true),
        (0, &"a".repeat(1025), false),
    ] {
        assert_eq!(stays_inside(depth, target), inside, "{depth} {target}");
    }
}

#[test]
fn a_missing_directory_is_refused() {
    let src = private_dir().unwrap();

    let error = failure(&src.path().join("gone"));

    assert!(error.starts_with("cannot read the directory: "), "{error}");
}

#[test]
fn a_file_is_not_a_directory() {
    let src = private_dir().unwrap();
    put(src.path(), "app.tar.gz", b"");

    assert_eq!(failure(&src.path().join("app.tar.gz")), "not a directory");
}

#[test]
fn a_fifo_in_the_tree_is_refused_without_being_opened() {
    let src = private_dir().unwrap();
    let fifo = src.path().join("sub/pipe");
    fs::create_dir(src.path().join("sub")).unwrap();
    let made = Command::new("mkfifo").arg(&fifo).status().unwrap();
    assert!(made.success());

    let error = failure(src.path());

    assert!(
        error.ends_with("sub/pipe is a FIFO, which rakitrad does not take"),
        "{error}"
    );
}

#[test]
fn a_socket_in_the_tree_is_refused() {
    let src = private_dir().unwrap();
    let _listener = UnixListener::bind(src.path().join("app.sock")).unwrap();

    let error = failure(src.path());

    assert!(
        error.ends_with("app.sock is a socket, which rakitrad does not take"),
        "{error}"
    );
}

#[test]
fn a_device_is_called_a_device() {
    let null = fs::symlink_metadata("/dev/null").unwrap().file_type();

    assert_eq!(special(null), "a device");
}

#[test]
fn a_name_that_is_not_utf_8_is_refused() {
    let src = private_dir().unwrap();
    fs::write(src.path().join(OsStr::from_bytes(b"caf\xe9")), b"").unwrap();

    let error = failure(src.path());

    assert!(error.ends_with(": the name is not UTF-8"), "{error}");
}

#[test]
fn a_name_rakitrad_refuses_is_refused_and_shown_cleaned() {
    let src = private_dir().unwrap();
    put(src.path(), "bad\nname", b"");

    let error = failure(src.path());

    assert!(error.contains("bad\u{fffd}name: "), "{error}");
    assert!(!error.contains('\n'), "{error}");
}

#[test]
fn a_path_longer_than_rakitrad_takes_is_refused() {
    let src = private_dir().unwrap();
    let deep = vec!["d".repeat(200); 6].join("/");
    put(src.path(), &format!("{deep}/file"), b"");

    let error = failure(src.path());

    assert!(error.contains("1024"), "{error}");
}

#[test]
fn a_directory_that_cannot_be_read_is_refused() {
    let src = private_dir().unwrap();
    let locked = src.path().join("locked");
    fs::create_dir(&locked).unwrap();
    fs::set_permissions(&locked, Permissions::from_mode(0o000)).unwrap();

    let error = failure(src.path());

    fs::set_permissions(&locked, Permissions::from_mode(0o700)).unwrap();
    assert!(error.starts_with("cannot read "), "{error}");
    assert!(error.contains("locked: "), "{error}");
}

// --- what changes while it is sent ----------------------------------------

fn changed_after_scan(change: impl FnOnce(&Path)) -> io::Error {
    let src = private_dir().unwrap();
    put(src.path(), "a/file", b"content");
    symlink("a/file", src.path().join("link")).unwrap();
    let tree = scan(src.path()).unwrap();
    change(src.path());
    write(&tree, &mut Vec::new()).unwrap_err()
}

#[test]
fn a_file_that_became_a_directory_stops_the_upload() {
    let error = changed_after_scan(|root| {
        fs::remove_file(root.join("a/file")).unwrap();
        fs::create_dir(root.join("a/file")).unwrap();
    });

    assert_eq!(
        error.to_string(),
        "a/file changed while the archive was made"
    );
}

#[test]
fn a_directory_that_became_a_file_stops_the_upload() {
    let error = changed_after_scan(|root| {
        fs::remove_dir_all(root.join("a")).unwrap();
        fs::write(root.join("a"), b"").unwrap();
    });

    assert_eq!(error.to_string(), "a changed while the archive was made");
}

#[test]
fn a_symlink_that_became_a_file_stops_the_upload() {
    let error = changed_after_scan(|root| {
        fs::remove_file(root.join("link")).unwrap();
        fs::write(root.join("link"), b"").unwrap();
    });

    assert_eq!(error.to_string(), "link changed while the archive was made");
}

#[test]
fn a_file_that_became_a_symlink_out_of_the_tree_is_not_followed() {
    let error = changed_after_scan(|root| {
        fs::remove_file(root.join("a/file")).unwrap();
        symlink("/etc/passwd", root.join("a/file")).unwrap();
    });

    assert_eq!(
        error.to_string(),
        "a/file changed while the archive was made"
    );
}

#[test]
fn a_symlink_pointed_out_of_the_tree_after_the_scan_stops_the_upload() {
    let out = changed_after_scan(|root| {
        fs::remove_file(root.join("link")).unwrap();
        symlink("/etc", root.join("link")).unwrap();
    });
    let unreadable = changed_after_scan(|root| {
        fs::remove_file(root.join("link")).unwrap();
        symlink(OsStr::from_bytes(b"\xff"), root.join("link")).unwrap();
    });

    for error in [out, unreadable] {
        assert_eq!(error.to_string(), "link changed while the archive was made");
    }
}

#[test]
fn an_entry_gone_since_the_scan_stops_the_upload() {
    let error = changed_after_scan(|root| fs::remove_file(root.join("link")).unwrap());

    assert_eq!(error.kind(), io::ErrorKind::NotFound);
    assert!(error.to_string().starts_with("link: "), "{error}");
}

#[test]
fn a_file_is_opened_only_if_it_is_the_one_seen() {
    let src = private_dir().unwrap();
    put(src.path(), "one", b"1");
    put(src.path(), "two", b"2");
    let one = fs::symlink_metadata(src.path().join("one")).unwrap();

    assert!(open(&src.path().join("two"), &one).unwrap().is_none());
    let (mut file, _) = open(&src.path().join("one"), &one).unwrap().unwrap();
    let mut content = String::new();
    file.read_to_string(&mut content).unwrap();
    assert_eq!(content, "1");
}

/// What [`write`] sends of one file, here with a short message.
type Sent = io::Take<Exact<'static, fn() -> io::Error>>;

fn exact(content: &[u8], length: u64) -> (PrivateDir, Sent) {
    static CHANGED: fn() -> io::Error = || io::Error::other("it changed");
    let dir = private_dir().unwrap();
    put(dir.path(), "file", content);
    let file = File::open(dir.path().join("file")).unwrap();
    let reader = Exact {
        file,
        changed: &CHANGED,
    }
    .take(length);
    (dir, reader)
}

#[test]
fn a_file_shorter_than_its_header_fails_where_it_ends() {
    let (_dir, mut reader) = exact(b"abc", 5);
    let mut read = Vec::new();

    let error = reader.read_to_end(&mut read).unwrap_err();

    assert_eq!(error.to_string(), "it changed");
    assert_eq!(read, b"abc");
}

#[test]
fn a_file_that_grew_is_cut_at_its_header_length() {
    let (_dir, mut reader) = exact(b"abcdef", 4);
    let mut read = Vec::new();

    reader.read_to_end(&mut read).unwrap();

    assert_eq!(read, b"abcd");
}

#[test]
fn reading_into_nothing_reads_nothing() {
    let (_dir, mut reader) = exact(b"abc", 3);

    assert_eq!(reader.read(&mut []).unwrap(), 0);
    assert_eq!(reader.read(&mut [0; 8]).unwrap(), 3);
    assert_eq!(reader.read(&mut [0; 8]).unwrap(), 0);
}

#[test]
fn a_failing_sink_stops_the_archive() {
    struct Broken;
    impl Write for Broken {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::other("the sink broke"))
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let src = private_dir().unwrap();
    put(src.path(), "big", &vec![7; 1 << 20]);
    let tree = scan(src.path()).unwrap();

    let error = write(&tree, &mut Broken).unwrap_err();

    assert_eq!(error.to_string(), "the sink broke");
}
