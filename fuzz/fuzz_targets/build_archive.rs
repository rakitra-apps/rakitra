//! Extracts arbitrary bytes as a `.tar.gz` (or as a tar archive, gzipped
//! here first, so the fuzzer reaches the tar layer quickly). Whatever the
//! input, nothing may end up outside the destination: every symlink made
//! resolves inside it, and no file keeps a setuid, setgid or sticky bit.

#![no_main]

use std::fs;
use std::io::Write as _;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use flate2::Compression;
use flate2::write::GzEncoder;
use libfuzzer_sys::fuzz_target;
use rakitra_build::{Extract, Symlinks, extract_tar_gz};

fuzz_target!(|data: &[u8]| {
    let Some((&choice, rest)) = data.split_first() else {
        return;
    };
    let gz = if rest.starts_with(&[0x1f, 0x8b]) {
        rest.to_vec()
    } else {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
        let _ = encoder.write_all(rest);
        encoder.finish().unwrap_or_default()
    };
    let options = Extract {
        max_bytes: 64 * 1024,
        max_entries: 256,
        strip: usize::from(choice & 1),
        symlinks: if choice & 2 == 0 { Symlinks::Refuse } else { Symlinks::Inside },
    };
    let root = std::env::temp_dir().join(format!("rakitra-fuzz-archive-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).expect("the temp directory can be made");
    let dest = root.join("dest");
    fs::create_dir(&dest).expect("the destination can be made");
    let result = extract_tar_gz(&gz[..], &dest, &options);
    let inside = fs::canonicalize(&dest).expect("the destination resolves");
    check(&dest, &inside, options.symlinks);
    // An error leaves what was written so far: it must be as safe.
    let _ = result;
    let _ = fs::remove_dir_all(&root);
});

/// Every entry under `dir` stays inside `inside` and has a plain mode.
fn check(dir: &Path, inside: &Path, symlinks: Symlinks) {
    for entry in fs::read_dir(dir).expect("readable").flatten() {
        let path = entry.path();
        let meta = fs::symlink_metadata(&path).expect("stat");
        assert_eq!(meta.mode() & 0o7000, 0, "a special mode bit survived");
        if meta.file_type().is_symlink() {
            assert_eq!(symlinks, Symlinks::Inside, "a symlink was made where they are refused");
            if let Ok(target) = fs::canonicalize(&path) {
                assert!(target.starts_with(inside), "a symlink resolves outside");
            }
        } else if meta.is_dir() {
            check(&path, inside, symlinks);
        }
    }
}
