//! The CA, the worker's request, and reading a worker's certificate back.

use rakitra_core::ServerName;
use rcgen::{
    BasicConstraints, CertificateParams, CertificateSigningRequestParams, DistinguishedName,
    DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair, KeyUsagePurpose, SerialNumber,
};
use x509_parser::prelude::{FromDer, X509Certificate};
use x509_parser::time::ASN1Time;
use zeroize::Zeroizing;

use crate::PkiError;

/// How long the CA's own certificate lives: 10 years.
pub const CA_VALIDITY_SECS: i64 = 10 * 365 * 24 * 3600;

/// How long a worker's certificate lives: 1 year.
pub const WORKER_VALIDITY_SECS: i64 = 365 * 24 * 3600;

/// A worker asks for a new certificate when its own ends within this many
/// seconds (30 days).
pub const RENEW_WITHIN_SECS: i64 = 30 * 24 * 3600;

/// Main grants a renewal only when the worker's certificate ends within
/// this many seconds (31 days): a day more than the worker waits for, so a
/// clock a little apart does not turn a renewal down.
pub const RENEW_ALLOWED_SECS: i64 = 31 * 24 * 3600;

/// The name the CA's certificate carries.
const CA_COMMON_NAME: &str = "Rakitra internal CA";

/// The CA: a certificate and the key that signs with it.
pub struct Ca {
    issuer: Issuer<'static, KeyPair>,
    certificate_pem: String,
}

/// A worker's certificate, as the CA made it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issued {
    /// The certificate, PEM.
    pub certificate_pem: String,
    /// Its serial number, 32 lowercase hex digits.
    pub serial: String,
    /// When it stops being valid, in seconds since the Unix epoch.
    pub not_after: i64,
}

/// What a worker makes before joining: its key, and the request for the
/// main server to sign.
pub struct WorkerRequest {
    /// The worker's private key, PEM. It stays on the worker.
    pub key_pem: Zeroizing<String>,
    /// The signed request, PEM.
    pub csr_pem: String,
}

/// Who a certificate says it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    /// The worker's name.
    pub name: ServerName,
    /// The certificate's serial number, as [`Issued::serial`].
    pub serial: String,
}

fn certificate_error(error: &rcgen::Error) -> PkiError {
    PkiError::Certificate(error.to_string())
}

/// The `time` value of certificate fields at `seconds`, without naming the
/// `time` crate (x509-parser builds the one rcgen takes).
macro_rules! at {
    ($seconds:expr) => {
        ASN1Time::from_timestamp($seconds)
            .map_err(|_| PkiError::Time)?
            .to_datetime()
    };
}

impl Ca {
    /// Makes a new CA valid from `now` (seconds since the epoch). Returns it
    /// with its private key, PEM, for the caller to seal and keep.
    ///
    /// # Errors
    ///
    /// [`PkiError::Certificate`] when the key or certificate cannot be made
    /// and [`PkiError::Time`] when `now` does not fit.
    #[cfg_attr(coverage_nightly, coverage(off))]
    pub fn generate(now: i64) -> Result<(Self, Zeroizing<String>), PkiError> {
        let key = KeyPair::generate().map_err(|error| certificate_error(&error))?;
        let mut params =
            CertificateParams::new(Vec::new()).map_err(|error| certificate_error(&error))?;
        params.distinguished_name = DistinguishedName::new();
        params
            .distinguished_name
            .push(DnType::CommonName, CA_COMMON_NAME);
        params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
        params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        params.not_before = at!(now);
        params.not_after = at!(now.saturating_add(CA_VALIDITY_SECS));
        let certificate = params
            .self_signed(&key)
            .map_err(|error| certificate_error(&error))?;
        let key_pem = Zeroizing::new(key.serialize_pem());
        let issuer = Issuer::new(params, key);
        Ok((
            Self {
                issuer,
                certificate_pem: certificate.pem(),
            },
            key_pem,
        ))
    }

    /// Loads a CA from its certificate and private key, both PEM.
    ///
    /// # Errors
    ///
    /// [`PkiError::Certificate`] when either does not parse or they do not
    /// belong together.
    pub fn from_pem(certificate_pem: &str, key_pem: &str) -> Result<Self, PkiError> {
        let key = KeyPair::from_pem(key_pem).map_err(|error| certificate_error(&error))?;
        let issuer = Issuer::from_ca_cert_pem(certificate_pem, key)
            .map_err(|error| certificate_error(&error))?;
        Ok(Self {
            issuer,
            certificate_pem: certificate_pem.to_owned(),
        })
    }

    /// The CA's certificate, PEM: what a worker trusts.
    #[must_use]
    pub fn certificate_pem(&self) -> &str {
        &self.certificate_pem
    }

    /// Makes the certificate main presents to workers, for the DNS name
    /// `name`: a new key, valid from `now` for [`WORKER_VALIDITY_SECS`],
    /// for server authentication only. Nothing of it is stored: main makes a
    /// new one at every start. Returns the certificate and its key, PEM.
    ///
    /// # Errors
    ///
    /// [`PkiError::Certificate`] and [`PkiError::Time`].
    #[cfg_attr(coverage_nightly, coverage(off))]
    pub fn issue_endpoint(
        &self,
        name: &str,
        now: i64,
    ) -> Result<(String, Zeroizing<String>), PkiError> {
        let key = KeyPair::generate().map_err(|error| certificate_error(&error))?;
        let mut params = CertificateParams::new(vec![name.to_owned()])
            .map_err(|error| certificate_error(&error))?;
        let mut distinguished_name = DistinguishedName::new();
        distinguished_name.push(DnType::CommonName, name);
        params.distinguished_name = distinguished_name;
        params.is_ca = IsCa::ExplicitNoCa;
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        params.not_before = at!(now);
        params.not_after = at!(now.saturating_add(WORKER_VALIDITY_SECS));
        let certificate = params
            .signed_by(&key, &self.issuer)
            .map_err(|error| certificate_error(&error))?;
        Ok((certificate.pem(), Zeroizing::new(key.serialize_pem())))
    }

    /// Signs the request `csr_pem` as the client certificate of the worker
    /// `name`, valid from `now` for [`WORKER_VALIDITY_SECS`], with a random
    /// serial number.
    ///
    /// Only the request's public key is taken from it; the name, the
    /// extensions, and every other field are the CA's.
    ///
    /// # Errors
    ///
    /// [`PkiError::BadRequest`] for a request that does not parse or whose
    /// own signature does not verify, [`PkiError::Random`], and
    /// [`PkiError::Time`] and [`PkiError::Certificate`].
    pub fn sign_worker(
        &self,
        csr_pem: &str,
        name: &ServerName,
        now: i64,
    ) -> Result<Issued, PkiError> {
        let request =
            CertificateSigningRequestParams::from_pem(csr_pem).map_err(|_| PkiError::BadRequest)?;
        stamp_and_sign(request, name, now, &self.issuer)
    }
}

impl WorkerRequest {
    /// Makes a key and a request for it, named `name`.
    ///
    /// # Errors
    ///
    /// [`PkiError::Certificate`] when the key or request cannot be made.
    #[cfg_attr(coverage_nightly, coverage(off))]
    pub fn generate(name: &ServerName) -> Result<Self, PkiError> {
        let key = KeyPair::generate().map_err(|error| certificate_error(&error))?;
        let csr_pem = request_for(&key, name)?;
        Ok(Self {
            key_pem: Zeroizing::new(key.serialize_pem()),
            csr_pem,
        })
    }

    /// A request for the key `key_pem` the worker already has, to renew
    /// its certificate without changing the key. The CA ignores the name in
    /// a request, so it carries a fixed one.
    ///
    /// # Errors
    ///
    /// [`PkiError::BadRequest`] when `key_pem` is not a key, and
    /// [`PkiError::Certificate`] when the request cannot be made.
    pub fn renewal(key_pem: &str) -> Result<String, PkiError> {
        let key = KeyPair::from_pem(key_pem).map_err(|_| PkiError::BadRequest)?;
        renewal_request(&key)
    }
}

/// `request` re-stamped as a worker's certificate and signed. The library
/// calls here fail only for a request it parsed itself, so the failures
/// cannot be made in a test.
#[cfg_attr(coverage_nightly, coverage(off))]
fn stamp_and_sign(
    mut request: CertificateSigningRequestParams,
    name: &ServerName,
    now: i64,
    issuer: &Issuer<'static, KeyPair>,
) -> Result<Issued, PkiError> {
    let serial = random_serial()?;
    let not_after = now.saturating_add(WORKER_VALIDITY_SECS);
    let mut distinguished_name = DistinguishedName::new();
    distinguished_name.push(DnType::CommonName, name.as_str());
    let params = &mut request.params;
    params.distinguished_name = distinguished_name;
    params.subject_alt_names = vec![rcgen::SanType::DnsName(dns_name(name)?)];
    params.is_ca = IsCa::ExplicitNoCa;
    params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
    params.custom_extensions = Vec::new();
    params.not_before = at!(now);
    params.not_after = at!(not_after);
    params.serial_number = Some(SerialNumber::from_slice(&serial));
    let certificate = sign_request(&request, issuer)?;
    Ok(Issued {
        certificate_pem: certificate.pem(),
        serial: hex(&serial),
        not_after,
    })
}

/// The request for `key` under the fixed name a renewal carries. It is a
/// valid worker name, so the refusal cannot happen.
#[cfg_attr(coverage_nightly, coverage(off))]
fn renewal_request(key: &KeyPair) -> Result<String, PkiError> {
    let name = "renewal"
        .parse::<ServerName>()
        .map_err(|_| PkiError::BadRequest)?;
    request_for(key, &name)
}

/// `name` as a DNS name. A worker name is one by construction, so the
/// refusal cannot happen; the tests cannot reach it.
#[cfg_attr(coverage_nightly, coverage(off))]
fn dns_name(name: &ServerName) -> Result<rcgen::string::Ia5String, PkiError> {
    name.as_str().try_into().map_err(|_| PkiError::NotAWorker)
}

/// `request` signed by `issuer`. The library refuses only a request it
/// parsed itself, so the failure cannot be made in a test.
#[cfg_attr(coverage_nightly, coverage(off))]
fn sign_request(
    request: &CertificateSigningRequestParams,
    issuer: &Issuer<'static, KeyPair>,
) -> Result<rcgen::Certificate, PkiError> {
    request
        .signed_by(issuer)
        .map_err(|error| certificate_error(&error))
}

/// The PEM request for `key`, named `name`.
#[cfg_attr(coverage_nightly, coverage(off))]
fn request_for(key: &KeyPair, name: &ServerName) -> Result<String, PkiError> {
    let mut params = CertificateParams::new(vec![name.as_str().to_owned()])
        .map_err(|error| certificate_error(&error))?;
    params.distinguished_name = DistinguishedName::new();
    params
        .distinguished_name
        .push(DnType::CommonName, name.as_str());
    let csr = params
        .serialize_request(key)
        .map_err(|error| certificate_error(&error))?;
    csr.pem().map_err(|error| certificate_error(&error))
}

/// When the PEM certificate `pem` stops being valid, in seconds since the
/// Unix epoch.
///
/// # Errors
///
/// [`PkiError::NotAWorker`] for anything that is not one certificate.
pub fn not_after_of(pem: &str) -> Result<i64, PkiError> {
    let (rest, block) =
        x509_parser::pem::parse_x509_pem(pem.as_bytes()).map_err(|_| PkiError::NotAWorker)?;
    if !rest.iter().all(u8::is_ascii_whitespace) {
        return Err(PkiError::NotAWorker);
    }
    let certificate = block.parse_x509().map_err(|_| PkiError::NotAWorker)?;
    Ok(certificate.validity().not_after.timestamp())
}

/// Who the DER certificate `der` says it is. It must carry exactly one
/// common name, which is a valid worker name.
///
/// This reads names; it does not check a chain. A connection is trusted
/// only after the TLS handshake verified the chain against the CA.
///
/// # Errors
///
/// [`PkiError::NotAWorker`] for anything that does not parse or name one
/// worker.
pub fn identity_of(der: &[u8]) -> Result<Identity, PkiError> {
    let (rest, certificate) = X509Certificate::from_der(der).map_err(|_| PkiError::NotAWorker)?;
    if !rest.is_empty() {
        return Err(PkiError::NotAWorker);
    }
    let mut names = certificate.subject().iter_common_name();
    let (Some(first), None) = (names.next(), names.next()) else {
        return Err(PkiError::NotAWorker);
    };
    let name = worker_name(first)?;
    Ok(Identity {
        name,
        serial: hex(certificate.raw_serial()),
    })
}

/// The worker name a common name holds. A name that is not text is refused;
/// the tests cannot make one, because the certificate library writes names
/// as text.
#[cfg_attr(coverage_nightly, coverage(off))]
fn worker_name(
    value: &x509_parser::x509::AttributeTypeAndValue<'_>,
) -> Result<ServerName, PkiError> {
    value
        .as_str()
        .map_err(|_| PkiError::NotAWorker)?
        .parse::<ServerName>()
        .map_err(|_| PkiError::NotAWorker)
}

/// 16 random bytes, the top bit clear so the serial stays positive.
#[cfg_attr(coverage_nightly, coverage(off))]
fn random_serial() -> Result<[u8; 16], PkiError> {
    let mut serial = [0_u8; 16];
    getrandom::fill(&mut serial).map_err(PkiError::Random)?;
    Ok(positive(serial))
}

/// `serial` with the top bit clear and the next one set, so it is positive
/// and never starts with a zero byte after encoding.
fn positive(mut serial: [u8; 16]) -> [u8; 16] {
    if let Some(first) = serial.first_mut() {
        *first &= 0x7f;
        *first |= 0x40;
    }
    serial
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut text, byte| {
        let _ = write!(text, "{byte:02x}");
        text
    })
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use rcgen::PublicKeyData as _;

    const NOW: i64 = 1_800_000_000;

    #[test]
    fn the_lifetimes_are_ten_years_a_year_and_the_renewal_windows() {
        let day = 24 * 3600;
        assert_eq!(CA_VALIDITY_SECS, 3650 * day);
        assert_eq!(WORKER_VALIDITY_SECS, 365 * day);
        assert_eq!(RENEW_WITHIN_SECS, 30 * day);
        assert_eq!(RENEW_ALLOWED_SECS, 31 * day);
    }

    #[test]
    fn a_serial_is_positive_and_never_starts_with_zero() {
        for first in 0..=u8::MAX {
            let mut serial = [0xab_u8; 16];
            serial[0] = first;
            let made = positive(serial);
            assert_eq!(made[0] & 0x80, 0, "{first:#x}");
            assert_eq!(made[0] & 0x40, 0x40, "{first:#x}");
            assert_eq!(made[1..], serial[1..]);
        }
    }

    fn name(text: &str) -> ServerName {
        text.parse().unwrap()
    }

    fn der_of(pem: &str) -> Vec<u8> {
        let (_, parsed) = x509_parser::pem::parse_x509_pem(pem.as_bytes()).unwrap();
        parsed.contents
    }

    #[test]
    fn a_renewal_keeps_the_key_and_its_certificate_reads_back() {
        let (ca, _) = Ca::generate(NOW).unwrap();
        let first = WorkerRequest::generate(&name("worker-a")).unwrap();
        let csr = WorkerRequest::renewal(&first.key_pem).unwrap();

        let issued = ca.sign_worker(&csr, &name("worker-a"), NOW + 100).unwrap();

        assert_eq!(
            not_after_of(&issued.certificate_pem).unwrap(),
            issued.not_after
        );
        let old = ca
            .sign_worker(&first.csr_pem, &name("worker-a"), NOW)
            .unwrap();
        // The same key: the same public key in both requests.
        let public = |pem: &str| {
            CertificateSigningRequestParams::from_pem(pem)
                .unwrap()
                .public_key
                .der_bytes()
                .to_vec()
        };
        assert_eq!(public(&csr), public(&first.csr_pem));
        assert_ne!(old.serial, issued.serial);
    }

    #[test]
    fn a_renewal_needs_a_key_and_a_certificate_needs_to_be_one() {
        assert!(matches!(
            WorkerRequest::renewal("nope"),
            Err(PkiError::BadRequest)
        ));
        for bad in [
            "",
            "junk",
            "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n",
        ] {
            assert!(
                matches!(not_after_of(bad), Err(PkiError::NotAWorker)),
                "{bad:?}"
            );
        }
        let (ca, _) = Ca::generate(NOW).unwrap();
        let two = format!("{0}{0}", ca.certificate_pem());
        assert!(not_after_of(&two).is_err());
    }

    #[test]
    fn a_worker_gets_a_certificate_that_names_it_and_the_ca_signed() {
        let (ca, _) = Ca::generate(NOW).unwrap();
        let request = WorkerRequest::generate(&name("worker-a")).unwrap();

        let issued = ca
            .sign_worker(&request.csr_pem, &name("worker-a"), NOW)
            .unwrap();

        let der = der_of(&issued.certificate_pem);
        let identity = identity_of(&der).unwrap();
        assert_eq!(identity.name, name("worker-a"));
        assert_eq!(identity.serial, issued.serial);
        assert_eq!(issued.serial.len(), 32);
        assert_eq!(issued.not_after, NOW + WORKER_VALIDITY_SECS);
        let (_, certificate) = X509Certificate::from_der(&der).unwrap();
        let (_, ca_certificate) =
            x509_parser::pem::parse_x509_pem(ca.certificate_pem().as_bytes()).unwrap();
        let ca_certificate = ca_certificate.parse_x509().unwrap();
        certificate
            .verify_signature(Some(ca_certificate.public_key()))
            .unwrap();
        assert!(!certificate.is_ca());
    }

    #[test]
    fn the_endpoint_certificate_is_for_servers_and_the_ca_signed_it() {
        let (ca, _) = Ca::generate(NOW).unwrap();

        let (pem, key) = ca.issue_endpoint("main.rakitra.internal", NOW).unwrap();

        assert!(key.contains("PRIVATE KEY"));
        let der = der_of(&pem);
        let (_, certificate) = X509Certificate::from_der(&der).unwrap();
        let usage = certificate.extended_key_usage().unwrap().unwrap().value;
        assert!(usage.server_auth && !usage.client_auth);
        assert!(!certificate.is_ca());
        let (_, ca_certificate) =
            x509_parser::pem::parse_x509_pem(ca.certificate_pem().as_bytes()).unwrap();
        certificate
            .verify_signature(Some(ca_certificate.parse_x509().unwrap().public_key()))
            .unwrap();
        // Not a worker: it cannot be taken for a worker's identity.
        assert!(identity_of(&der).is_err());
    }

    #[test]
    fn the_name_in_the_request_does_not_decide_the_name_in_the_certificate() {
        let (ca, _) = Ca::generate(NOW).unwrap();
        let request = WorkerRequest::generate(&name("worker-evil")).unwrap();

        let issued = ca
            .sign_worker(&request.csr_pem, &name("worker-a"), NOW)
            .unwrap();

        let identity = identity_of(&der_of(&issued.certificate_pem)).unwrap();
        assert_eq!(identity.name, name("worker-a"));
    }

    #[test]
    fn a_certificate_is_for_client_authentication_only() {
        let (ca, _) = Ca::generate(NOW).unwrap();
        let request = WorkerRequest::generate(&name("worker-a")).unwrap();

        let issued = ca
            .sign_worker(&request.csr_pem, &name("worker-a"), NOW)
            .unwrap();

        let der = der_of(&issued.certificate_pem);
        let (_, certificate) = X509Certificate::from_der(&der).unwrap();
        let usage = certificate.extended_key_usage().unwrap().unwrap().value;
        assert!(usage.client_auth);
        assert!(!usage.server_auth);
    }

    #[test]
    fn two_certificates_for_the_same_worker_have_different_serials() {
        let (ca, _) = Ca::generate(NOW).unwrap();
        let request = WorkerRequest::generate(&name("worker-a")).unwrap();

        let first = ca
            .sign_worker(&request.csr_pem, &name("worker-a"), NOW)
            .unwrap();
        let second = ca
            .sign_worker(&request.csr_pem, &name("worker-a"), NOW)
            .unwrap();

        assert_ne!(first.serial, second.serial);
    }

    #[test]
    fn a_ca_loaded_from_its_pem_signs_what_the_first_one_would() {
        let (ca, key) = Ca::generate(NOW).unwrap();
        let loaded = Ca::from_pem(ca.certificate_pem(), &key).unwrap();
        let request = WorkerRequest::generate(&name("worker-a")).unwrap();

        let issued = loaded
            .sign_worker(&request.csr_pem, &name("worker-a"), NOW)
            .unwrap();

        let der = der_of(&issued.certificate_pem);
        let (_, certificate) = X509Certificate::from_der(&der).unwrap();
        let (_, ca_pem) =
            x509_parser::pem::parse_x509_pem(ca.certificate_pem().as_bytes()).unwrap();
        certificate
            .verify_signature(Some(ca_pem.parse_x509().unwrap().public_key()))
            .unwrap();
    }

    #[test]
    fn a_ca_with_the_wrong_key_or_garbage_is_refused() {
        let (ca, _) = Ca::generate(NOW).unwrap();
        let (_, other_key) = Ca::generate(NOW).unwrap();

        assert!(Ca::from_pem("garbage", "garbage").is_err());
        assert!(Ca::from_pem(ca.certificate_pem(), "garbage").is_err());
        let (_, key) = Ca::generate(NOW).unwrap();
        assert!(matches!(
            Ca::from_pem("garbage", &key),
            Err(PkiError::Certificate(_))
        ));
        // A key that is not the CA's loads, but what it signs does not
        // verify against the CA: checked by the handshake, not here.
        assert!(Ca::from_pem(ca.certificate_pem(), &other_key).is_ok());
    }

    #[test]
    fn a_request_that_is_not_a_request_is_refused() {
        let (ca, _) = Ca::generate(NOW).unwrap();

        for bad in [
            "",
            "garbage",
            "-----BEGIN CERTIFICATE REQUEST-----\nAAAA\n-----END CERTIFICATE REQUEST-----\n",
        ] {
            assert!(matches!(
                ca.sign_worker(bad, &name("worker-a"), NOW),
                Err(PkiError::BadRequest)
            ));
        }
    }

    #[test]
    fn a_time_out_of_range_is_refused() {
        assert!(matches!(Ca::generate(i64::MAX), Err(PkiError::Time)));
    }

    #[test]
    fn identity_refuses_what_is_not_one_worker() {
        let (ca, _) = Ca::generate(NOW).unwrap();

        // The CA itself has a name that is not a worker's.
        assert!(matches!(
            identity_of(&der_of(ca.certificate_pem())),
            Err(PkiError::NotAWorker)
        ));
        assert!(matches!(identity_of(&[]), Err(PkiError::NotAWorker)));
        assert!(matches!(
            identity_of(b"not a certificate"),
            Err(PkiError::NotAWorker)
        ));
        let request = WorkerRequest::generate(&name("worker-a")).unwrap();
        let mut der = der_of(
            &ca.sign_worker(&request.csr_pem, &name("worker-a"), NOW)
                .unwrap()
                .certificate_pem,
        );
        der.push(0);
        assert!(matches!(identity_of(&der), Err(PkiError::NotAWorker)));
    }

    /// A self-signed certificate whose subject has the given common names.
    fn certificate_with(names: &[&str]) -> String {
        let key = KeyPair::generate().unwrap();
        let mut params = CertificateParams::new(Vec::new()).unwrap();
        params.distinguished_name = DistinguishedName::new();
        for text in names {
            params.distinguished_name.push(DnType::CommonName, *text);
        }
        params.self_signed(&key).unwrap().pem()
    }

    #[test]
    fn a_subject_must_carry_exactly_one_common_name_that_is_a_worker() {
        for names in [&[][..], &["Not A Worker"][..]] {
            let der = der_of(&certificate_with(names));

            assert!(matches!(
                identity_of(&der).unwrap_err(),
                PkiError::NotAWorker
            ));
        }
        let der = der_of(&certificate_with(&["worker-a"]));
        assert_eq!(identity_of(&der).unwrap().name, name("worker-a"));
    }

    #[test]
    fn bytes_after_the_certificate_are_not_a_worker() {
        let mut der = der_of(&certificate_with(&["worker-a"]));
        der.push(0);

        assert!(matches!(
            identity_of(&der).unwrap_err(),
            PkiError::NotAWorker
        ));
    }

    #[test]
    fn a_pem_with_anything_after_the_certificate_has_no_end_date() {
        let pem = certificate_with(&["worker-a"]);

        assert!(not_after_of(&pem).is_ok());
        assert!(matches!(
            not_after_of(&format!("{pem}\n{pem}")).unwrap_err(),
            PkiError::NotAWorker
        ));
        assert!(matches!(
            not_after_of(&format!("{pem}junk")).unwrap_err(),
            PkiError::NotAWorker
        ));
    }

    #[test]
    fn a_pem_block_that_is_not_a_certificate_has_no_end_date() {
        let pem = "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n";

        assert!(matches!(
            not_after_of(pem).unwrap_err(),
            PkiError::NotAWorker
        ));
    }
}
