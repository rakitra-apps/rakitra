//! AWS Signature Version 4 for S3 requests (ADR 0063).

use std::fmt::Write as _;

use hmac::{Hmac, KeyInit, Mac};
use secrecy::{ExposeSecret, SecretString};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

/// The algorithm, as `Authorization` names it.
const ALGORITHM: &str = "AWS4-HMAC-SHA256";

/// The keys and the region requests are signed with.
pub(super) struct Credentials<'a> {
    pub(super) access_key: &'a str,
    pub(super) secret: &'a SecretString,
    pub(super) region: &'a str,
}

/// What is signed of a request.
pub(super) struct Canonical<'a> {
    pub(super) method: &'a str,
    /// The path, already percent encoded.
    pub(super) path: &'a str,
    /// The query, already encoded and in order; empty for none.
    pub(super) query: &'a str,
    /// The headers to sign, with lowercase names, in order of name.
    pub(super) headers: &'a [(&'a str, &'a str)],
    /// The SHA-256 of the body, in hex.
    pub(super) payload_hash: &'a str,
}

/// The bytes in lowercase hex.
pub(super) fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut text, byte| {
        // Writing to a string does not fail.
        let _ = write!(text, "{byte:02x}");
        text
    })
}

/// The SHA-256 of `bytes` in hex.
pub(super) fn sha256_hex(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

/// `path` percent encoded as S3 canonical paths are: everything but the
/// unreserved characters and `/`.
pub(super) fn encode_path(path: &str) -> String {
    path.bytes().fold(String::new(), |mut text, byte| {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'/') {
            text.push(char::from(byte));
        } else {
            let _ = write!(text, "%{byte:02X}");
        }
        text
    })
}

/// `unix_secs` as `YYYYMMDDTHHMMSSZ`.
pub(super) fn amz_date(unix_secs: u64) -> String {
    let (days, secs) = (unix_secs / 86_400, unix_secs % 86_400);
    // Howard Hinnant's civil_from_days, for dates after 1970.
    let z = days.saturating_add(719_468);
    let era = z / 146_097;
    let doe = z % 146_097;
    // No step below leaves its range; saturating only says it cannot wrap.
    let leaps = (doe / 1_460, doe / 36_524, doe / 146_096);
    let yoe = doe
        .saturating_sub(leaps.0)
        .saturating_add(leaps.1)
        .saturating_sub(leaps.2)
        / 365;
    let before = 365_u64
        .saturating_mul(yoe)
        .saturating_add(yoe / 4)
        .saturating_sub(yoe / 100);
    let doy = doe.saturating_sub(before);
    let mp = 5_u64.saturating_mul(doy).saturating_add(2) / 153;
    let first = 153_u64.saturating_mul(mp).saturating_add(2) / 5;
    let day = doy.saturating_sub(first).saturating_add(1);
    let month = if mp < 10 {
        mp.saturating_add(3)
    } else {
        mp.saturating_sub(9)
    };
    let year = yoe
        .saturating_add(era.saturating_mul(400))
        .saturating_add(u64::from(month <= 2));
    format!(
        "{year:04}{month:02}{day:02}T{:02}{:02}{:02}Z",
        secs / 3_600,
        secs / 60 % 60,
        secs % 60
    )
}

fn hmac(key: &[u8], data: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
    // HMAC takes a key of any length, so this does not fail.
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(key).ok()?;
    mac.update(data);
    Some(Zeroizing::new(mac.finalize().into_bytes().to_vec()))
}

/// The value of `Authorization` for `request` made at `date`, an
/// [`amz_date`].
pub(super) fn authorization(
    credentials: &Credentials<'_>,
    request: &Canonical<'_>,
    date: &str,
) -> Option<String> {
    let day = date.get(..8)?;
    let mut headers = String::new();
    for (name, value) in request.headers {
        let _ = writeln!(headers, "{name}:{}", value.trim());
    }
    let signed = request
        .headers
        .iter()
        .map(|(name, _)| *name)
        .collect::<Vec<_>>()
        .join(";");
    let canonical = format!(
        "{}\n{}\n{}\n{headers}\n{signed}\n{}",
        request.method, request.path, request.query, request.payload_hash
    );
    let scope = format!("{day}/{}/s3/aws4_request", credentials.region);
    let to_sign = format!(
        "{ALGORITHM}\n{date}\n{scope}\n{}",
        sha256_hex(canonical.as_bytes())
    );
    let start = Zeroizing::new(format!("AWS4{}", credentials.secret.expose_secret()));
    let key = hmac(start.as_bytes(), day.as_bytes())?;
    let key = hmac(&key, credentials.region.as_bytes())?;
    let key = hmac(&key, b"s3")?;
    let key = hmac(&key, b"aws4_request")?;
    let signature = hex(&hmac(&key, to_sign.as_bytes())?);
    Some(format!(
        "{ALGORITHM} Credential={}/{scope},SignedHeaders={signed},Signature={signature}",
        credentials.access_key
    ))
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    /// The examples of the S3 documentation, "Signature Calculations for the
    /// Authorization Header".
    const ACCESS_KEY: &str = "AKIAIOSFODNN7EXAMPLE";
    const SECRET: &str = "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY";
    const DATE: &str = "20130524T000000Z";
    const HOST: &str = "examplebucket.s3.amazonaws.com";

    fn signature(path: &str, query: &str, headers: &[(&str, &str)]) -> String {
        let secret = SecretString::from(SECRET);
        let empty = sha256_hex(b"");
        let credentials = Credentials {
            access_key: ACCESS_KEY,
            secret: &secret,
            region: "us-east-1",
        };
        let request = Canonical {
            method: "GET",
            path,
            query,
            headers,
            payload_hash: &empty,
        };
        let made = authorization(&credentials, &request, DATE).unwrap();
        made.rsplit_once("Signature=").unwrap().1.to_owned()
    }

    #[test]
    fn requests_are_signed_as_the_published_examples() {
        let empty = sha256_hex(b"");
        let object = signature(
            "/test.txt",
            "",
            &[
                ("host", HOST),
                ("range", "bytes=0-9"),
                ("x-amz-content-sha256", &empty),
                ("x-amz-date", DATE),
            ],
        );
        let lifecycle = signature(
            "/",
            "lifecycle=",
            &[
                ("host", HOST),
                ("x-amz-content-sha256", &empty),
                ("x-amz-date", DATE),
            ],
        );

        assert_eq!(
            object,
            "f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"
        );
        assert_eq!(
            lifecycle,
            "fea454ca298b7da1c68078a5d1bdbfbbe0d65c699e0f91ac7a200a0136783543"
        );
    }

    #[test]
    fn dates_and_paths_are_written_as_signed() {
        assert_eq!(amz_date(0), "19700101T000000Z");
        assert_eq!(amz_date(1_369_353_600), "20130524T000000Z");
        assert_eq!(amz_date(951_868_799), "20000229T235959Z");
        assert_eq!(encode_path("/a b/é$.x~"), "/a%20b/%C3%A9%24.x~");
    }
}
