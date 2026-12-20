//! Static sites, served from the proxy's own copy of each release
//! (ADR 0020).
//!
//! The copy is the helper's (`root`, group `rakitra-proxy`, read-only), and
//! the proxy still does not trust it: a request path is read once into a
//! place in the release, every component of which is checked, and the file
//! is opened with `openat2` so that nothing in the tree can lead out of the
//! release, whatever it holds.

use std::fs::File;
use std::future::Future;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, ready};

use hyper::body::Bytes;
use rakitra_core::ReleaseId;
use rustix::fs::{CWD, FileType, Mode, OFlags, ResolveFlags, fstat, openat, openat2};
use rustix::io::Errno;
use tokio::sync::Semaphore;
use tokio::task::JoinHandle;
use tracing::debug;

/// The longest path a request may name, after its percent-encoding is read.
const MAX_PATH: usize = 1024;

/// The file a request for a directory is answered with.
const INDEX: &str = "index.html";

/// The largest piece read from a file at once: the memory a download holds.
/// A piece is one hop to the threads for blocking work, so it is not small.
const CHUNK: u64 = 64 * 1024;

/// How many files are read at once. The threads for blocking work are
/// few, so that the memory they hold stays small.
pub(crate) const READERS: usize = 8;

/// A request path read as a place in a release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Lookup {
    /// The names from the release's root, joined with `/`, without a
    /// leading or trailing one. Empty for the root itself.
    path: String,
    /// The request ended in `/`: it asks for the directory's index.
    directory: bool,
}

impl Lookup {
    /// Reads `rest`, what is left of the request target after the route's
    /// prefix: a path that starts with `/`, perhaps followed by a query.
    ///
    /// `None` when the path does not name a place: percent-encoding that is
    /// not read as it is written, bytes that are not UTF-8, control
    /// characters, `\`, an empty name or `.` or `..`, a name that starts with
    /// a dot (but `.well-known`), or more than 1024 bytes. Nothing is
    /// normalized: a path that needs it is refused.
    pub(crate) fn read(rest: &str) -> Option<Self> {
        let path = rest.split_once('?').map_or(rest, |(path, _)| path);
        let decoded = decode(path.strip_prefix('/')?)?;
        if decoded.len() > MAX_PATH || decoded.chars().any(|c| c.is_control() || c == '\\') {
            return None;
        }
        let (names, directory) = match decoded.strip_suffix('/') {
            Some(names) => (names, true),
            None => (decoded.as_str(), false),
        };
        // The root, `/`, is the one place without a name.
        let root = decoded.is_empty();
        if !root
            && !names
                .split('/')
                .all(|name| !name.is_empty() && !matches!(name, "." | "..") && !is_hidden(name))
        {
            return None;
        }
        Some(Self {
            path: names.to_owned(),
            directory: directory || root,
        })
    }

    /// The place to open: the path, or the index of the directory it names.
    pub(crate) fn target(&self) -> String {
        match (self.directory, self.path.is_empty()) {
            (false, _) => self.path.clone(),
            (true, true) => INDEX.to_owned(),
            (true, false) => format!("{}/{INDEX}", self.path),
        }
    }

    /// The name of the file asked for, for its type.
    fn name(&self) -> &str {
        if self.directory {
            INDEX
        } else {
            self.path.rsplit('/').next().unwrap_or_default()
        }
    }
}

/// Whether `name` is one that stays out of reach: the files that tools and
/// editors leave (`.git`, `.env`, `.DS_Store`). `.well-known` is for others.
fn is_hidden(name: &str) -> bool {
    name.starts_with('.') && name != ".well-known"
}

/// Percent-decodes `text` once. `None` for a `%` that is not followed by two
/// hexadecimal digits, and for a result that is not UTF-8.
fn decode(text: &str) -> Option<String> {
    let mut out = Vec::with_capacity(text.len());
    let mut bytes = text.bytes();
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let high = hex(bytes.next()?)?;
            let low = hex(bytes.next()?)?;
            out.push(high.checked_mul(16)?.checked_add(low)?);
        } else {
            out.push(byte);
        }
    }
    String::from_utf8(out).ok()
}

fn hex(digit: u8) -> Option<u8> {
    char::from(digit)
        .to_digit(16)
        .and_then(|value| u8::try_from(value).ok())
}

/// The `Content-Type` for a file name, by its extension. Text types say
/// they are UTF-8. The proxy never reads a file to guess: what is not here
/// is `application/octet-stream`.
pub(crate) fn content_type(name: &str) -> &'static str {
    let extension = name.rsplit_once('.').map_or("", |(_, extension)| extension);
    match extension.to_ascii_lowercase().as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "json" | "map" => "application/json",
        "webmanifest" => "application/manifest+json",
        "txt" | "text" => "text/plain; charset=utf-8",
        "md" => "text/markdown; charset=utf-8",
        "csv" => "text/csv; charset=utf-8",
        "xml" => "application/xml",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "ico" => "image/x-icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "wasm" => "application/wasm",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "gz" => "application/gzip",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        "ogg" => "audio/ogg",
        "wav" => "audio/wav",
        _ => "application/octet-stream",
    }
}

/// Why a request for a file gets no file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Refused {
    /// There is no such file, or the path is not a place.
    NotFound,
    /// The path names a directory: the visitor is to ask for it with a `/`.
    Slash,
    /// The release is not there, or the disk does not answer.
    Unavailable,
}

/// A file found for a request.
#[derive(Debug)]
pub(crate) struct Served {
    /// The `Content-Type` of the file.
    pub(crate) content_type: &'static str,
    /// How many bytes the file has.
    pub(crate) length: u64,
    /// The body; `None` for HEAD.
    pub(crate) body: Option<FileBody>,
}

/// The directory of the copies, and what is done with it.
#[derive(Debug, Clone)]
pub(crate) struct Sites {
    root: PathBuf,
    /// The places for reads of files: only so many run at once, so that
    /// they leave the threads for blocking work to the rest of the proxy.
    readers: Arc<Semaphore>,
}

impl Sites {
    /// The sites in `root`, each release in a directory of its own name.
    pub(crate) fn new(root: &Path) -> Self {
        Self {
            root: root.to_owned(),
            readers: Arc::new(Semaphore::new(READERS)),
        }
    }

    /// The file `rest` names in `release`, ready to be read (not for HEAD).
    ///
    /// # Errors
    ///
    /// [`Refused`], for what is not served.
    pub(crate) async fn serve(
        &self,
        release: ReleaseId,
        head: bool,
        rest: &str,
    ) -> Result<Served, Refused> {
        // `/docs` for a site at `/docs`: it is asked for again with the
        // slash, so that the links of its pages are counted from there.
        if rest.is_empty() || rest.starts_with('?') {
            return Err(Refused::Slash);
        }
        let lookup = Lookup::read(rest).ok_or(Refused::NotFound)?;
        let root = self.root.clone();
        let _place = Arc::clone(&self.readers)
            .acquire_owned()
            .await
            .map_err(|_| Refused::Unavailable)?;
        let opened = tokio::task::spawn_blocking({
            let lookup = lookup.clone();
            move || open(&root, release, &lookup)
        })
        .await
        .map_err(|_| Refused::Unavailable)??;
        let length = opened.length;
        Ok(Served {
            content_type: content_type(lookup.name()),
            length,
            body: (!head).then(|| FileBody::new(opened.file, length, Arc::clone(&self.readers))),
        })
    }
}

/// An open regular file and its length.
#[derive(Debug)]
struct Opened {
    file: File,
    length: u64,
}

/// Opens the place `lookup` names in `release` of `root`.
fn open(root: &Path, release: ReleaseId, lookup: &Lookup) -> Result<Opened, Refused> {
    let release_dir = root.join(release.to_string());
    let directory = openat(
        CWD,
        &release_dir,
        OFlags::RDONLY
            .union(OFlags::DIRECTORY)
            .union(OFlags::NOFOLLOW)
            .union(OFlags::CLOEXEC),
        Mode::empty(),
    )
    .map_err(|error| {
        debug!(%release, %error, "a site's files cannot be opened");
        Refused::Unavailable
    })?;
    // Under the release and nowhere else, whatever the tree holds: no
    // link is followed, `..` and absolute names cannot lead out of it.
    let file = openat2(
        &directory,
        lookup.target(),
        OFlags::RDONLY
            .union(OFlags::CLOEXEC)
            .union(OFlags::NONBLOCK)
            .union(OFlags::NOCTTY),
        Mode::empty(),
        ResolveFlags::BENEATH
            .union(ResolveFlags::NO_SYMLINKS)
            .union(ResolveFlags::NO_MAGICLINKS),
    )
    .map_err(|error| absent(error, release))?;
    let status = fstat(&file).map_err(|error| absent(error, release))?;
    match FileType::from_raw_mode(status.st_mode) {
        FileType::RegularFile => Ok(Opened {
            file: File::from(file),
            length: u64::try_from(status.st_size).unwrap_or(0),
        }),
        // `/dir` for a directory with an index: the visitor is sent to
        // `/dir/`, so that what the page links to is counted from there.
        FileType::Directory if !lookup.directory => Err(Refused::Slash),
        _ => Err(Refused::NotFound),
    }
}

/// What an error from opening a file means: that it is not there, or that
/// the disk is not as it should be.
fn absent(error: Errno, release: ReleaseId) -> Refused {
    match error {
        Errno::NOENT | Errno::NOTDIR | Errno::LOOP | Errno::XDEV | Errno::NAMETOOLONG => {
            Refused::NotFound
        }
        _ => {
            debug!(%release, %error, "a site's file cannot be read");
            Refused::Unavailable
        }
    }
}

/// Whether the kernel has `openat2`, which every file is opened with. There
/// is no other way to open one: without it the proxy does not start
/// (ADR 0020).
///
/// # Errors
///
/// When the kernel does not know the call (before Linux 5.6).
pub(crate) fn require_openat2() -> anyhow::Result<()> {
    let probe = openat2(
        CWD,
        ".",
        OFlags::RDONLY
            .union(OFlags::DIRECTORY)
            .union(OFlags::CLOEXEC),
        Mode::empty(),
        ResolveFlags::BENEATH,
    );
    needs_openat2(probe.err())
}

fn needs_openat2(error: Option<Errno>) -> anyhow::Result<()> {
    match error {
        Some(Errno::NOSYS) => Err(anyhow::anyhow!(
            "the kernel has no openat2 (Linux 5.6 or later), which static sites are opened with"
        )),
        _ => Ok(()),
    }
}

/// The body of a file, read a piece at a time on the threads for blocking
/// work, so that the memory held does not grow with the number of
/// downloads.
#[derive(Debug)]
pub(crate) struct FileBody {
    /// The file, while no read has it.
    file: Option<File>,
    /// How many bytes of the length announced are still to come.
    left: u64,
    /// The read under way.
    read: Option<JoinHandle<io::Result<(File, Bytes)>>>,
    readers: Arc<Semaphore>,
}

impl FileBody {
    fn new(file: File, length: u64, readers: Arc<Semaphore>) -> Self {
        Self {
            file: Some(file),
            left: length,
            read: None,
            readers,
        }
    }

    /// How many bytes are still to come.
    pub(crate) const fn remaining(&self) -> u64 {
        self.left
    }

    /// The next piece, or `None` at the end. A file that gives out before
    /// its length (it was cut short after it was opened) or cannot be read
    /// is an error, which breaks the answer off instead of ending it as if
    /// it were whole. After an error the body is over.
    pub(crate) fn poll_chunk(&mut self, cx: &mut Context<'_>) -> Poll<Option<io::Result<Bytes>>> {
        loop {
            if let Some(read) = &mut self.read {
                let done = ready!(Pin::new(read).poll(cx));
                self.read = None;
                let piece = done.map_err(io::Error::other).and_then(|read| read);
                return Poll::Ready(Some(match piece {
                    Ok((file, piece)) if !piece.is_empty() => {
                        self.left = self
                            .left
                            .saturating_sub(u64::try_from(piece.len()).unwrap_or(u64::MAX));
                        self.file = Some(file);
                        Ok(piece)
                    }
                    other => {
                        self.left = 0;
                        other.and(Err(io::ErrorKind::UnexpectedEof.into()))
                    }
                }));
            }
            let Some(mut file) = self.file.take().filter(|_| self.left > 0) else {
                return Poll::Ready(None);
            };
            let size = usize::try_from(self.left.min(CHUNK)).unwrap_or(0);
            let readers = Arc::clone(&self.readers);
            self.read = Some(tokio::spawn(async move {
                let _place = readers.acquire_owned().await.map_err(io::Error::other)?;
                tokio::task::spawn_blocking(move || {
                    let mut piece = vec![0; size];
                    let read = file.read(&mut piece)?;
                    piece.truncate(read);
                    Ok((file, Bytes::from(piece)))
                })
                .await
                .map_err(io::Error::other)?
            }));
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::fs;
    use std::future::poll_fn;
    use std::os::unix::fs::symlink;

    use super::*;

    const RELEASE: &str = "0193a0b8-7c00-7000-8000-0000000000aa";

    fn lookup(rest: &str) -> Option<(String, bool)> {
        Lookup::read(rest).map(|lookup| (lookup.path, lookup.directory))
    }

    fn found(path: &str, directory: bool) -> (String, bool) {
        (path.to_owned(), directory)
    }

    #[test]
    fn paths_are_read_as_places() {
        assert_eq!(lookup("/"), Some(found("", true)));
        assert_eq!(lookup("/?q=1"), Some(found("", true)));
        assert_eq!(lookup("/a"), Some(found("a", false)));
        assert_eq!(lookup("/a/b.css?x=/../"), Some(found("a/b.css", false)));
        assert_eq!(lookup("/a/"), Some(found("a", true)));
        assert_eq!(lookup("/a%2Fb"), Some(found("a/b", false)));
        assert_eq!(lookup("/caf%C3%A9"), Some(found("café", false)));
        assert_eq!(
            lookup("/.well-known/security.txt"),
            Some(found(".well-known/security.txt", false))
        );
    }

    #[test]
    fn what_is_not_a_place_is_refused() {
        let refused = [
            "/..",
            "/../x",
            "/a/..",
            "/a/../b",
            "/.",
            "/a/./b",
            "//",
            "/a//b",
            "//a",
            "/%2e%2e/x",
            "/%2E%2E",
            "/a/%2e%2e/b",
            "/%2e",
            "/.git/config",
            "/a/.env",
            "/.DS_Store",
            "/.well-known2",
            "/%00",
            "/a%00b",
            "/a%0Ab",
            "/a%09",
            "/%7f",
            "/a\\b",
            "/a%5Cb",
            "/%",
            "/%4",
            "/%zz",
            "/%c3",
            "/%ff",
            "x",
            "a/b",
            "",
            "?q",
        ];
        for rest in refused {
            assert_eq!(lookup(rest), None, "{rest}");
        }
        assert!(lookup(&format!("/{}", "a".repeat(1024))).is_some());
        assert_eq!(lookup(&format!("/{}", "a".repeat(1025))), None);
        // A name that is only encoded is still counted decoded.
        assert_eq!(lookup(&format!("/{}", "%61".repeat(1025))), None);
    }

    #[test]
    fn a_directory_is_answered_with_its_index() {
        let place = |rest: &str| Lookup::read(rest).unwrap();
        assert_eq!(place("/").target(), "index.html");
        assert_eq!(place("/a/b/").target(), "a/b/index.html");
        assert_eq!(place("/a/b").target(), "a/b");
        assert_eq!(place("/a/b.js").name(), "b.js");
        assert_eq!(place("/a/").name(), "index.html");
    }

    #[test]
    fn types_come_from_the_extension() {
        for (name, kind) in [
            ("index.html", "text/html; charset=utf-8"),
            ("A.HTML", "text/html; charset=utf-8"),
            ("app.3f9a.js", "text/javascript; charset=utf-8"),
            ("x.css", "text/css; charset=utf-8"),
            ("x.svg", "image/svg+xml"),
            ("x.woff2", "font/woff2"),
            ("x.wasm", "application/wasm"),
            ("x.json", "application/json"),
            ("x.map", "application/json"),
            ("x.webmanifest", "application/manifest+json"),
            ("x.md", "text/markdown; charset=utf-8"),
            ("x.csv", "text/csv; charset=utf-8"),
            ("x.xml", "application/xml"),
            ("x.png", "image/png"),
            ("x.jpg", "image/jpeg"),
            ("x.jpeg", "image/jpeg"),
            ("x.gif", "image/gif"),
            ("x.webp", "image/webp"),
            ("x.avif", "image/avif"),
            ("x.ico", "image/x-icon"),
            ("x.woff", "font/woff"),
            ("x.ttf", "font/ttf"),
            ("x.otf", "font/otf"),
            ("x.pdf", "application/pdf"),
            ("x.zip", "application/zip"),
            ("x.gz", "application/gzip"),
            ("x.mp4", "video/mp4"),
            ("x.webm", "video/webm"),
            ("x.mp3", "audio/mpeg"),
            ("x.ogg", "audio/ogg"),
            ("x.wav", "audio/wav"),
            ("x.txt", "text/plain; charset=utf-8"),
            ("x.mjs", "text/javascript; charset=utf-8"),
            ("x.htm", "text/html; charset=utf-8"),
            ("x.unknown", "application/octet-stream"),
            ("noextension", "application/octet-stream"),
            ("x.", "application/octet-stream"),
            (".html", "text/html; charset=utf-8"),
        ] {
            assert_eq!(content_type(name), kind, "{name}");
        }
    }

    fn release() -> ReleaseId {
        RELEASE.parse().unwrap()
    }

    /// A sites directory with one release that holds some files.
    fn tree() -> (tempfile::TempDir, Sites) {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join(RELEASE);
        fs::create_dir_all(base.join("docs")).unwrap();
        fs::create_dir_all(base.join(".well-known")).unwrap();
        fs::write(base.join("index.html"), "home").unwrap();
        fs::write(base.join("docs/index.html"), "docs").unwrap();
        fs::write(base.join("docs/page.txt"), "page").unwrap();
        fs::write(base.join(".well-known/security.txt"), "sec").unwrap();
        fs::write(base.join("empty.txt"), "").unwrap();
        fs::write(dir.path().join("outside.txt"), "secret").unwrap();
        symlink("../outside.txt", base.join("link.txt")).unwrap();
        symlink("docs", base.join("linked-dir")).unwrap();
        symlink("/etc/passwd", base.join("absolute")).unwrap();
        let sites = Sites::new(dir.path());
        (dir, sites)
    }

    /// What a body gives, and the error that ended it, if one did.
    async fn read_some(mut body: FileBody) -> (Vec<u8>, Option<io::ErrorKind>) {
        let mut all = Vec::new();
        let mut pieces = 0_u32;
        while let Some(piece) = poll_fn(|cx| body.poll_chunk(cx)).await {
            pieces += 1;
            assert!(pieces < 1_000, "a body that never ends");
            match piece {
                Ok(piece) => all.extend_from_slice(&piece),
                Err(error) => return (all, Some(error.kind())),
            }
        }
        (all, None)
    }

    async fn read_all(body: FileBody) -> Vec<u8> {
        let (all, error) = read_some(body).await;
        assert_eq!(error, None);
        all
    }

    async fn contents(sites: &Sites, rest: &str) -> Result<(String, u64, Vec<u8>), Refused> {
        let served = sites.serve(release(), false, rest).await?;
        let body = read_all(served.body.unwrap()).await;
        Ok((served.content_type.to_owned(), served.length, body))
    }

    #[tokio::test]
    async fn files_and_indexes_are_served() {
        let (_dir, sites) = tree();
        let text = "text/plain; charset=utf-8";
        let html = "text/html; charset=utf-8";
        assert_eq!(
            contents(&sites, "/").await,
            Ok((html.into(), 4, b"home".to_vec()))
        );
        assert_eq!(
            contents(&sites, "/docs/").await,
            Ok((html.into(), 4, b"docs".to_vec()))
        );
        assert_eq!(
            contents(&sites, "/docs/page.txt?v=2").await,
            Ok((text.into(), 4, b"page".to_vec()))
        );
        assert_eq!(
            contents(&sites, "/.well-known/security.txt").await,
            Ok((text.into(), 3, b"sec".to_vec()))
        );
        assert_eq!(
            contents(&sites, "/empty.txt").await,
            Ok((text.into(), 0, Vec::new()))
        );
    }

    #[tokio::test]
    async fn head_has_the_length_and_no_body() {
        let (_dir, sites) = tree();
        let served = sites
            .serve(release(), true, "/docs/page.txt")
            .await
            .unwrap();
        assert_eq!((served.length, served.body.is_none()), (4, true));
    }

    #[tokio::test]
    async fn nothing_leads_out_of_the_release() {
        let (_dir, sites) = tree();
        for rest in [
            "/link.txt",
            "/linked-dir/page.txt",
            "/linked-dir/",
            "/absolute",
            "/../outside.txt",
            "/%2e%2e/outside.txt",
            "/missing",
            "/missing/",
            "/index.html/x",
            "/docs/missing.txt",
            "/.well-known/",
            "/.well-known",
        ] {
            let outcome = sites.serve(release(), false, rest).await;
            assert!(
                matches!(outcome, Err(Refused::NotFound | Refused::Slash)),
                "{rest}: {outcome:?}"
            );
            if rest != "/.well-known" {
                assert!(matches!(outcome, Err(Refused::NotFound)), "{rest}");
            }
        }
    }

    #[tokio::test]
    async fn a_directory_without_a_slash_is_sent_to_the_slash() {
        let (_dir, sites) = tree();
        for rest in ["/docs", "", "?q=1"] {
            let outcome = sites.serve(release(), false, rest).await;
            assert!(matches!(outcome, Err(Refused::Slash)), "{rest}");
        }
    }

    #[tokio::test]
    async fn a_release_that_is_not_there_is_unavailable() {
        let (dir, sites) = tree();
        let other: ReleaseId = "0193a0b8-7c00-7000-8000-0000000000bb".parse().unwrap();
        assert!(matches!(
            sites.serve(other, false, "/").await,
            Err(Refused::Unavailable)
        ));
        // A release that is a link is not followed either.
        symlink(
            dir.path().join(RELEASE),
            dir.path().join("0193a0b8-7c00-7000-8000-0000000000bb"),
        )
        .unwrap();
        assert!(matches!(
            sites.serve(other, false, "/").await,
            Err(Refused::Unavailable)
        ));
    }

    #[tokio::test]
    async fn a_file_that_is_not_regular_is_not_served() {
        let (dir, sites) = tree();
        let base = dir.path().join(RELEASE);
        rustix::fs::mknodat(
            rustix::fs::CWD,
            base.join("fifo"),
            FileType::Fifo,
            Mode::RUSR | Mode::WUSR,
            0,
        )
        .unwrap();
        assert!(matches!(
            sites.serve(release(), false, "/fifo").await,
            Err(Refused::NotFound)
        ));
    }

    #[tokio::test]
    async fn a_file_larger_than_a_piece_comes_whole() {
        let (dir, sites) = tree();
        let big: Vec<u8> = (0..30_000_u32)
            .map(|n| u8::try_from(n % 251).unwrap())
            .collect();
        fs::write(dir.path().join(RELEASE).join("big.bin"), &big).unwrap();
        let (kind, length, body) = contents(&sites, "/big.bin").await.unwrap();
        assert_eq!(kind, "application/octet-stream");
        assert_eq!(length, 30_000);
        assert_eq!(body, big);
    }

    #[tokio::test]
    async fn a_file_cut_short_ends_the_body_early() {
        let (dir, sites) = tree();
        let path = dir.path().join(RELEASE).join("cut.bin");
        fs::write(&path, vec![1; 20_000]).unwrap();
        let served = sites.serve(release(), false, "/cut.bin").await.unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(10_000)
            .unwrap();
        let (body, error) = read_some(served.body.unwrap()).await;
        assert_eq!(served.length, 20_000);
        assert_eq!(body.len(), 10_000);
        assert_eq!(error, Some(io::ErrorKind::UnexpectedEof));
    }

    #[tokio::test]
    async fn a_body_is_read_in_pieces_of_the_chunk_size() {
        let (dir, sites) = tree();
        fs::write(dir.path().join(RELEASE).join("wide.bin"), vec![7; 200_000]).unwrap();
        let served = sites.serve(release(), false, "/wide.bin").await.unwrap();
        let mut body = served.body.unwrap();
        let first = poll_fn(|cx| body.poll_chunk(cx)).await.unwrap().unwrap();
        assert_eq!(u64::try_from(first.len()).unwrap(), CHUNK);
    }

    #[tokio::test]
    async fn a_directory_that_is_named_like_the_index_is_not_found() {
        let (dir, sites) = tree();
        fs::create_dir_all(dir.path().join(RELEASE).join("odd/index.html")).unwrap();
        assert_eq!(
            sites.serve(release(), false, "/odd/").await.err(),
            Some(Refused::NotFound)
        );
    }

    #[tokio::test]
    async fn a_file_that_grows_is_read_to_its_length_only() {
        let (dir, _sites) = tree();
        let file = File::open(dir.path().join(RELEASE).join("index.html")).unwrap();
        let body = FileBody::new(file, 2, Arc::new(Semaphore::new(1)));
        assert_eq!(body.remaining(), 2);
        assert_eq!(read_all(body).await, b"ho");
    }

    #[test]
    fn a_kernel_without_openat2_is_refused() {
        assert!(needs_openat2(Some(Errno::NOSYS)).is_err());
        assert!(needs_openat2(None).is_ok());
        assert!(needs_openat2(Some(Errno::PERM)).is_ok());
        assert!(require_openat2().is_ok());
    }

    #[test]
    fn errors_of_opening_say_what_is_absent() {
        for error in [
            Errno::NOENT,
            Errno::NOTDIR,
            Errno::LOOP,
            Errno::XDEV,
            Errno::NAMETOOLONG,
        ] {
            assert_eq!(absent(error, release()), Refused::NotFound, "{error}");
        }
        for error in [Errno::ACCESS, Errno::IO, Errno::MFILE] {
            assert_eq!(absent(error, release()), Refused::Unavailable, "{error}");
        }
    }
}
