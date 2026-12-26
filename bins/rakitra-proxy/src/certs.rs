//! The certificates the proxy serves over TLS (ADR 0018).
//!
//! `certificates/` in the state directory holds one file for each domain,
//! named after it, with the message that brought the certificate exactly as
//! it came. Only the domains and the ids stay in memory; a certificate is
//! read and checked again when a visitor needs it, and the ones used last
//! stay ready.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail, ensure};
use rakitra_core::{CertificateId, DomainHost, Hostname};
use rakitra_ipc::proxy::{CertificateList, PROXY_MAX_FRAME_LEN, PutCertificate};
use rustls::ServerConfig;
use rustls::crypto::CryptoProvider;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, UnixTime};
use rustls::server::{ResolvesServerCertUsingSni, ServerSessionMemoryCache};
use rustls::sign::{CertifiedKey, SingleCertAndKey};
use tokio::sync::Semaphore;
use tracing::{error, info, warn};
use webpki::{EndEntityCert, KeyUsage};
use zeroize::Zeroizing;

use crate::challenges::Challenges;
use crate::files;
use crate::socket::failed;
use crate::state::StateDir;

/// The directory's name inside the state directory.
pub(crate) const CERTIFICATES_DIR: &str = "certificates";

/// Where a new certificate is written before it replaces the old one. No
/// domain starts with a dot, so it is never a certificate's own file.
const TEMP_FILE: &str = ".new";

/// The largest file read: a certificate that fits in one IPC frame.
const MAX_FILE_LEN: usize = PROXY_MAX_FRAME_LEN;

/// The most certificates in a chain, the domain's own included.
const MAX_CHAIN: usize = 10;

/// How many certificates stay ready for use.
const MAX_READY: usize = 128;

/// How many TLS sessions may be resumed, for all domains together.
const MAX_SESSIONS: usize = 256;

/// A certificate that can be used: checked, with the TLS settings that
/// answer with it.
pub(crate) struct Ready {
    pub(crate) host: DomainHost,
    kept: Kept,
    pub(crate) config: Arc<ServerConfig>,
}

impl fmt::Debug for Ready {
    /// Without the settings, which hold the private key.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Ready")
            .field("host", &self.host)
            .field("id", &self.kept.id)
            .finish_non_exhaustive()
    }
}

/// What is remembered of a certificate on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Kept {
    id: CertificateId,
    valid: Validity,
}

/// The first and the last second in which a certificate is valid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Validity {
    from: UnixTime,
    until: UnixTime,
}

impl Validity {
    /// Reads it from `certificate`. webpki tells the two times only in the
    /// errors for a moment outside them, which it checks first of all.
    ///
    /// # Errors
    ///
    /// When the certificate cannot be read, or never is valid.
    fn of(certificate: &CertificateDer<'_>) -> Result<Self, webpki::Error> {
        let certificate = EndEntityCert::try_from(certificate)?;
        let refused_at = |time| {
            certificate
                .verify_for_usage(&[], &[], &[], time, KeyUsage::server_auth(), None, None)
                .err()
        };
        let until = match refused_at(UnixTime::since_unix_epoch(Duration::MAX)) {
            Some(webpki::Error::CertExpired { not_after, .. }) => not_after,
            refusal => return Err(refusal.unwrap_or(webpki::Error::BadDerTime)),
        };
        let epoch = UnixTime::since_unix_epoch(Duration::ZERO);
        let from = match refused_at(epoch) {
            Some(webpki::Error::CertNotValidYet { not_before, .. }) => not_before,
            _ => epoch,
        };
        Ok(Self { from, until })
    }

    fn includes(self, time: UnixTime) -> bool {
        self.from <= time && time <= self.until
    }
}

/// How storing a certificate went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Put {
    /// It is on disk and in use.
    Stored,
    /// It cannot be used; nothing changed.
    Refused,
    /// It could not be written.
    Failed,
}

/// What is known without reading a file.
#[derive(Debug, Default)]
struct Known {
    /// The certificate each domain has on disk. The names visitors send are
    /// looked up here, so the map keeps the standard `SipHash` hasher.
    /// `None` is for one the system failed to read: visitors still try it,
    /// and the next list reports it missing, in case it stays unreadable.
    kept: HashMap<DomainHost, Option<Kept>>,
    /// The certificates used last, the latest at the back.
    ready: VecDeque<Arc<Ready>>,
}

/// Every certificate the proxy has.
#[derive(Debug)]
pub(crate) struct Certificates {
    dir: PathBuf,
    owner: u32,
    provider: Arc<CryptoProvider>,
    /// The TLS settings without a certificate: a handshake with them is
    /// refused.
    base: Arc<ServerConfig>,
    known: Mutex<Known>,
    /// One certificate is read at a time, so visitors who ask for many
    /// cannot fill the memory or the thread pool.
    loading: Arc<Semaphore>,
    /// What ACME validations are answered with (ADR 0019).
    challenges: Challenges,
}

impl Certificates {
    /// Reads every certificate kept in `state`. One that cannot be used is
    /// logged and left out: rakitrad is then told that it is missing.
    ///
    /// # Errors
    ///
    /// When the directory cannot be set up or read.
    pub(crate) fn open(state: &StateDir) -> Result<Self> {
        let dir = state.path().join(CERTIFICATES_DIR);
        files::private_dir(&dir, state.owner(), "certificate directory")?;
        let provider = Arc::new(provider());
        let certificates = Self {
            base: Arc::new(base_config(&provider)?),
            challenges: Challenges::new(Arc::clone(&provider)),
            provider,
            owner: state.owner(),
            known: Mutex::default(),
            loading: Arc::new(Semaphore::new(1)),
            dir,
        };
        // Left over from a write that was cut short; it may hold a key.
        files::discard(&certificates.dir.join(TEMP_FILE));
        for name in certificates.names()? {
            // Anything else is removed when the next list comes.
            let Ok(host) = name.parse::<DomainHost>() else {
                continue;
            };
            match certificates.load(&host) {
                Ok(Some(ready)) => {
                    certificates.known().kept.insert(host, Some(ready.kept));
                }
                Ok(None) => {}
                Err(failure) => error!(
                    %host,
                    error = format!("{failure:#}"),
                    "a kept certificate cannot be used; going on without it"
                ),
            }
        }
        Ok(certificates)
    }

    /// How many domains have a certificate.
    pub(crate) fn len(&self) -> usize {
        self.known().kept.len()
    }

    /// Whether a browser can open `name` over HTTPS at `time`: there is a
    /// certificate for it, and that one is valid then.
    pub(crate) fn valid_for(&self, name: &Hostname, time: UnixTime) -> bool {
        self.host_for(name)
            .and_then(|host| self.known().kept.get(&host).copied().flatten())
            .is_some_and(|kept| kept.valid.includes(time))
    }

    /// The settings for a handshake that gets no certificate.
    pub(crate) fn none(&self) -> Arc<ServerConfig> {
        Arc::clone(&self.base)
    }

    /// The ACME challenges in force.
    pub(crate) const fn challenges(&self) -> &Challenges {
        &self.challenges
    }

    /// The certificate for a visitor who asks for `name`: the domain's own,
    /// or that of the wildcard right above it.
    pub(crate) async fn find(self: &Arc<Self>, name: &Hostname) -> Option<Arc<Ready>> {
        let host = self.host_for(name)?;
        if let Some(ready) = self.take_ready(&host) {
            return Some(ready);
        }
        // The semaphore is never closed.
        let turn = Arc::clone(&self.loading).acquire_owned().await.ok()?;
        // It may have been read while this one waited.
        if let Some(ready) = self.take_ready(&host) {
            return Some(ready);
        }
        let this = Arc::clone(self);
        let wanted = host.clone();
        tokio::task::spawn_blocking(move || {
            let _turn = turn;
            this.prepare(&wanted)
        })
        .await
        .map_err(anyhow::Error::from)
        .flatten()
        .inspect_err(|failure| {
            error!(
                %host,
                error = format!("{failure:#}"),
                "a certificate cannot be used"
            );
        })
        .ok()
        .flatten()
    }

    /// Reads the certificate of `host` and keeps it ready.
    fn prepare(&self, host: &DomainHost) -> Result<Option<Arc<Ready>>> {
        let Some(before) = self.known().kept.get(host).copied() else {
            return Ok(None);
        };
        let loaded = self
            .load(host)
            .and_then(|ready| ready.context("its file is gone"));
        self.settle(host, before, loaded)
    }

    /// Takes in what reading the certificate of `host` gave, when `before`
    /// was known of it. A failure is returned once, to be logged: one that
    /// cannot be used is forgotten, so that rakitrad sends it again, and one
    /// the system failed to read is tried again for the next visitor.
    fn settle(
        &self,
        host: &DomainHost,
        before: Option<Kept>,
        loaded: Result<Ready>,
    ) -> Result<Option<Arc<Ready>>> {
        let loaded = loaded.map(Arc::new);
        let mut known = self.known();
        // Replaced or dropped meanwhile: good for this visitor, but not to
        // be kept, and a failure says nothing about the one in use now.
        if known.kept.get(host) != Some(&before) {
            return Ok(loaded.ok());
        }
        match loaded {
            Ok(ready) => {
                known.kept.insert(host.clone(), Some(ready.kept));
                known.ready.push_back(Arc::clone(&ready));
                if known.ready.len() > MAX_READY {
                    known.ready.pop_front();
                }
                Ok(Some(ready))
            }
            Err(failure)
                if failure
                    .chain()
                    .any(<dyn std::error::Error>::is::<io::Error>) =>
            {
                known.kept.insert(host.clone(), None);
                // Without an id it failed before, and that was logged.
                before.map_or(Ok(None), |_| Err(failure))
            }
            Err(failure) => {
                known.kept.remove(host);
                Err(failure)
            }
        }
    }

    /// Writes a certificate to disk and puts it in use. Connections made
    /// with the old one go on.
    pub(crate) fn put(&self, put: &PutCertificate) -> Put {
        let host = &put.host;
        let kept = match self.check(put) {
            Ok(ready) => ready.kept,
            Err(failure) => {
                warn!(
                    %host,
                    id = %put.id,
                    error = format!("{failure:#}"),
                    "refused a certificate that cannot be used"
                );
                return Put::Refused;
            }
        };
        if let Err(failure) = self.write(put) {
            error!(
                %host,
                id = %put.id,
                error = format!("{failure:#}"),
                "keeping a certificate failed; the one in use stays"
            );
            return Put::Failed;
        }
        let mut known = self.known();
        known.kept.insert(host.clone(), Some(kept));
        known.ready.retain(|ready| ready.host != *host);
        drop(known);
        info!(%host, id = %put.id, "certificate stored");
        Put::Stored
    }

    /// Drops every certificate whose domain is not in `list`, and returns
    /// the domains whose certificate in `list` is not here. A domain with
    /// an older certificate keeps it until the new one comes.
    pub(crate) fn keep(&self, list: &CertificateList) -> Vec<DomainHost> {
        let listed: HashSet<&DomainHost> =
            list.as_slice().iter().map(|entry| &entry.host).collect();
        let mut known = self.known();
        known.kept.retain(|host, _| listed.contains(host));
        known.ready.retain(|ready| listed.contains(&ready.host));
        let missing = list
            .as_slice()
            .iter()
            .filter(|entry| {
                let kept = known.kept.get(&entry.host).copied().flatten();
                kept.map(|kept| kept.id) != Some(entry.id)
            })
            .map(|entry| entry.host.clone())
            .collect();
        drop(known);
        // Out of use already; a file that stays is tried again at the next
        // list.
        if let Err(failure) = self.sweep(&listed) {
            error!(
                error = format!("{failure:#}"),
                "removing dropped certificates failed"
            );
        }
        missing
    }

    /// Removes every file that is not the certificate of a listed domain.
    fn sweep(&self, listed: &HashSet<&DomainHost>) -> Result<()> {
        let mut outcome = Ok(());
        let mut removed = false;
        for name in self.names()? {
            if name
                .parse::<DomainHost>()
                .is_ok_and(|host| host.to_string() == name && listed.contains(&host))
            {
                continue;
            }
            match files::remove(&self.dir.join(&name)) {
                Ok(()) => {
                    removed = true;
                    info!(file = name, "certificate removed");
                }
                // The others are still worth removing.
                Err(failure) => outcome = Err(failure),
            }
        }
        if removed {
            files::sync_dir(&self.dir)?;
        }
        outcome
    }

    /// The names in the directory. One that is not UTF-8 belongs to no
    /// domain; nothing but the proxy writes here, so it is left alone.
    fn names(&self) -> Result<Vec<String>> {
        let reading = || failed("reading", &self.dir)();
        let mut names = Vec::new();
        for entry in fs::read_dir(&self.dir).with_context(reading)? {
            names.extend(entry.with_context(reading)?.file_name().into_string().ok());
        }
        Ok(names)
    }

    fn known(&self) -> MutexGuard<'_, Known> {
        // A panic aborts the release build, so the lock is never poisoned
        // there; in tests what is inside is still whole.
        self.known.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The domain whose certificate covers `name`, if there is one.
    fn host_for(&self, name: &Hostname) -> Option<DomainHost> {
        let known = self.known();
        let exact = DomainHost::Exact(name.clone());
        if known.kept.contains_key(&exact) {
            return Some(exact);
        }
        let (_, base) = name.as_str().split_once('.')?;
        let wildcard = format!("*.{base}").parse().ok()?;
        known.kept.contains_key(&wildcard).then_some(wildcard)
    }

    /// The certificate of `host` if it is ready, now the one used last.
    fn take_ready(&self, host: &DomainHost) -> Option<Arc<Ready>> {
        let mut known = self.known();
        let at = known.ready.iter().position(|ready| ready.host == *host)?;
        let ready = known.ready.remove(at)?;
        known.ready.push_back(Arc::clone(&ready));
        Some(ready)
    }

    /// Reads and checks the certificate of `host`, or `None` when there is
    /// none.
    fn load(&self, host: &DomainHost) -> Result<Option<Ready>> {
        let path = self.dir.join(host.to_string());
        let Some(bytes) = files::read(&path, self.owner, MAX_FILE_LEN)? else {
            return Ok(None);
        };
        // Not serde's reason: it may repeat a piece of the file.
        let put: PutCertificate = serde_json::from_slice(&bytes)
            .map_err(|_| anyhow!("{} is not a valid certificate file", path.display()))?;
        ensure!(
            put.host == *host,
            "{} holds the certificate of another domain",
            path.display()
        );
        self.check(&put)
            .with_context(|| format!("checking {}", path.display()))
            .map(Some)
    }

    fn write(&self, put: &PutCertificate) -> Result<()> {
        // JSON needs two bytes for a line end. Room for all of it from the
        // start: growing would leave copies of the key behind.
        let room = put
            .chain
            .as_str()
            .len()
            .saturating_add(put.key.expose().len())
            .saturating_mul(2)
            .saturating_add(1024);
        let mut bytes = Zeroizing::new(Vec::with_capacity(room));
        serde_json::to_writer(&mut *bytes, put).context("encoding the certificate")?;
        files::replace(&self.dir, TEMP_FILE, &put.host.to_string(), &bytes)
    }

    /// Checks that visitors can be served with `put`: the PEM can be read,
    /// the key belongs to the first certificate, and that one is for the
    /// domain. Whether a CA they trust signed it, and whether it expired,
    /// is for their browsers to judge (ADR 0018).
    ///
    /// The errors never repeat what the PEM says.
    fn check(&self, put: &PutCertificate) -> Result<Ready> {
        let mut chain = Vec::new();
        for certificate in CertificateDer::pem_slice_iter(put.chain.as_str().as_bytes()) {
            ensure!(
                chain.len() < MAX_CHAIN,
                "the chain has more than {MAX_CHAIN} certificates"
            );
            chain.push(certificate.map_err(|_| anyhow!("the chain is not valid PEM"))?);
        }
        let Some(leaf) = chain.first() else {
            bail!("the chain has no certificate");
        };
        ensure!(
            is_for(leaf, &put.host).context("reading the first certificate")?,
            "the certificate is not for the domain"
        );
        let valid = Validity::of(leaf).context("reading when the certificate is valid")?;
        let key = PrivateKeyDer::from_pem_slice(put.key.expose().as_bytes())
            .map_err(|_| anyhow!("the private key is not valid PEM"))?;
        let key = CertifiedKey::from_der(chain, key, &self.provider)
            .context("using the certificate with its key")?;
        let mut config = ServerConfig::clone(&self.base);
        config.cert_resolver = Arc::new(SingleCertAndKey::from(key));
        Ok(Ready {
            host: put.host.clone(),
            kept: Kept { id: put.id, valid },
            config: Arc::new(config),
        })
    }
}

/// The cryptography TLS uses (ADR 0018).
fn provider() -> CryptoProvider {
    rustls::crypto::aws_lc_rs::default_provider()
}

/// The TLS settings every domain shares: what rustls picks for aws-lc-rs,
/// TLS 1.2 and 1.3, no data before the handshake is done (it could be
/// replayed) and no stateless tickets.
fn base_config(provider: &Arc<CryptoProvider>) -> Result<ServerConfig> {
    let mut config = ServerConfig::builder_with_provider(Arc::clone(provider))
        .with_safe_default_protocol_versions()
        .context("setting up TLS")?
        .with_no_client_auth()
        // Knows no name, so it refuses them all.
        .with_cert_resolver(Arc::new(ResolvesServerCertUsingSni::new()));
    config.session_storage = ServerSessionMemoryCache::new(MAX_SESSIONS);
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok(config)
}

/// Whether `certificate` names `host`. A wildcard domain needs the same
/// wildcard; a hostname needs itself or the wildcard right above it.
pub(crate) fn is_for(
    certificate: &CertificateDer<'_>,
    host: &DomainHost,
) -> Result<bool, webpki::Error> {
    let certificate = EndEntityCert::try_from(certificate)?;
    let wanted = host.to_string();
    let above = match host {
        DomainHost::Exact(name) => name
            .as_str()
            .split_once('.')
            .map(|(_, base)| format!("*.{base}")),
        DomainHost::Wildcard(_) => None,
    };
    Ok(certificate.valid_dns_names().any(|name| {
        name.eq_ignore_ascii_case(&wanted)
            || above
                .as_ref()
                .is_some_and(|above| name.eq_ignore_ascii_case(above))
    }))
}

/// Whether the certificate of `domain` is good for requests to `host`.
pub(crate) fn covers(domain: &DomainHost, host: &Hostname) -> bool {
    match domain {
        DomainHost::Exact(name) => name == host,
        DomainHost::Wildcard(wildcard) => host
            .as_str()
            .split_once('.')
            .is_some_and(|(_, base)| base == wildcard.base().as_str()),
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
pub(crate) mod tests {
    use std::fs::Permissions;
    use std::os::unix::fs::{PermissionsExt, symlink};

    use rakitra_ipc::proxy::{CertificateEntry, ChainPem, KeyPem};
    use rcgen::{CertificateParams, KeyPair};

    use super::*;
    use crate::socket::tests::{fixture, message, mode, own};

    /// A self-signed certificate for `host` that names `names`, valid in
    /// the years given.
    fn made(host: &str, names: &[&str], years: (i32, i32)) -> PutCertificate {
        let names: Vec<String> = names.iter().map(ToString::to_string).collect();
        let mut params = CertificateParams::new(names).unwrap();
        params.not_before = rcgen::date_time_ymd(years.0, 1, 1);
        params.not_after = rcgen::date_time_ymd(years.1, 1, 1);
        let key = KeyPair::generate().unwrap();
        let certificate = params.self_signed(&key).unwrap();
        of(host, certificate.pem(), key.serialize_pem())
    }

    fn of(host: &str, chain: String, key: String) -> PutCertificate {
        PutCertificate {
            host: host.parse().unwrap(),
            id: CertificateId::generate(),
            chain: ChainPem::try_from(chain).unwrap(),
            key: KeyPem::try_from(Zeroizing::new(key)).unwrap(),
        }
    }

    const NO_HOSTS: [DomainHost; 0] = [];
    const NO_FILES: [String; 0] = [];

    /// A certificate for `host` that names it, good for a long time.
    pub(crate) fn certificate(host: &str) -> PutCertificate {
        made(host, &[host], (2020, 2100))
    }

    /// A certificate for `host` that expired long ago.
    pub(crate) fn expired(host: &str) -> PutCertificate {
        made(host, &[host], (2000, 2001))
    }

    /// A visitor's side of TLS, in the year given, that trusts exactly
    /// these certificates.
    pub(crate) fn visitor(
        trusted: &[&PutCertificate],
        year: i32,
        versions: &[&'static rustls::SupportedProtocolVersion],
    ) -> rustls::ClientConfig {
        visitor_with(provider(), trusted, year, versions)
    }

    /// Like [`visitor`], with cryptography of its own.
    pub(crate) fn visitor_with(
        provider: CryptoProvider,
        trusted: &[&PutCertificate],
        year: i32,
        versions: &[&'static rustls::SupportedProtocolVersion],
    ) -> rustls::ClientConfig {
        #[derive(Debug)]
        struct At(u64);
        impl rustls::time_provider::TimeProvider for At {
            fn current_time(&self) -> Option<rustls::pki_types::UnixTime> {
                Some(rustls::pki_types::UnixTime::since_unix_epoch(
                    std::time::Duration::from_secs(self.0),
                ))
            }
        }
        let mut roots = rustls::RootCertStore::empty();
        for put in trusted {
            let pem = put.chain.as_str().as_bytes();
            roots
                .add(CertificateDer::from_pem_slice(pem).unwrap())
                .unwrap();
        }
        let now = rcgen::date_time_ymd(year, 6, 1).unix_timestamp();
        rustls::ClientConfig::builder_with_details(
            Arc::new(provider),
            Arc::new(At(u64::try_from(now).unwrap())),
        )
        .with_protocol_versions(versions)
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth()
    }

    pub(crate) fn list(certificates: &[&PutCertificate]) -> CertificateList {
        let entries: Vec<_> = certificates
            .iter()
            .map(|put| CertificateEntry {
                host: put.host.clone(),
                id: put.id,
            })
            .collect();
        CertificateList::try_from(entries).unwrap()
    }

    /// A state directory of its own with no certificate yet.
    pub(crate) struct Fixture {
        _parent: tempfile::TempDir,
        pub(crate) state: StateDir,
        pub(crate) certificates: Arc<Certificates>,
    }

    impl Fixture {
        pub(crate) fn new() -> Self {
            rakitra_testkit::log::init();
            let (parent, dir) = fixture();
            let state = StateDir::prepare(&dir, own()).unwrap();
            let certificates = Arc::new(Certificates::open(&state).unwrap());
            Self {
                _parent: parent,
                state,
                certificates,
            }
        }

        fn with(puts: &[&PutCertificate]) -> Self {
            let new = Self::new();
            for put in puts {
                assert_eq!(new.certificates.put(put), Put::Stored);
            }
            new
        }

        fn dir(&self) -> PathBuf {
            self.state.path().join(CERTIFICATES_DIR)
        }

        fn file(&self, name: &str) -> PathBuf {
            self.dir().join(name)
        }

        /// The same directory, opened again as after a restart.
        fn restarted(&self) -> Arc<Certificates> {
            Arc::new(Certificates::open(&self.state).unwrap())
        }

        /// What is remembered of the certificate of `host`.
        fn kept(&self, host: &str) -> Option<Kept> {
            let host = host.parse().unwrap();
            self.certificates.known().kept.get(&host).copied().flatten()
        }

        /// The names of the files, sorted.
        fn files(&self) -> Vec<String> {
            let mut names = self.certificates.names().unwrap();
            names.sort();
            names
        }
    }

    async fn found(certificates: &Arc<Certificates>, name: &str) -> Option<CertificateId> {
        certificates
            .find(&name.parse().unwrap())
            .await
            .map(|ready| ready.kept.id)
    }

    fn hosts(names: &[&str]) -> Vec<DomainHost> {
        names.iter().map(|name| name.parse().unwrap()).collect()
    }

    #[tokio::test]
    async fn a_stored_certificate_is_private_on_disk_and_survives_a_restart() {
        let put = certificate("example.com");
        let f = Fixture::with(&[&put]);

        assert_eq!(mode(&f.dir()), 0o700);
        assert_eq!(mode(&f.file("example.com")), 0o600);
        assert_eq!(f.files(), ["example.com"]);
        assert_eq!(found(&f.certificates, "example.com").await, Some(put.id));

        let restarted = f.restarted();
        assert_eq!(restarted.len(), 1);
        assert_eq!(found(&restarted, "example.com").await, Some(put.id));
        assert_eq!(restarted.keep(&list(&[&put])), NO_HOSTS);
    }

    fn at(seconds: i64) -> UnixTime {
        UnixTime::since_unix_epoch(Duration::from_secs(u64::try_from(seconds).unwrap()))
    }

    #[test]
    fn a_certificate_is_valid_from_its_first_second_to_its_last() {
        let put = made("example.com", &["example.com"], (2020, 2030));
        let f = Fixture::with(&[&put]);
        let name = "example.com".parse().unwrap();
        let first = rcgen::date_time_ymd(2020, 1, 1).unix_timestamp();
        let last = rcgen::date_time_ymd(2030, 1, 1).unix_timestamp();

        for certificates in [Arc::clone(&f.certificates), f.restarted()] {
            for (time, valid) in [
                (0, false),
                (first - 1, false),
                (first, true),
                (last, true),
                (last + 1, false),
            ] {
                assert_eq!(certificates.valid_for(&name, at(time)), valid, "{time}");
            }
        }
    }

    #[test]
    fn a_certificate_is_valid_from_1970_at_the_earliest() {
        let first = made("example.com", &["example.com"], (1970, 2030));
        let earlier = made("example.net", &["example.net"], (1960, 2030));
        let f = Fixture::with(&[&first]);

        let name = "example.com".parse().unwrap();
        assert!(f.certificates.valid_for(&name, at(0)));
        // webpki cannot read such a time, so no visitor could check it.
        assert_eq!(f.certificates.put(&earlier), Put::Refused);
    }

    #[test]
    fn a_certificate_that_never_is_valid_is_refused() {
        let f = Fixture::new();
        let put = made("example.com", &["example.com"], (2030, 2020));

        assert_eq!(f.certificates.put(&put), Put::Refused);
        assert_eq!(f.files(), NO_FILES);
    }

    #[test]
    fn a_name_is_valid_with_the_certificate_it_would_be_served_with() {
        let now = at(rcgen::date_time_ymd(2026, 1, 1).unix_timestamp());
        let f = Fixture::with(&[&certificate("*.example.com"), &expired("old.example.com")]);
        let valid = |name: &str| f.certificates.valid_for(&name.parse().unwrap(), now);

        assert!(valid("www.example.com"));
        // Its own certificate is the one a visitor gets.
        assert!(!valid("old.example.com"));
        assert!(!valid("example.com"));
        assert!(!valid("a.b.example.com"));

        // One that cannot be read right now is not counted on.
        let wildcard = "*.example.com".parse().unwrap();
        f.certificates.known().kept.insert(wildcard, None);
        assert!(!valid("www.example.com"));
    }

    #[tokio::test]
    async fn an_exact_name_wins_and_a_wildcard_covers_one_label() {
        let exact = certificate("app.example.com");
        let wildcard = certificate("*.example.com");
        let f = Fixture::with(&[&exact, &wildcard]);

        for (name, expected) in [
            ("app.example.com", Some(exact.id)),
            ("APP.example.com", Some(exact.id)),
            ("other.example.com", Some(wildcard.id)),
            ("example.com", None),
            ("a.b.example.com", None),
            ("a.app.example.com", None),
            ("example.org", None),
        ] {
            assert_eq!(found(&f.certificates, name).await, expected, "{name}");
        }
        assert_eq!(f.files(), ["*.example.com", "app.example.com"]);
    }

    #[tokio::test]
    async fn a_new_certificate_takes_the_place_of_the_old_one() {
        let (old, new) = (certificate("example.com"), certificate("example.com"));
        let f = Fixture::with(&[&old]);
        assert_eq!(found(&f.certificates, "example.com").await, Some(old.id));

        // Told of the new one, the proxy keeps the old one until it comes.
        assert_eq!(f.certificates.keep(&list(&[&new])), hosts(&["example.com"]));
        assert_eq!(found(&f.certificates, "example.com").await, Some(old.id));

        assert_eq!(f.certificates.put(&new), Put::Stored);
        assert_eq!(found(&f.certificates, "example.com").await, Some(new.id));
        assert_eq!(f.certificates.keep(&list(&[&new])), NO_HOSTS);
        assert_eq!(f.certificates.len(), 1);
    }

    #[tokio::test]
    async fn a_certificate_not_in_the_list_is_dropped_with_its_file() {
        let (a, b) = (certificate("a.example"), certificate("*.b.example"));
        let f = Fixture::with(&[&a, &b]);
        found(&f.certificates, "a.example").await.unwrap();
        fs::write(f.file(TEMP_FILE), "half a certificate").unwrap();
        fs::write(f.file("not a domain"), "").unwrap();
        fs::write(f.file("B.example"), "").unwrap();

        // In the order of the list.
        let missing = certificate("z.example");
        let other = certificate("c.example");
        assert_eq!(
            f.certificates.keep(&list(&[&missing, &b, &other])),
            hosts(&["z.example", "c.example"])
        );

        assert_eq!(f.files(), ["*.b.example"]);
        assert_eq!(found(&f.certificates, "a.example").await, None);
        assert_eq!(found(&f.certificates, "x.b.example").await, Some(b.id));
        assert_eq!(f.certificates.keep(&CertificateList::default()), NO_HOSTS);
        assert_eq!(f.certificates.len(), 0);
        assert_eq!(f.files(), NO_FILES);
    }

    #[tokio::test]
    async fn a_file_that_cannot_be_removed_is_out_of_use_and_the_others_go() {
        let put = certificate("example.com");
        let f = Fixture::with(&[&put]);
        // A directory is not removed as a file is.
        fs::create_dir(f.file("stuck.example")).unwrap();
        let log = rakitra_testkit::log::capture();

        assert_eq!(f.certificates.keep(&CertificateList::default()), NO_HOSTS);

        assert_eq!(f.files(), ["stuck.example"]);
        assert_eq!(found(&f.certificates, "example.com").await, None);
        assert!(
            log.text().contains("removing dropped certificates failed"),
            "{}",
            log.text()
        );
    }

    #[test]
    fn a_certificate_that_cannot_be_used_is_refused_and_changes_nothing() {
        let good = certificate("example.com");
        let f = Fixture::with(&[&good]);
        let other = certificate("example.com");
        let pem = |put: &PutCertificate| put.chain.as_str().to_owned();
        let key = |put: &PutCertificate| put.key.expose().to_owned();
        let broken = "-----BEGIN CERTIFICATE-----\n!!!\n-----END CERTIFICATE-----\n";
        let junk = "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n";
        let cases = [
            (String::new(), key(&good), "has no certificate"),
            ("hello".to_owned(), key(&good), "has no certificate"),
            (key(&good), key(&good), "has no certificate"),
            (broken.to_owned(), key(&good), "the chain is not valid PEM"),
            (
                pem(&good) + broken,
                key(&good),
                "the chain is not valid PEM",
            ),
            (junk.to_owned(), key(&good), "reading the first certificate"),
            (pem(&good).repeat(11), key(&good), "more than 10"),
            (pem(&good), String::new(), "key is not valid PEM"),
            (pem(&good), pem(&good), "key is not valid PEM"),
            (
                pem(&good),
                "-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----\n".to_owned(),
                "with its key",
            ),
            (pem(&good), key(&other), "with its key"),
        ];
        for (chain, key, expected) in cases {
            let put = of("example.com", chain, key);

            let text = message(f.certificates.check(&put));

            assert!(text.contains(expected), "{expected:?} not in {text:?}");
            assert_eq!(f.certificates.put(&put), Put::Refused, "{expected}");
        }
        assert_eq!(f.certificates.keep(&list(&[&good])), NO_HOSTS);
        assert_eq!(f.restarted().keep(&list(&[&good])), NO_HOSTS);
    }

    #[test]
    fn a_chain_of_ten_certificates_is_the_longest_taken() {
        let one = certificate("example.com");
        let f = Fixture::new();
        let ten = of(
            "example.com",
            one.chain.as_str().repeat(10),
            one.key.expose().to_owned(),
        );

        assert_eq!(f.certificates.put(&ten), Put::Stored);
    }

    #[test]
    fn the_certificate_must_name_the_domain() {
        let f = Fixture::new();
        for (host, names, stored) in [
            ("a.example.com", &["b.example", "a.example.com"][..], true),
            ("a.example.com", &["A.Example.Com"], true),
            ("a.example.com", &["*.example.com"], true),
            ("*.example.com", &["*.example.com"], true),
            ("a.example.com", &["example.com"], false),
            ("a.example.com", &["*.com"], false),
            ("a.b.example.com", &["*.example.com"], false),
            ("example.com", &["*.example.com"], false),
            ("*.example.com", &["example.com", "a.example.com"], false),
            ("*.a.example.com", &["*.example.com"], false),
            ("a.example.com", &[], false),
        ] {
            let put = made(host, names, (2020, 2100));

            let outcome = f.certificates.put(&put);

            assert_eq!(outcome == Put::Stored, stored, "{host} by {names:?}");
        }
    }

    #[test]
    fn an_expired_certificate_is_stored() {
        let f = Fixture::new();

        assert_eq!(f.certificates.put(&expired("example.com")), Put::Stored);
    }

    #[tokio::test]
    async fn a_failed_write_keeps_the_certificate_in_use() {
        let (old, new) = (certificate("example.com"), certificate("example.com"));
        let f = Fixture::with(&[&old]);
        fs::create_dir(f.file(TEMP_FILE)).unwrap();

        assert_eq!(f.certificates.put(&new), Put::Failed);

        assert_eq!(found(&f.certificates, "example.com").await, Some(old.id));
        assert_eq!(f.certificates.keep(&list(&[&new])), hosts(&["example.com"]));
    }

    #[tokio::test]
    async fn broken_files_are_left_out_at_the_start_and_reported_missing() {
        let good = certificate("good.example");
        let moved = certificate("moved.example");
        let f = Fixture::with(&[&good, &moved]);
        let outside = f.state.path().join("outside");
        fs::rename(f.file("moved.example"), &outside).unwrap();
        fs::copy(&outside, f.file("other.example")).unwrap();
        symlink(&outside, f.file("moved.example")).unwrap();
        fs::write(f.file("junk.example"), "{\"key\":\"s3cret\"}").unwrap();
        fs::write(f.file("large.example"), vec![b' '; MAX_FILE_LEN + 1]).unwrap();
        fs::write(f.file("not a domain"), "").unwrap();
        let log = rakitra_testkit::log::capture();

        let restarted = f.restarted();

        assert_eq!(restarted.len(), 1);
        assert_eq!(found(&restarted, "good.example").await, Some(good.id));
        let text = log.text();
        for reason in [
            "is not a regular file; links are not followed",
            "holds the certificate of another domain",
            "junk.example is not a valid certificate file",
            "is larger than 1048576 bytes",
        ] {
            assert!(text.contains(reason), "{reason:?} not in {text}");
        }
        assert!(!text.contains("s3cret"), "{text}");
        assert_eq!(
            restarted.keep(&list(&[&moved, &good])),
            hosts(&["moved.example"])
        );
        // What the link pointed to is not touched.
        assert!(outside.exists());
    }

    #[tokio::test]
    async fn a_certificate_that_went_bad_on_disk_is_not_served() {
        let (empty, gone) = (certificate("empty.example"), certificate("gone.example"));
        let good = certificate("good.example");
        let f = Fixture::with(&[&empty, &gone, &good]);
        let whole = fs::read(f.file("empty.example")).unwrap();
        fs::write(f.file("empty.example"), "").unwrap();
        fs::remove_file(f.file("gone.example")).unwrap();
        let log = rakitra_testkit::log::capture();

        // However many visitors ask, the log says it once.
        for _ in 0..3 {
            assert_eq!(found(&f.certificates, "empty.example").await, None);
            assert_eq!(found(&f.certificates, "gone.example").await, None);
        }

        let text = log.text();
        let said = text.matches("a certificate cannot be used").count();
        assert_eq!(said, 2, "{text}");
        assert!(text.contains("empty.example is not a valid"), "{text}");
        assert!(text.contains("its file is gone"), "{text}");
        // It is forgotten, so the file is not read for every visitor.
        fs::write(f.file("empty.example"), whole).unwrap();
        assert_eq!(found(&f.certificates, "empty.example").await, None);
        // rakitrad is told, and sends them again.
        assert_eq!(
            f.certificates.keep(&list(&[&empty, &gone, &good])),
            hosts(&["empty.example", "gone.example"])
        );
        assert_eq!(f.certificates.put(&gone), Put::Stored);
        assert_eq!(found(&f.certificates, "gone.example").await, Some(gone.id));
    }

    #[tokio::test]
    async fn one_replaced_while_it_was_read_is_not_kept_or_forgotten() {
        let (old, new) = (certificate("example.com"), certificate("example.com"));
        let f = Fixture::with(&[&old]);
        let before = f.kept("example.com");
        let read = f.certificates.load(&old.host).unwrap().unwrap();
        assert_eq!(f.certificates.put(&new), Put::Stored);

        // This visitor still gets the old one, the next the new one.
        let ready = f.certificates.settle(&old.host, before, Ok(read));
        assert_eq!(ready.unwrap().unwrap().kept.id, old.id);
        assert_eq!(found(&f.certificates, "example.com").await, Some(new.id));

        let failed = f
            .certificates
            .settle(&old.host, before, Err(anyhow!("unreadable")));
        assert!(failed.unwrap().is_none());
        assert_eq!(f.certificates.keep(&list(&[&new])), NO_HOSTS);
    }

    #[tokio::test]
    async fn one_the_system_failed_to_read_is_tried_again_and_reported_missing() {
        let put = certificate("example.com");
        let f = Fixture::with(&[&put]);
        let fail = |before| {
            // Too many open files.
            let failure = Err(io::Error::from_raw_os_error(24)).context("reading the file");
            f.certificates.settle(&put.host, before, failure)
        };

        // Said once, however often it fails.
        assert!(fail(f.kept("example.com")).is_err());
        assert!(fail(None).unwrap().is_none());

        assert_eq!(f.certificates.keep(&list(&[&put])), hosts(&["example.com"]));
        // Even without rakitrad, the next visitor is served.
        assert_eq!(found(&f.certificates, "example.com").await, Some(put.id));
        assert_eq!(f.certificates.keep(&list(&[&put])), NO_HOSTS);
    }

    #[test]
    fn a_failed_write_leaves_no_key_behind() {
        let f = Fixture::new();
        // The rename is what fails: the new file is whole by then.
        fs::create_dir(f.file("example.com")).unwrap();

        assert_eq!(f.certificates.put(&certificate("example.com")), Put::Failed);

        assert_eq!(f.files(), ["example.com"]);
    }

    #[test]
    fn a_write_that_was_cut_short_is_cleared_at_the_start() {
        let f = Fixture::new();
        fs::write(f.file(TEMP_FILE), "half a certificate").unwrap();

        f.restarted();

        assert!(!f.file(TEMP_FILE).exists());
        // One that cannot be removed does not stop the proxy.
        fs::create_dir(f.file(TEMP_FILE)).unwrap();
        let log = rakitra_testkit::log::capture();
        f.restarted();
        let text = log.text();
        assert!(text.contains("an unfinished file stays on disk"), "{text}");
    }

    #[tokio::test]
    async fn the_ones_used_last_stay_ready_without_the_disk() {
        let hosts: Vec<String> = (0..=MAX_READY).map(|at| format!("h{at}.example")).collect();
        let f = Fixture::new();
        let key = KeyPair::generate().unwrap();
        let chain = CertificateParams::new(hosts.clone())
            .unwrap()
            .self_signed(&key)
            .unwrap()
            .pem();
        for host in &hosts {
            // Not through `put`, which waits for the disk each time: so
            // many waits take over a minute on a busy one.
            let put = of(host, chain.clone(), key.serialize_pem());
            fs::write(f.file(host), serde_json::to_vec(&put).unwrap()).unwrap();
        }
        let certificates = f.restarted();
        assert_eq!(certificates.len(), hosts.len());
        let (last, others) = hosts.split_last().unwrap();
        for host in others {
            found(&certificates, host).await.unwrap();
        }
        // The first one is used again, so the second is the oldest.
        found(&certificates, "h0.example").await.unwrap();
        found(&certificates, last).await.unwrap();
        for file in f.files() {
            fs::remove_file(f.file(&file)).unwrap();
        }

        for host in &hosts {
            let ready = found(&certificates, host).await.is_some();
            assert_eq!(ready, host != "h1.example", "{host}");
        }
    }

    #[tokio::test]
    async fn what_is_on_disk_counts_when_it_is_not_what_was_known() {
        let (old, new) = (certificate("example.com"), certificate("example.com"));
        let f = Fixture::with(&[&new]);
        let outdated = Kept {
            id: old.id,
            ..f.kept("example.com").unwrap()
        };
        // As after a write that failed only at the very last step.
        f.certificates
            .known()
            .kept
            .insert(old.host.clone(), Some(outdated));

        assert_eq!(found(&f.certificates, "example.com").await, Some(new.id));

        assert_eq!(f.certificates.keep(&list(&[&new])), NO_HOSTS);
        assert_eq!(f.certificates.keep(&list(&[&old])), hosts(&["example.com"]));
    }

    #[tokio::test]
    async fn visitors_who_need_one_certificate_read_it_once() {
        let put = certificate("example.com");
        let f = Fixture::with(&[&put]);
        let name: Hostname = "example.com".parse().unwrap();

        let (a, b) = tokio::join!(f.certificates.find(&name), f.certificates.find(&name));

        assert!(Arc::ptr_eq(&a.unwrap(), &b.unwrap()));
    }

    #[test]
    fn an_unsafe_certificate_directory_stops_the_start() {
        let f = Fixture::new();
        fs::set_permissions(f.dir(), Permissions::from_mode(0o750)).unwrap();
        let text = message(Certificates::open(&f.state));
        assert!(
            text.ends_with(
                "has mode 750; the certificate directory must be private to rakitra-proxy (0700)"
            ),
            "{text}"
        );

        fs::remove_dir(f.dir()).unwrap();
        fs::write(f.dir(), "").unwrap();
        let text = message(Certificates::open(&f.state));
        assert!(text.contains("is not a directory"), "{text}");
    }

    #[test]
    fn an_unreadable_certificate_directory_is_an_error() {
        let f = Fixture::with(&[&certificate("example.com")]);
        fs::set_permissions(f.dir(), Permissions::from_mode(0o000)).unwrap();
        let text = message(Certificates::open(&f.state));
        let log = rakitra_testkit::log::capture();
        let missing = f.certificates.keep(&CertificateList::default());
        fs::set_permissions(f.dir(), Permissions::from_mode(0o700)).unwrap();

        assert!(text.starts_with("reading "), "{text}");
        assert_eq!(missing, NO_HOSTS);
        assert!(
            log.text().contains("removing dropped certificates failed"),
            "{}",
            log.text()
        );
    }

    #[test]
    fn a_domain_covers_itself_or_one_label_below_its_wildcard() {
        for (domain, host, expected) in [
            ("example.com", "example.com", true),
            ("example.com", "www.example.com", false),
            ("*.example.com", "www.example.com", true),
            ("*.example.com", "example.com", false),
            ("*.example.com", "a.www.example.com", false),
            ("*.example.com", "www.example.org", false),
        ] {
            assert_eq!(
                covers(&domain.parse().unwrap(), &host.parse().unwrap()),
                expected,
                "{domain} {host}"
            );
        }
    }

    #[tokio::test]
    async fn the_private_key_is_never_printed() {
        let put = certificate("example.com");
        let f = Fixture::with(&[&put]);

        let ready = f
            .certificates
            .find(&"example.com".parse().unwrap())
            .await
            .unwrap();

        for text in [format!("{ready:?}"), format!("{:?}", f.certificates)] {
            assert!(text.contains("example.com"), "{text}");
            assert!(!text.contains("PRIVATE"), "{text}");
        }
    }
}
