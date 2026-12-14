use std::collections::VecDeque;
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;

use flate2::Compression;
use flate2::write::GzEncoder;
use tar::{Builder, Header};
use tempfile::TempDir;

use super::*;

const OPTIONS: Extract = Extract {
    max_bytes: 1024 * 1024,
    max_entries: 100,
    strip: 0,
    symlinks: Symlinks::Inside,
};

/// An entry written byte by byte, so that the tests can write what
/// `tar::Builder` would refuse to.
struct Raw<'a> {
    name: &'a [u8],
    kind: EntryType,
    mode: u32,
    data: &'a [u8],
    link: &'a [u8],
}

const fn raw(name: &[u8], kind: EntryType) -> Raw<'_> {
    Raw {
        name,
        kind,
        mode: 0o644,
        data: b"",
        link: b"",
    }
}

fn gz(entries: &[Raw<'_>]) -> Vec<u8> {
    let mut builder = Builder::new(Vec::new());
    for entry in entries {
        let mut header = Header::new_gnu();
        let old = header.as_old_mut();
        let name = old.name.get_mut(..entry.name.len()).expect("name too long");
        name.copy_from_slice(entry.name);
        let link = old
            .linkname
            .get_mut(..entry.link.len())
            .expect("link too long");
        link.copy_from_slice(entry.link);
        header.set_entry_type(entry.kind);
        header.set_mode(entry.mode);
        header.set_size(u64::try_from(entry.data.len()).unwrap_or(0));
        header.set_cksum();
        builder.append(&header, entry.data).unwrap();
    }
    compress(&builder.into_inner().unwrap())
}

fn compress(tar: &[u8]) -> Vec<u8> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(tar).unwrap();
    encoder.finish().unwrap()
}

/// One pax record: its length, counting the digits of the length itself.
fn pax_record(key: &str, value: &str) -> Vec<u8> {
    let record = format!(" {key}={value}\n");
    let mut digits: usize = 1;
    loop {
        let total = digits.saturating_add(record.len());
        if total.to_string().len() == digits {
            return format!("{total}{record}").into_bytes();
        }
        digits = digits.saturating_add(1);
    }
}

fn extract(archive: &[u8], options: &Extract) -> (TempDir, Result<Extracted, ArchiveError>) {
    let dest = tempfile::tempdir().unwrap();
    let result = extract_tar_gz(archive, dest.path(), options);
    (dest, result)
}

fn mode(path: &Path) -> u32 {
    fs::symlink_metadata(path).unwrap().mode() & 0o7777
}

#[test]
fn files_directories_and_inside_symlinks_are_extracted_with_plain_modes() {
    let archive = gz(&[
        raw(b"node-v1/", EntryType::Directory),
        raw(b"node-v1/bin/", EntryType::Directory),
        Raw {
            mode: 0o4755,
            data: b"#!node",
            ..raw(b"./node-v1/bin/node", EntryType::Regular)
        },
        Raw {
            mode: 0o2666,
            data: b"readme",
            ..raw(b"node-v1/lib/deep/README", EntryType::Regular)
        },
        Raw {
            link: b"../lib/deep/README",
            ..raw(b"node-v1/bin/readme", EntryType::Symlink)
        },
        raw(b"node-v1/empty", EntryType::Continuous),
    ]);
    let (dest, result) = extract(
        &archive,
        &Extract {
            strip: 1,
            ..OPTIONS
        },
    );
    let done = result.unwrap();
    assert_eq!(
        done,
        Extracted {
            entries: 6,
            bytes: 12
        }
    );
    let root = dest.path();
    assert_eq!(
        fs::read(root.join("bin/node")).ok().as_deref(),
        Some(&b"#!node"[..])
    );
    assert_eq!(mode(&root.join("bin/node")), 0o755);
    assert_eq!(mode(&root.join("lib/deep/README")), 0o644);
    assert_eq!(mode(&root.join("lib/deep")), 0o755);
    assert_eq!(mode(&root.join("bin")), 0o755);
    assert_eq!(
        fs::read(root.join("bin/readme")).ok().as_deref(),
        Some(&b"readme"[..])
    );
    assert_eq!(fs::read(root.join("empty")).ok().as_deref(), Some(&b""[..]));
    assert!(!root.join("node-v1").exists());
}

#[test]
fn paths_that_are_not_plain_and_relative_are_refused() {
    for name in [
        &b"/etc/passwd"[..],
        b"../escape",
        b"a/../../escape",
        b"a//b",
        b"a/./b",
        b"a\nb",
        b"\xff\xfe",
        b"",
        b"./",
    ] {
        let archive = gz(&[Raw {
            data: b"x",
            ..raw(name, EntryType::Regular)
        }]);
        let (dest, result) = extract(&archive, &OPTIONS);
        assert!(
            matches!(result, Err(ArchiveError::BadPath)),
            "{name:?}: {result:?}"
        );
        assert_eq!(fs::read_dir(dest.path()).map(Iterator::count).ok(), Some(0));
    }
}

#[test]
fn stripping_drops_the_top_directory_but_not_a_file_beside_it() {
    let archive = gz(&[
        raw(b"go/", EntryType::Directory),
        raw(b"./", EntryType::Directory),
    ]);
    let (_dest, result) = extract(
        &archive,
        &Extract {
            strip: 1,
            ..OPTIONS
        },
    );
    assert!(result.is_ok());
    let archive = gz(&[raw(b"stray", EntryType::Regular)]);
    let (_dest, result) = extract(
        &archive,
        &Extract {
            strip: 1,
            ..OPTIONS
        },
    );
    assert!(matches!(result, Err(ArchiveError::BadPath)));
    let archive = gz(&[raw(b"go/x", EntryType::Regular)]);
    let (dest, result) = extract(
        &archive,
        &Extract {
            strip: 2,
            ..OPTIONS
        },
    );
    assert!(matches!(result, Err(ArchiveError::BadPath)));
    assert!(!dest.path().join("go").exists());
}

#[test]
fn links_devices_and_fifos_are_refused() {
    for (kind, what) in [
        (EntryType::Link, "hard link"),
        (EntryType::Char, "device"),
        (EntryType::Block, "device"),
        (EntryType::Fifo, "FIFO"),
        (EntryType::GNUSparse, "sparse file"),
        (EntryType::new(b'Z'), "entry of an unknown kind"),
    ] {
        let archive = gz(&[Raw {
            link: b"target",
            ..raw(b"x", kind)
        }]);
        let (_dest, result) = extract(&archive, &OPTIONS);
        match result {
            Err(error @ ArchiveError::Unsupported(found)) => {
                assert_eq!(found, what);
                assert!(error.to_string().contains(what));
            }
            other => panic!("{kind:?}: {other:?}"),
        }
    }
}

#[test]
fn symlinks_are_refused_or_kept_inside() {
    let inside = gz(&[Raw {
        link: b"target",
        ..raw(b"link", EntryType::Symlink)
    }]);
    let (_dest, result) = extract(
        &inside,
        &Extract {
            symlinks: Symlinks::Refuse,
            ..OPTIONS
        },
    );
    assert!(matches!(result, Err(ArchiveError::SymlinkRefused)));
    for target in [&b"/etc"[..], b"../x", b"a/../../x", b"", b"\xff"] {
        let archive = gz(&[Raw {
            link: target,
            ..raw(b"dir/link", EntryType::Symlink)
        }]);
        let (_dest, result) = extract(&archive, &OPTIONS);
        let ok = target == b"../x";
        assert_eq!(result.is_ok(), ok, "{target:?}: {result:?}");
        if !ok {
            assert!(matches!(result, Err(ArchiveError::SymlinkOutside)));
        }
    }
}

#[test]
fn nothing_is_written_through_a_symlink() {
    for second in [
        Raw {
            data: b"pwned",
            ..raw(b"lib/passwd", EntryType::Regular)
        },
        raw(b"lib/sub/", EntryType::Directory),
        raw(b"lib/", EntryType::Directory),
        Raw {
            data: b"over",
            ..raw(b"lib", EntryType::Regular)
        },
    ] {
        let archive = gz(&[
            raw(b"real/", EntryType::Directory),
            Raw {
                link: b"real",
                ..raw(b"lib", EntryType::Symlink)
            },
            second,
        ]);
        let (dest, result) = extract(&archive, &OPTIONS);
        assert!(
            matches!(result, Err(ArchiveError::ThroughSymlink)),
            "{result:?}"
        );
        assert_eq!(
            fs::read_dir(dest.path().join("real"))
                .map(Iterator::count)
                .ok(),
            Some(0)
        );
    }
}

#[test]
fn two_entries_on_one_path_fail_instead_of_overwriting() {
    let archive = gz(&[
        Raw {
            data: b"first",
            ..raw(b"a", EntryType::Regular)
        },
        Raw {
            data: b"second",
            ..raw(b"a", EntryType::Regular)
        },
    ]);
    let (dest, result) = extract(&archive, &OPTIONS);
    assert!(matches!(result, Err(ArchiveError::Write(_))));
    assert_eq!(
        fs::read(dest.path().join("a")).ok().as_deref(),
        Some(&b"first"[..])
    );
    let archive = gz(&[
        raw(b"a", EntryType::Regular),
        raw(b"a/b", EntryType::Regular),
    ]);
    assert!(matches!(
        extract(&archive, &OPTIONS).1,
        Err(ArchiveError::Write(_))
    ));
    let archive = gz(&[
        raw(b"a", EntryType::Regular),
        raw(b"a/", EntryType::Directory),
    ]);
    assert!(matches!(
        extract(&archive, &OPTIONS).1,
        Err(ArchiveError::Write(_))
    ));
}

#[test]
fn the_byte_limit_holds_exactly() {
    let data = [7_u8; 100];
    let archive = gz(&[
        Raw {
            data: &data,
            ..raw(b"a", EntryType::Regular)
        },
        Raw {
            data: &data,
            ..raw(b"b", EntryType::Regular)
        },
    ]);
    let (_dest, result) = extract(
        &archive,
        &Extract {
            max_bytes: 200,
            ..OPTIONS
        },
    );
    assert_eq!(result.ok().map(|done| done.bytes), Some(200));
    let (_dest, result) = extract(
        &archive,
        &Extract {
            max_bytes: 199,
            ..OPTIONS
        },
    );
    match result {
        Err(error @ ArchiveError::TooLarge { limit: 199 }) => {
            assert!(error.to_string().contains("199"));
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn the_entry_limit_holds_exactly() {
    let entries = [
        raw(b"a/", EntryType::Directory),
        raw(b"b/", EntryType::Directory),
    ];
    let archive = gz(&entries);
    assert!(
        extract(
            &archive,
            &Extract {
                max_entries: 2,
                ..OPTIONS
            }
        )
        .1
        .is_ok()
    );
    let (_dest, result) = extract(
        &archive,
        &Extract {
            max_entries: 1,
            ..OPTIONS
        },
    );
    assert!(matches!(
        result,
        Err(ArchiveError::TooManyEntries { limit: 1 })
    ));
}

#[test]
fn a_bomb_stops_at_the_stream_limit() {
    // A directory entry's data is skipped, not written, so only the bound
    // on the decompressed stream can stop it.
    let data = vec![0_u8; 64 * 1024];
    let archive = gz(&[Raw {
        data: &data,
        ..raw(b"dir/", EntryType::Directory)
    }]);
    let options = Extract {
        max_bytes: 1024,
        max_entries: 2,
        ..OPTIONS
    };
    let (_dest, result) = extract(&archive, &options);
    assert!(
        matches!(result, Err(ArchiveError::TooLarge { limit: 1024 })),
        "{result:?}"
    );
}

#[test]
fn what_is_not_a_tar_gz_is_a_read_error() {
    for bytes in [&b"not gzip"[..], &compress(b"not a tar archive at all")[..]] {
        let (_dest, result) = extract(bytes, &OPTIONS);
        assert!(matches!(result, Err(ArchiveError::Read(_))), "{result:?}");
    }
    // An empty tar is still its end-of-archive blocks.
    assert!(extract(&compress(&[0; 1024]), &OPTIONS).1.is_ok());
}

#[test]
fn an_archive_without_its_end_marker_is_cut_short() {
    let tar = tar_of("a", b"one");
    let header = tar.get(..512).unwrap();
    let entry = tar.get(..1024).unwrap();
    let mut one_zero_block = entry.to_vec();
    one_zero_block.extend([0; 512]);
    for (what, bytes, whole) in [
        ("nothing at all", &b""[..], false),
        ("an entry and no end", entry, false),
        ("only the first end block", &one_zero_block[..], true),
        ("both end blocks", &tar[..], true),
    ] {
        let (_dest, result) = extract(&compress(bytes), &OPTIONS);
        match result {
            Ok(_) => assert!(whole, "{what}"),
            Err(ArchiveError::Truncated) => assert!(!whole, "{what}"),
            other => panic!("{what}: {other:?}"),
        }
    }
    // Cut inside an entry, the tar itself reports it.
    let (_dest, result) = extract(&compress(header), &OPTIONS);
    assert!(matches!(result, Err(ArchiveError::Read(_))), "{result:?}");
    // Members split at an entry, with the last ones lost.
    let mut builder = Builder::new(Vec::new());
    for name in ["a", "b"] {
        let mut header = Header::new_gnu();
        header.set_size(3);
        header.set_mode(0o644);
        header.set_cksum();
        builder.append_data(&mut header, name, &b"one"[..]).unwrap();
    }
    let both = builder.into_inner().unwrap();
    let (_dest, result) = extract(&compress(both.get(..1024).unwrap()), &OPTIONS);
    assert!(matches!(result, Err(ArchiveError::Truncated)), "{result:?}");
}

#[test]
fn long_names_and_pax_paths_are_followed() {
    let long = format!("{}/file", "d".repeat(150));
    let pax = [pax_record("path", "from/pax"), pax_record("mtime", "1")].concat();
    let link_pax = pax_record("linkpath", "../pax/target");
    let mut long_name = long.clone().into_bytes();
    long_name.push(0);
    let archive = gz(&[
        Raw {
            data: &long_name,
            ..raw(b"././@LongLink", EntryType::GNULongName)
        },
        Raw {
            data: b"long",
            ..raw(b"short", EntryType::Regular)
        },
        Raw {
            data: &pax,
            ..raw(b"PaxHeader", EntryType::XHeader)
        },
        Raw {
            data: b"pax",
            ..raw(b"ignored", EntryType::Regular)
        },
        Raw {
            data: b"comment=x\n",
            ..raw(b"global", EntryType::XGlobalHeader)
        },
        Raw {
            data: b"../from/pax\0",
            ..raw(b"././@LongLink", EntryType::GNULongLink)
        },
        raw(b"links/a", EntryType::Symlink),
        Raw {
            data: &link_pax,
            ..raw(b"PaxHeader", EntryType::XHeader)
        },
        raw(b"links/b", EntryType::Symlink),
    ]);
    let (dest, result) = extract(&archive, &OPTIONS);
    result.unwrap();
    let root = dest.path();
    assert_eq!(
        fs::read(root.join(&long)).ok().as_deref(),
        Some(&b"long"[..])
    );
    assert_eq!(
        fs::read(root.join("from/pax")).ok().as_deref(),
        Some(&b"pax"[..])
    );
    assert!(!root.join("short").exists() && !root.join("ignored").exists());
    assert_eq!(
        fs::read(root.join("links/a")).ok().as_deref(),
        Some(&b"pax"[..])
    );
    assert_eq!(
        fs::read_link(root.join("links/b")).ok(),
        Some("../pax/target".into())
    );
}

#[test]
fn metadata_entries_are_capped_and_pax_size_is_refused() {
    let big = vec![b'a'; usize::try_from(MAX_META).unwrap_or(0) + 1];
    for kind in [
        EntryType::GNULongName,
        EntryType::GNULongLink,
        EntryType::XHeader,
        EntryType::XGlobalHeader,
    ] {
        let archive = gz(&[Raw {
            data: &big,
            ..raw(b"meta", kind)
        }]);
        let (_dest, result) = extract(&archive, &OPTIONS);
        assert!(
            matches!(result, Err(ArchiveError::MetaTooLarge)),
            "{kind:?}"
        );
    }
    let archive = gz(&[
        Raw {
            data: b"11 size=99\n",
            ..raw(b"PaxHeader", EntryType::XHeader)
        },
        raw(b"a", EntryType::Regular),
    ]);
    let (_dest, result) = extract(&archive, &OPTIONS);
    assert!(matches!(result, Err(ArchiveError::Unsupported("pax size"))));
    let archive = gz(&[Raw {
        data: b"zz path\n",
        ..raw(b"PaxHeader", EntryType::XHeader)
    }]);
    assert!(matches!(
        extract(&archive, &OPTIONS).1,
        Err(ArchiveError::Read(_))
    ));
}

#[test]
fn a_destination_that_cannot_be_written_is_a_write_error() {
    let archive = gz(&[raw(b"a/b", EntryType::Regular)]);
    let missing = Path::new("/nonexistent/rakitra-build-test");
    let result = extract_tar_gz(&archive[..], missing, &OPTIONS);
    assert!(matches!(result, Err(ArchiveError::Write(_))));
}

#[test]
fn the_fixed_limits_are_as_documented() {
    assert_eq!(MAX_META, 64 * 1024);
    assert_eq!(STREAM_OVERHEAD_PER_ENTRY, 2048);
}

#[test]
fn a_metadata_entry_of_exactly_64_kib_is_read() {
    let data = vec![b'a'; 64 * 1024];
    let archive = gz(&[Raw {
        data: &data,
        ..raw(b"global", EntryType::XGlobalHeader)
    }]);
    assert!(extract(&archive, &OPTIONS).1.is_ok());
}

/// A tar of one file `name` holding `data`, with its end-of-archive blocks.
fn tar_of(name: &str, data: &[u8]) -> Vec<u8> {
    let mut builder = Builder::new(Vec::new());
    let mut header = Header::new_gnu();
    header.set_size(u64::try_from(data.len()).unwrap_or(0));
    header.set_mode(0o644);
    header.set_cksum();
    builder.append_data(&mut header, name, data).unwrap();
    builder.into_inner().unwrap()
}

#[test]
fn zero_padding_after_the_end_is_read_and_allowed() {
    let mut tar = tar_of("a", b"one");
    // GNU tar pads to a 10 KiB record.
    tar.resize(20 * 512, 0);

    let (dest, result) = extract(&compress(&tar), &OPTIONS);

    assert_eq!(result.unwrap().entries, 1);
    assert_eq!(fs::read(dest.path().join("a")).unwrap(), b"one");
}

#[test]
fn a_tar_split_across_gzip_members_is_extracted_whole() {
    let mut builder = Builder::new(Vec::new());
    for (name, data) in [("a", b"one"), ("b", b"two")] {
        let mut header = Header::new_gnu();
        header.set_size(3);
        header.set_mode(0o644);
        header.set_cksum();
        builder.append_data(&mut header, name, &data[..]).unwrap();
    }
    let tar = builder.into_inner().unwrap();
    // A member ends after the first entry, as bgzip may end one anywhere;
    // an empty member sits between.
    let archive = [
        compress(tar.get(..1024).unwrap()),
        compress(b""),
        compress(tar.get(1024..).unwrap()),
    ]
    .concat();

    let (dest, result) = extract(&archive, &OPTIONS);

    assert_eq!(
        result.unwrap().entries,
        2,
        "{:?}",
        fs::read_dir(dest.path())
    );
    assert_eq!(fs::read(dest.path().join("b")).unwrap(), b"two");
}

#[test]
fn anything_after_the_end_is_refused() {
    let one = tar_of("a", b"one");
    let mut garbage = one.clone();
    garbage.extend_from_slice(b"x");
    let mut late_zero = one.clone();
    late_zero.extend_from_slice(&[0, 0, 1]);
    let two_members = [compress(&one), compress(&tar_of("b", b"two"))].concat();
    let mut not_gzip = compress(&one);
    not_gzip.extend_from_slice(b"not a gzip member");
    let mut bad_crc = compress(&one);
    let at = bad_crc.len().saturating_sub(8);
    if let Some(byte) = bad_crc.get_mut(at) {
        *byte ^= 1;
    }

    for (what, archive, trailing) in [
        ("garbage", compress(&garbage), true),
        ("late byte", compress(&late_zero), true),
        ("two archives", two_members, true),
        ("not gzip", not_gzip, false),
        ("bad checksum", bad_crc, false),
    ] {
        let (_dest, result) = extract(&archive, &OPTIONS);
        match result {
            Err(ArchiveError::TrailingData) => assert!(trailing, "{what}"),
            Err(ArchiveError::Read(_)) => assert!(!trailing, "{what}"),
            other => panic!("{what}: {other:?}"),
        }
    }
}

#[test]
fn zeros_after_the_end_count_toward_the_stream_limit() {
    let mut tar = tar_of("a", b"one");
    // Past the stream limit: 1 KiB plus the overhead of 2 entries.
    tar.resize(16 * 1024, 0);
    let small = Extract {
        max_bytes: 1024,
        max_entries: 1,
        ..OPTIONS
    };

    let (_dest, result) = extract(&compress(&tar), &small);

    assert!(
        matches!(result, Err(ArchiveError::TooLarge { limit: 1024 })),
        "{result:?}"
    );
}

/// Reads `steps` in turn, then ends.
struct Steps(VecDeque<io::Result<Vec<u8>>>);

impl io::Read for Steps {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self.0.pop_front() {
            None => Ok(0),
            Some(Err(error)) => Err(error),
            Some(Ok(bytes)) => {
                let (into, _) = buf.split_at_mut(bytes.len());
                into.copy_from_slice(&bytes);
                Ok(bytes.len())
            }
        }
    }
}

#[test]
fn after_the_end_an_interrupted_read_is_tried_again_and_others_fail() {
    let interrupted = Steps(VecDeque::from([
        Err(io::Error::from(io::ErrorKind::Interrupted)),
        Ok(vec![0; 3]),
    ]));
    assert!(only_zeros(interrupted).is_ok());

    let broken = Steps(VecDeque::from([Err(io::Error::other("disk"))]));
    assert!(matches!(only_zeros(broken), Err(ArchiveError::Read(_))));

    let late = Steps(VecDeque::from([
        Err(io::Error::from(io::ErrorKind::Interrupted)),
        Ok(vec![0, 1]),
    ]));
    assert!(matches!(only_zeros(late), Err(ArchiveError::TrailingData)));
}
