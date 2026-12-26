//! AWS Route 53, signed with Signature Version 4. The service is global and
//! its endpoint signs for `us-east-1`. A record set holds all the values of
//! its name, so each call reads the set, changes it and writes it back.

use std::fmt::Write as _;
use std::sync::Arc;

use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use super::{TTL, invalid, no_config, quoted};
use crate::http::transport_error;
use crate::{
    BoxFuture, BuildError, DnsError, DnsProvider, Http, HttpRequest, Method, RecordHandle,
    RecordName, TxtValue, ZoneName,
};

const HOST: &str = "route53.amazonaws.com";
const REGION: &str = "us-east-1";
const SERVICE: &str = "route53";
const API: &str = "/2013-04-01";

/// An AWS account's hosted zones.
pub struct Route53 {
    key_id: String,
    secret: Zeroizing<String>,
    http: Arc<dyn Http>,
    clock: fn() -> u64,
}

impl std::fmt::Debug for Route53 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Route53")
            .field("key_id", &self.key_id)
            .finish_non_exhaustive()
    }
}

fn unix_seconds() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

impl Route53 {
    /// `credentials` is `access_key_id:secret_access_key`.
    ///
    /// # Errors
    ///
    /// [`BuildError::Invalid`] for a config (it takes none) or credentials that do not fit.
    pub fn new(config: &str, credentials: &str, http: Arc<dyn Http>) -> Result<Self, BuildError> {
        Self::with(config, credentials, http, unix_seconds)
    }

    /// [`Route53::new`] with the clock chosen.
    ///
    /// # Errors
    ///
    /// As [`Route53::new`].
    pub fn with(
        config: &str,
        credentials: &str,
        http: Arc<dyn Http>,
        clock: fn() -> u64,
    ) -> Result<Self, BuildError> {
        no_config(config)?;
        let (key_id, secret) = credentials
            .trim()
            .split_once(':')
            .filter(|(id, secret)| {
                (16..=128).contains(&id.len())
                    && id.bytes().all(|b| b.is_ascii_alphanumeric())
                    && (16..=128).contains(&secret.len())
                    && secret.bytes().all(|b| (0x21..=0x7e).contains(&b))
            })
            .ok_or_else(|| invalid("the credentials: access_key_id:secret_access_key"))?;
        Ok(Self {
            key_id: key_id.to_owned(),
            secret: Zeroizing::new(secret.to_owned()),
            http,
            clock,
        })
    }

    /// One signed call; returns the body when the status is 2xx.
    async fn call(
        &self,
        method: Method,
        path: &str,
        query: &str,
        body: Option<String>,
    ) -> Result<String, DnsError> {
        let target = if query.is_empty() {
            path.to_owned()
        } else {
            format!("{path}?{query}")
        };
        let payload = body.unwrap_or_default().into_bytes();
        let stamp = Stamp::at((self.clock)());
        let payload_hash = hex(&Sha256::digest(&payload));
        let headers = [
            ("host", HOST),
            ("x-amz-content-sha256", payload_hash.as_str()),
            ("x-amz-date", stamp.amz_date.as_str()),
        ];
        let authorization = authorization(
            &self.key_id,
            self.secret.as_bytes(),
            &stamp,
            method.as_str(),
            path,
            query,
            &headers,
            &payload_hash,
            SERVICE,
        );
        let mut request = HttpRequest::new(method, HOST, &target)
            .header("x-amz-date", &stamp.amz_date)
            .header("x-amz-content-sha256", &payload_hash)
            .header("Authorization", &authorization);
        if !payload.is_empty() {
            request = request.header("Content-Type", "text/xml");
            request.body = payload;
        }
        let response = self.http.call(request).await.map_err(transport_error)?;
        let text = String::from_utf8_lossy(&response.body).into_owned();
        if (200..300).contains(&response.status) {
            return Ok(text);
        }
        Err(
            if text.contains("<Code>Throttling") || response.status == 429 {
                DnsError::RateLimited
            } else if text.contains("<Code>NoSuchHostedZone") {
                DnsError::ZoneNotFound
            } else if matches!(response.status, 401 | 403) {
                DnsError::Auth
            } else if response.status == 400 {
                DnsError::Rejected
            } else {
                DnsError::Unavailable
            },
        )
    }

    /// The id of the public hosted zone `zone`.
    async fn zone_id(&self, zone: &ZoneName) -> Result<String, DnsError> {
        let text = self
            .call(Method::Get, &format!("{API}/hostedzone"), "", None)
            .await?;
        hosted_zones(&text)
            .into_iter()
            .find(|(name, _)| name == zone)
            .map(|(_, id)| id)
            .ok_or(DnsError::ZoneNotFound)
    }

    /// The values (as written in the zone) and TTL of the TXT set at `fqdn`.
    async fn read(&self, zone_id: &str, fqdn: &str) -> Result<(Vec<String>, u32), DnsError> {
        let query = format!("maxitems=1&name={fqdn}.&type=TXT");
        let text = self
            .call(
                Method::Get,
                &format!("{API}/hostedzone/{zone_id}/rrset"),
                &query,
                None,
            )
            .await?;
        let wanted = format!("{fqdn}.");
        let found = segments(&text, "ResourceRecordSet")
            .into_iter()
            .next()
            .filter(|set| {
                tag(set, "Name").is_some_and(|n| n.eq_ignore_ascii_case(&wanted))
                    && tag(set, "Type") == Some("TXT")
            });
        Ok(found.map_or((Vec::new(), TTL), |set| {
            let ttl = tag(set, "TTL").and_then(|t| t.parse().ok()).unwrap_or(TTL);
            let values = tags(set, "Value").into_iter().map(unescape).collect();
            (values, ttl)
        }))
    }

    async fn change(
        &self,
        zone_id: &str,
        fqdn: &str,
        action: &str,
        values: &[String],
        ttl: u32,
    ) -> Result<(), DnsError> {
        let records = values.iter().fold(String::new(), |mut records, v| {
            let _ = write!(
                records,
                "<ResourceRecord><Value>{}</Value></ResourceRecord>",
                escape(v)
            );
            records
        });
        let xml = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
<ChangeResourceRecordSetsRequest xmlns=\"https://route53.amazonaws.com/doc/2013-04-01/\">\
<ChangeBatch><Changes><Change><Action>{action}</Action><ResourceRecordSet>\
<Name>{fqdn}.</Name><Type>TXT</Type><TTL>{ttl}</TTL><ResourceRecords>{records}</ResourceRecords>\
</ResourceRecordSet></Change></Changes></ChangeBatch></ChangeResourceRecordSetsRequest>"
        );
        self.call(
            Method::Post,
            &format!("{API}/hostedzone/{zone_id}/rrset"),
            "",
            Some(xml),
        )
        .await
        .map(|_| ())
    }
}

impl DnsProvider for Route53 {
    fn zones(&self) -> BoxFuture<'_, Result<Vec<ZoneName>, DnsError>> {
        Box::pin(async move {
            let text = self
                .call(Method::Get, &format!("{API}/hostedzone"), "", None)
                .await?;
            let mut zones: Vec<ZoneName> = hosted_zones(&text)
                .into_iter()
                .map(|(name, _)| name)
                .collect();
            zones.sort_by(|a, b| a.as_str().cmp(b.as_str()));
            zones.dedup();
            Ok(zones)
        })
    }

    fn present<'a>(
        &'a self,
        zone: &'a ZoneName,
        name: &'a RecordName,
        value: &'a TxtValue,
    ) -> BoxFuture<'a, Result<RecordHandle, DnsError>> {
        Box::pin(async move {
            let handle_text = format!("{}|{}|{}", zone, name.as_str(), value.as_str());
            let handle = RecordHandle::new(&handle_text).map_err(|_| DnsError::Rejected)?;
            let zone_id = self.zone_id(zone).await?;
            let (mut values, ttl) = self.read(&zone_id, name.as_str()).await?;
            let mine = quoted(value.as_str());
            if values.contains(&mine) {
                return Ok(handle);
            }
            let action = if values.is_empty() {
                "CREATE"
            } else {
                "UPSERT"
            };
            values.push(mine);
            self.change(&zone_id, name.as_str(), action, &values, ttl)
                .await?;
            Ok(handle)
        })
    }

    fn cleanup<'a>(
        &'a self,
        zone: &'a ZoneName,
        handle: &'a RecordHandle,
    ) -> BoxFuture<'a, Result<(), DnsError>> {
        Box::pin(async move {
            let mut parts = handle.as_str().splitn(3, '|');
            let (Some(_), Some(fqdn), Some(value)) = (parts.next(), parts.next(), parts.next())
            else {
                return Err(DnsError::Rejected);
            };
            let fqdn = RecordName::parse(fqdn).map_err(|_| DnsError::Rejected)?;
            let zone_id = self.zone_id(zone).await?;
            let (values, ttl) = self.read(&zone_id, fqdn.as_str()).await?;
            let mine = quoted(value);
            let rest: Vec<String> = values.iter().filter(|v| **v != mine).cloned().collect();
            if rest.len() == values.len() {
                return Ok(());
            }
            if rest.is_empty() {
                self.change(&zone_id, fqdn.as_str(), "DELETE", &values, ttl)
                    .await
            } else {
                self.change(&zone_id, fqdn.as_str(), "UPSERT", &rest, ttl)
                    .await
            }
        })
    }
}

/// The public hosted zones in a `ListHostedZones` answer, with their ids.
fn hosted_zones(text: &str) -> Vec<(ZoneName, String)> {
    segments(text, "HostedZone")
        .into_iter()
        .filter(|zone| tag(zone, "PrivateZone") != Some("true"))
        .filter_map(|zone| {
            let name = ZoneName::parse(tag(zone, "Name")?.trim_end_matches('.')).ok()?;
            let id = tag(zone, "Id")?.rsplit('/').next()?;
            let plain = !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric());
            plain.then(|| (name, id.to_owned()))
        })
        .collect()
}

/// The text between each `<name>` and `</name>`, outermost first.
fn segments<'a>(text: &'a str, name: &str) -> Vec<&'a str> {
    let (open, close) = (format!("<{name}>"), format!("</{name}>"));
    let mut found = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find(&open) {
        let after = rest.get(start.saturating_add(open.len())..).unwrap_or("");
        let Some(end) = after.find(&close) else { break };
        found.push(after.get(..end).unwrap_or(""));
        rest = after.get(end.saturating_add(close.len())..).unwrap_or("");
    }
    found
}

fn tags<'a>(text: &'a str, name: &str) -> Vec<&'a str> {
    segments(text, name)
}

fn tag<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    segments(text, name).into_iter().next()
}

fn unescape(text: &str) -> String {
    text.replace("&quot;", "\"")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len().saturating_mul(2));
    for byte in bytes {
        out.push(char::from(
            DIGITS.get(usize::from(byte >> 4)).copied().unwrap_or(b'0'),
        ));
        out.push(char::from(
            DIGITS
                .get(usize::from(byte & 0x0f))
                .copied()
                .unwrap_or(b'0'),
        ));
    }
    out
}

fn hmac(key: &[u8], data: &[u8]) -> Vec<u8> {
    Hmac::<Sha256>::new_from_slice(key).map_or_else(
        |_| Vec::new(),
        |mut mac| {
            mac.update(data);
            mac.finalize().into_bytes().to_vec()
        },
    )
}

/// The moment of a signature, in the two forms `SigV4` writes it.
struct Stamp {
    /// `20150830T123600Z`.
    amz_date: String,
    /// `20150830`.
    date: String,
}

impl Stamp {
    fn at(seconds: u64) -> Self {
        let days = i64::try_from(seconds / 86_400).unwrap_or(0);
        let of_day = seconds % 86_400;
        let (year, month, day) = civil(days);
        let date = format!("{year:04}{month:02}{day:02}");
        Self {
            amz_date: format!(
                "{date}T{:02}{:02}{:02}Z",
                of_day / 3600,
                of_day % 3600 / 60,
                of_day % 60
            ),
            date,
        }
    }
}

/// The proleptic Gregorian date `days` after 1970-01-01 (Howard Hinnant's
/// `civil_from_days`).
const fn civil(days: i64) -> (i64, i64, i64) {
    let z = days.wrapping_add(719_468);
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = doe
        .wrapping_sub(doe / 1460)
        .wrapping_add(doe / 36_524)
        .wrapping_sub(doe / 146_096)
        / 365;
    let doy = doe.wrapping_sub(
        yoe.wrapping_mul(365)
            .wrapping_add(yoe / 4)
            .wrapping_sub(yoe / 100),
    );
    let mp = doy.wrapping_mul(5).wrapping_add(2) / 153;
    let day = doy
        .wrapping_sub(mp.wrapping_mul(153).wrapping_add(2) / 5)
        .wrapping_add(1);
    let month = if mp < 10 {
        mp.wrapping_add(3)
    } else {
        mp.wrapping_sub(9)
    };
    let year = yoe
        .wrapping_add(era.wrapping_mul(400))
        .wrapping_add(if month <= 2 { 1 } else { 0 });
    (year, month, day)
}

/// The `Authorization` header value of a signed request.
#[allow(clippy::too_many_arguments)]
fn authorization(
    key_id: &str,
    secret: &[u8],
    stamp: &Stamp,
    method: &str,
    path: &str,
    query: &str,
    headers: &[(&str, &str)],
    payload_hash: &str,
    service: &str,
) -> String {
    let mut canonical_headers = String::new();
    for (name, value) in headers {
        let _ = writeln!(canonical_headers, "{name}:{value}");
    }
    let signed: Vec<&str> = headers.iter().map(|(name, _)| *name).collect();
    let signed = signed.join(";");
    let canonical =
        format!("{method}\n{path}\n{query}\n{canonical_headers}\n{signed}\n{payload_hash}");
    let scope = format!("{}/{REGION}/{service}/aws4_request", stamp.date);
    let to_sign = format!(
        "AWS4-HMAC-SHA256\n{}\n{scope}\n{}",
        stamp.amz_date,
        hex(&Sha256::digest(canonical.as_bytes()))
    );
    let mut key = "AWS4".to_string().into_bytes();
    key.extend_from_slice(secret);
    let key = hmac(&key, stamp.date.as_bytes());
    let key = hmac(&key, REGION.as_bytes());
    let key = hmac(&key, service.as_bytes());
    let key = hmac(&key, b"aws4_request");
    let signature = hex(&hmac(&key, to_sign.as_bytes()));
    format!(
        "AWS4-HMAC-SHA256 Credential={key_id}/{scope}, SignedHeaders={signed}, Signature={signature}"
    )
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use crate::FakeHttp;

    const VALUE: &str = "LPsIwTo7o8BoG0-vjCyGQGBWSVIPxI-i_X336eUOQZo";
    const CREDS: &str = "AKIDEXAMPLE0000000:wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY";
    /// 2015-08-30T12:36:00Z, the moment of the AWS signature test suite.
    const NOW: u64 = 1_440_938_160;

    fn clock() -> u64 {
        NOW
    }
    fn provider(http: &Arc<FakeHttp>) -> Route53 {
        Route53::with("{}", CREDS, http.clone(), clock).unwrap()
    }
    fn zone() -> ZoneName {
        ZoneName::parse("example.com").unwrap()
    }
    fn name() -> RecordName {
        RecordName::challenge("example.com").unwrap()
    }
    fn value() -> TxtValue {
        TxtValue::parse(VALUE).unwrap()
    }

    const ZONES: &str = "<ListHostedZonesResponse><HostedZones>\
<HostedZone><Id>/hostedzone/Z1PRIVATE</Id><Name>example.com.</Name><Config><PrivateZone>true</PrivateZone></Config></HostedZone>\
<HostedZone><Id>/hostedzone/Z2PUBLIC</Id><Name>example.com.</Name><Config><PrivateZone>false</PrivateZone></Config></HostedZone>\
<HostedZone><Id>/hostedzone/Z3OTHER</Id><Name>example.org.</Name><Config><PrivateZone>false</PrivateZone></Config></HostedZone>\
</HostedZones></ListHostedZonesResponse>";

    fn rrsets(values: &[&str]) -> String {
        let records = values.iter().fold(String::new(), |mut records, v| {
            let _ = write!(
                records,
                "<ResourceRecord><Value>{v}</Value></ResourceRecord>"
            );
            records
        });
        format!(
            "<ListResourceRecordSetsResponse><ResourceRecordSets><ResourceRecordSet>\
<Name>_acme-challenge.example.com.</Name><Type>TXT</Type><TTL>60</TTL>\
<ResourceRecords>{records}</ResourceRecords></ResourceRecordSet></ResourceRecordSets></ListResourceRecordSetsResponse>"
        )
    }

    #[test]
    fn the_signature_matches_the_aws_test_suite() {
        // "get-vanilla" of the SigV4 test suite, with its example credentials.
        let stamp = Stamp::at(NOW);
        assert_eq!(stamp.amz_date, "20150830T123600Z");
        let empty = hex(&Sha256::digest(b""));
        let text = authorization(
            "AKIDEXAMPLE",
            b"wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY",
            &stamp,
            "GET",
            "/",
            "",
            &[
                ("host", "example.amazonaws.com"),
                ("x-amz-date", &stamp.amz_date),
            ],
            &empty,
            "service",
        );
        assert_eq!(
            text,
            "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/us-east-1/service/aws4_request, \
SignedHeaders=host;x-amz-date, \
Signature=5fa00fa31553b73ebf1942676e86291e8372ff2a2260956d9b8aae1d763fbf31"
        );
    }

    #[test]
    fn the_key_derivation_matches_the_aws_documentation() {
        // From "Examples of how to derive a signing key" (IAM documentation).
        let key = hmac(b"AWS4wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY", b"20150830");
        let key = hmac(&key, b"us-east-1");
        let key = hmac(&key, b"iam");
        let key = hmac(&key, b"aws4_request");
        assert_eq!(
            hex(&key),
            "c4afb1cc5771d871763a393e44b703571b55cc28424d1a5e86da6ed3c154a4b9"
        );
    }

    #[test]
    fn dates_are_written_in_utc() {
        for (seconds, amz, date) in [
            (0, "19700101T000000Z", "19700101"),
            (951_782_400, "20000229T000000Z", "20000229"),
            (1_709_164_799, "20240228T235959Z", "20240228"),
        ] {
            let stamp = Stamp::at(seconds);
            assert_eq!((stamp.amz_date.as_str(), stamp.date.as_str()), (amz, date));
        }
    }

    #[tokio::test]
    async fn zones_are_the_public_hosted_zones() {
        let http = Arc::new(FakeHttp::new().reply(200, ZONES));
        let zones = provider(&http).zones().await.unwrap();
        let names: Vec<_> = zones.iter().map(ZoneName::as_str).collect();
        assert_eq!(names, ["example.com", "example.org"]);
        let request = &http.requests()[0];
        assert_eq!(request.host, "route53.amazonaws.com");
        assert_eq!(request.target, "/2013-04-01/hostedzone");
        let header = |name: &str| {
            request
                .headers
                .iter()
                .find(|(n, _)| n == name)
                .map(|(_, v)| v.clone())
                .unwrap()
        };
        assert_eq!(header("x-amz-date"), "20150830T123600Z");
        assert!(
            header("Authorization")
                .contains("Credential=AKIDEXAMPLE0000000/20150830/us-east-1/route53/aws4_request")
        );
        assert!(!header("Authorization").contains("wJalrXUtn"));
    }

    #[tokio::test]
    async fn present_creates_the_set_in_the_public_zone() {
        let http = Arc::new(
            FakeHttp::new()
                .reply(200, ZONES)
                .reply(200, "<ListResourceRecordSetsResponse><ResourceRecordSets/></ListResourceRecordSetsResponse>")
                .reply(200, "<ChangeResourceRecordSetsResponse/>"),
        );
        let handle = provider(&http)
            .present(&zone(), &name(), &value())
            .await
            .unwrap();
        assert_eq!(
            handle.as_str(),
            format!("example.com|_acme-challenge.example.com|{VALUE}")
        );
        let requests = http.requests();
        assert_eq!(
            requests[1].target,
            "/2013-04-01/hostedzone/Z2PUBLIC/rrset?maxitems=1&name=_acme-challenge.example.com.&type=TXT"
        );
        assert_eq!(requests[2].method, Method::Post);
        assert_eq!(requests[2].target, "/2013-04-01/hostedzone/Z2PUBLIC/rrset");
        let xml = String::from_utf8(requests[2].body.clone()).unwrap();
        assert!(xml.contains("<Action>CREATE</Action>"));
        assert!(xml.contains("<Name>_acme-challenge.example.com.</Name>"));
        assert!(xml.contains(&format!("<Value>\"{VALUE}\"</Value>")));
        assert!(xml.contains("<TTL>60</TTL>"));
    }

    #[tokio::test]
    async fn present_keeps_the_values_already_in_the_set() {
        let existing = rrsets(&["&quot;other&quot;"]);
        let http = Arc::new(
            FakeHttp::new()
                .reply(200, ZONES)
                .reply(200, &existing)
                .reply(200, "<x/>"),
        );
        provider(&http)
            .present(&zone(), &name(), &value())
            .await
            .unwrap();
        let xml = String::from_utf8(http.requests()[2].body.clone()).unwrap();
        assert!(xml.contains("<Action>UPSERT</Action>"));
        assert!(xml.contains("<Value>\"other\"</Value>"));
        assert!(xml.contains(VALUE));
    }

    #[tokio::test]
    async fn present_does_not_write_a_value_twice() {
        let existing = rrsets(&[&format!("&quot;{VALUE}&quot;")]);
        let http = Arc::new(FakeHttp::new().reply(200, ZONES).reply(200, &existing));
        provider(&http)
            .present(&zone(), &name(), &value())
            .await
            .unwrap();
        assert_eq!(http.requests().len(), 2);
    }

    #[tokio::test]
    async fn a_set_of_another_name_is_not_taken_for_ours() {
        let other =
            rrsets(&["&quot;x&quot;"]).replace("_acme-challenge.example.com.", "zzz.example.com.");
        let http = Arc::new(
            FakeHttp::new()
                .reply(200, ZONES)
                .reply(200, &other)
                .reply(200, "<x/>"),
        );
        provider(&http)
            .present(&zone(), &name(), &value())
            .await
            .unwrap();
        let xml = String::from_utf8(http.requests()[2].body.clone()).unwrap();
        assert!(xml.contains("<Action>CREATE</Action>"));
        assert!(!xml.contains("<Value>\"x\"</Value>"));
    }

    #[tokio::test]
    async fn cleanup_upserts_the_others_or_deletes_the_set() {
        let both = rrsets(&["&quot;other&quot;", &format!("&quot;{VALUE}&quot;")]);
        let only = rrsets(&[&format!("&quot;{VALUE}&quot;")]);
        let http = Arc::new(
            FakeHttp::new()
                .reply(200, ZONES)
                .reply(200, &both)
                .reply(200, "<x/>")
                .reply(200, ZONES)
                .reply(200, &only)
                .reply(200, "<x/>"),
        );
        let p = provider(&http);
        let handle =
            RecordHandle::new(&format!("example.com|_acme-challenge.example.com|{VALUE}")).unwrap();
        p.cleanup(&zone(), &handle).await.unwrap();
        p.cleanup(&zone(), &handle).await.unwrap();
        let requests = http.requests();
        let first = String::from_utf8(requests[2].body.clone()).unwrap();
        assert!(first.contains("<Action>UPSERT</Action>"));
        assert!(!first.contains(VALUE));
        let second = String::from_utf8(requests[5].body.clone()).unwrap();
        assert!(second.contains("<Action>DELETE</Action>"));
        assert!(second.contains(VALUE));
    }

    #[tokio::test]
    async fn cleanup_of_a_value_that_is_gone_writes_nothing() {
        let http = Arc::new(
            FakeHttp::new()
                .reply(200, ZONES)
                .reply(200, "<ListResourceRecordSetsResponse/>"),
        );
        let handle =
            RecordHandle::new(&format!("example.com|_acme-challenge.example.com|{VALUE}")).unwrap();
        provider(&http).cleanup(&zone(), &handle).await.unwrap();
        assert!(http.requests().iter().all(|r| r.method == Method::Get));
    }

    #[tokio::test]
    async fn a_malformed_handle_is_refused() {
        let http = Arc::new(FakeHttp::new());
        for text in ["nothing", "a|b", "example.com|bad name|v"] {
            let handle = RecordHandle::new(text).unwrap();
            assert_eq!(
                provider(&http).cleanup(&zone(), &handle).await,
                Err(DnsError::Rejected),
                "{text}"
            );
        }
        assert!(http.requests().is_empty(), "{:?}", http.requests());
    }

    #[tokio::test]
    async fn a_zone_that_is_not_hosted_is_not_found() {
        let http = Arc::new(FakeHttp::new().reply(200, "<ListHostedZonesResponse/>"));
        let outcome = provider(&http).present(&zone(), &name(), &value()).await;
        assert_eq!(outcome.unwrap_err(), DnsError::ZoneNotFound);
    }

    #[tokio::test]
    async fn errors_keep_their_meaning() {
        for (status, body, expected) in [
            (
                403,
                "<ErrorResponse><Error><Code>SignatureDoesNotMatch</Code></Error></ErrorResponse>",
                DnsError::Auth,
            ),
            (
                400,
                "<Error><Code>Throttling</Code></Error>",
                DnsError::RateLimited,
            ),
            (
                400,
                "<Error><Code>InvalidChangeBatch</Code></Error>",
                DnsError::Rejected,
            ),
            (
                404,
                "<Error><Code>NoSuchHostedZone</Code></Error>",
                DnsError::ZoneNotFound,
            ),
            (500, "", DnsError::Unavailable),
        ] {
            let http = Arc::new(FakeHttp::new().reply(status, body));
            let outcome = provider(&http).zones().await;
            assert_eq!(outcome.unwrap_err(), expected, "{status} {body}");
        }
    }

    #[tokio::test]
    async fn a_429_is_rate_limiting_whatever_the_body_says() {
        let http = Arc::new(FakeHttp::new().reply(429, ""));
        let outcome = provider(&http).zones().await;
        assert_eq!(outcome.unwrap_err(), DnsError::RateLimited);
    }

    #[test]
    fn a_bad_setup_is_refused_without_echoing_the_secret() {
        let http: Arc<dyn Http> = Arc::new(FakeHttp::new());
        assert!(Route53::new(r#"{"a":1}"#, CREDS, http.clone()).is_err());
        for creds in [
            "",
            "nocolon",
            "short:wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY",
            "AKIDEXAMPLE0000000:short",
            "AKID EXAMPLE00000000:wJalrXUtnFEMI/K7MDENG",
        ] {
            let error = Route53::new("{}", creds, http.clone()).unwrap_err();
            assert!(!error.to_string().contains("wJalrXUtn"));
        }
    }

    #[test]
    fn debug_hides_the_secret() {
        let http = Arc::new(FakeHttp::new());
        let text = format!("{:?}", provider(&http));
        assert!(text.contains("AKIDEXAMPLE0000000"));
        assert!(!text.contains("wJalrXUtn"));
    }

    #[test]
    fn xml_text_is_read_and_written_safely() {
        assert_eq!(unescape("&quot;a&amp;b&lt;&gt;&quot;"), "\"a&b<>\"");
        assert_eq!(escape("a&b<c>"), "a&amp;b&lt;c&gt;");
        assert_eq!(tag("<A><B>x</B></A>", "B"), Some("x"));
        assert_eq!(tag("<A>", "B"), None);
        assert_eq!(tags("<V>1</V><V>2</V>", "V"), ["1", "2"]);
        assert!(
            segments("<V>unclosed", "V").is_empty(),
            "{:?}",
            segments("<V>unclosed", "V")
        );
    }

    #[test]
    fn the_real_clock_is_past_2020() {
        assert!(unix_seconds() > 1_577_836_800);
    }

    #[test]
    fn debug_output_names_the_key_id_but_not_the_secret() {
        let http = Arc::new(FakeHttp::new());
        let shown = format!("{:?}", provider(&http));
        assert!(shown.contains("Route53"));
        assert!(!shown.contains("secret"));
    }

    #[tokio::test]
    async fn a_call_that_fails_at_any_step_fails_present_and_cleanup() {
        let none = "<ListResourceRecordSetsResponse><ResourceRecordSets/></ListResourceRecordSetsResponse>";
        let both = rrsets(&["&quot;other&quot;", &format!("&quot;{VALUE}&quot;")]);
        let handle =
            RecordHandle::new(&format!("example.com|_acme-challenge.example.com|{VALUE}")).unwrap();
        let steps = [ZONES, none, "<x/>"];
        for ok in 0..steps.len() {
            let mut http = FakeHttp::new();
            for step in &steps[..ok] {
                http = http.reply(200, step);
            }
            let http = Arc::new(http.fail(crate::HttpError::Timeout));
            assert!(
                provider(&http)
                    .present(&zone(), &name(), &value())
                    .await
                    .is_err(),
                "present after {ok}"
            );
        }
        let steps = [ZONES, &both, "<x/>"];
        for ok in 0..steps.len() {
            let mut http = FakeHttp::new();
            for step in &steps[..ok] {
                http = http.reply(200, step);
            }
            let http = Arc::new(http.fail(crate::HttpError::Timeout));
            assert!(
                provider(&http).cleanup(&zone(), &handle).await.is_err(),
                "cleanup after {ok}"
            );
        }
    }

    #[test]
    fn a_hosted_zone_with_an_empty_or_odd_id_is_not_listed() {
        let zone =
            |id: &str| format!("<HostedZone><Id>{id}</Id><Name>example.com.</Name></HostedZone>");
        let text = format!(
            "<HostedZones>{}{}{}</HostedZones>",
            zone("/hostedzone/"),
            zone("/hostedzone/Z-1"),
            zone("/hostedzone/Z9"),
        );
        let found = hosted_zones(&text);
        let ids: Vec<&str> = found.iter().map(|(_, id)| id.as_str()).collect();
        assert_eq!(ids, ["Z9"]);
    }
}
