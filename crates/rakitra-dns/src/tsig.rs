//! TSIG (RFC 8945): the signature on a dynamic update and on the answer.

use hmac::{Hmac, KeyInit, Mac};
use sha2::{Sha256, Sha384, Sha512};

/// The TSIG record type.
pub(crate) const TYPE_TSIG: u16 = 250;

/// The class of a TSIG record.
pub(crate) const CLASS_ANY: u16 = 255;

/// How many seconds the signing time may differ from the receiver's clock.
pub(crate) const FUDGE: u16 = 300;

/// A MAC algorithm. HMAC-MD5 and HMAC-SHA1 are not offered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Algorithm {
    Sha256,
    Sha384,
    Sha512,
}

impl Algorithm {
    /// The algorithm of a config value such as `hmac-sha256`.
    pub(crate) fn parse(text: &str) -> Option<Self> {
        match text.trim_end_matches('.').to_ascii_lowercase().as_str() {
            "hmac-sha256" => Some(Self::Sha256),
            "hmac-sha384" => Some(Self::Sha384),
            "hmac-sha512" => Some(Self::Sha512),
            _ => None,
        }
    }

    /// Its name in a message.
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Sha256 => "hmac-sha256",
            Self::Sha384 => "hmac-sha384",
            Self::Sha512 => "hmac-sha512",
        }
    }

    /// The MAC of `parts`, in order, under `key`.
    pub(crate) fn mac(self, key: &[u8], parts: &[&[u8]]) -> Option<Vec<u8>> {
        fn run<M: Mac + KeyInit>(key: &[u8], parts: &[&[u8]]) -> Option<Vec<u8>> {
            let mut mac = <M as KeyInit>::new_from_slice(key).ok()?;
            for part in parts {
                mac.update(part);
            }
            Some(mac.finalize().into_bytes().to_vec())
        }
        match self {
            Self::Sha256 => run::<Hmac<Sha256>>(key, parts),
            Self::Sha384 => run::<Hmac<Sha384>>(key, parts),
            Self::Sha512 => run::<Hmac<Sha512>>(key, parts),
        }
    }

    /// Whether `expected` is the MAC of `parts`, compared in constant time.
    pub(crate) fn verify(self, key: &[u8], parts: &[&[u8]], expected: &[u8]) -> bool {
        fn run<M: Mac + KeyInit>(key: &[u8], parts: &[&[u8]], expected: &[u8]) -> bool {
            let Ok(mut mac) = <M as KeyInit>::new_from_slice(key) else {
                return false;
            };
            for part in parts {
                mac.update(part);
            }
            mac.verify_slice(expected).is_ok()
        }
        match self {
            Self::Sha256 => run::<Hmac<Sha256>>(key, parts, expected),
            Self::Sha384 => run::<Hmac<Sha384>>(key, parts, expected),
            Self::Sha512 => run::<Hmac<Sha512>>(key, parts, expected),
        }
    }
}

/// A name in wire form without compression, lower case.
pub(crate) fn name_wire(name: &str, out: &mut Vec<u8>) {
    for label in name.trim_end_matches('.').split('.') {
        // Labels of the names accepted here are 1 to 63 bytes.
        out.push(u8::try_from(label.len()).unwrap_or(0));
        out.extend_from_slice(label.to_ascii_lowercase().as_bytes());
    }
    out.push(0);
}

/// The 48-bit time of a TSIG record.
pub(crate) fn time_wire(seconds: u64) -> [u8; 6] {
    let bytes = seconds.to_be_bytes();
    [bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7]]
}

/// The TSIG variables that the MAC covers after the message (RFC 8945
/// section 4.3.3), for an error of 0 and no other data.
pub(crate) fn variables(key_name: &str, algorithm: Algorithm, time: u64, fudge: u16) -> Vec<u8> {
    let mut out = Vec::with_capacity(64);
    name_wire(key_name, &mut out);
    out.extend_from_slice(&CLASS_ANY.to_be_bytes());
    out.extend_from_slice(&0_u32.to_be_bytes());
    name_wire(algorithm.name(), &mut out);
    out.extend_from_slice(&time_wire(time));
    out.extend_from_slice(&fudge.to_be_bytes());
    out.extend_from_slice(&0_u16.to_be_bytes());
    out.extend_from_slice(&0_u16.to_be_bytes());
    out
}

/// The TSIG record that signs `message` (a message with its ARCOUNT as it
/// goes into the MAC), and the MAC itself, kept to check the answer.
pub(crate) fn sign(
    key_name: &str,
    algorithm: Algorithm,
    secret: &[u8],
    message: &[u8],
    time: u64,
) -> Option<(Vec<u8>, Vec<u8>)> {
    let vars = variables(key_name, algorithm, time, FUDGE);
    let mac = algorithm.mac(secret, &[message, &vars])?;
    let id = message.get(..2)?;
    let mut record = Vec::with_capacity(96);
    name_wire(key_name, &mut record);
    record.extend_from_slice(&TYPE_TSIG.to_be_bytes());
    record.extend_from_slice(&CLASS_ANY.to_be_bytes());
    record.extend_from_slice(&0_u32.to_be_bytes());
    let mut rdata = Vec::with_capacity(80);
    name_wire(algorithm.name(), &mut rdata);
    rdata.extend_from_slice(&time_wire(time));
    rdata.extend_from_slice(&FUDGE.to_be_bytes());
    rdata.extend_from_slice(&u16::try_from(mac.len()).ok()?.to_be_bytes());
    rdata.extend_from_slice(&mac);
    rdata.extend_from_slice(id);
    rdata.extend_from_slice(&0_u16.to_be_bytes());
    rdata.extend_from_slice(&0_u16.to_be_bytes());
    record.extend_from_slice(&u16::try_from(rdata.len()).ok()?.to_be_bytes());
    record.extend_from_slice(&rdata);
    Some((record, mac))
}

/// What the TSIG record at the end of an answer says.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Signed<'a> {
    /// The answer without its TSIG record, ARCOUNT lowered by one.
    pub(crate) body: Vec<u8>,
    pub(crate) mac: &'a [u8],
    pub(crate) time: u64,
    pub(crate) fudge: u16,
    pub(crate) error: u16,
    pub(crate) algorithm: String,
    pub(crate) key_name: String,
}

/// A cursor over a message.
struct Cursor<'a> {
    msg: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.pos.saturating_add(n);
        let bytes = self.msg.get(self.pos..end)?;
        self.pos = end;
        Some(bytes)
    }

    fn u16(&mut self) -> Option<u16> {
        Some(u16::from_be_bytes(self.take(2)?.try_into().ok()?))
    }

    /// A name as text, following compression pointers. The cursor ends
    /// after the name as written here.
    fn name(&mut self) -> Option<String> {
        let mut out = String::new();
        let mut at = self.pos;
        let mut resume = None;
        // A pointer loop ends here.
        for _ in 0..128 {
            let first = *self.msg.get(at)?;
            let len = usize::from(first);
            at = at.saturating_add(1);
            match len & 0xC0 {
                0 => {
                    if len == 0 {
                        self.pos = resume.unwrap_or(at);
                        return Some(out);
                    }
                    let end = at.saturating_add(len);
                    let label = self.msg.get(at..end)?;
                    at = end;
                    if !out.is_empty() {
                        out.push('.');
                    }
                    out.push_str(std::str::from_utf8(label).ok()?);
                }
                0xC0 => {
                    let low = *self.msg.get(at)?;
                    if resume.is_none() {
                        resume = Some(at.saturating_add(1));
                    }
                    at = usize::from(u16::from_be_bytes([first & 0x3F, low]));
                }
                _ => return None,
            }
        }
        None
    }
}

/// The TSIG record that ends `message`, if the last record of the
/// additional section is one.
pub(crate) fn split(message: &[u8]) -> Option<Signed<'_>> {
    let mut at = Cursor {
        msg: message,
        pos: 0,
    };
    at.take(4)?;
    let questions = at.u16()?;
    let answers = at.u16()?;
    let authority = at.u16()?;
    let additional = at.u16()?;
    if additional == 0 {
        return None;
    }
    for _ in 0..questions {
        at.name()?;
        at.take(4)?;
    }
    let mut last = at.pos;
    let records = u32::from(answers)
        .saturating_add(u32::from(authority))
        .saturating_add(u32::from(additional));
    for _ in 0..records {
        last = at.pos;
        at.name()?;
        at.take(8)?;
        let len = usize::from(at.u16()?);
        at.take(len)?;
    }
    if at.pos != message.len() {
        return None;
    }
    let mut record = Cursor {
        msg: message,
        pos: last,
    };
    let key_name = record.name()?.to_ascii_lowercase();
    if record.u16()? != TYPE_TSIG || record.u16()? != CLASS_ANY {
        return None;
    }
    record.take(4)?;
    record.u16()?;
    let algorithm = record.name()?.to_ascii_lowercase();
    let mut time_bytes = [0_u8; 8];
    time_bytes.get_mut(2..)?.copy_from_slice(record.take(6)?);
    let time = u64::from_be_bytes(time_bytes);
    let fudge = record.u16()?;
    let size = usize::from(record.u16()?);
    let mac = record.take(size)?;
    record.take(2)?;
    let error = record.u16()?;
    let other = usize::from(record.u16()?);
    record.take(other)?;
    if record.pos != message.len() {
        return None;
    }
    let mut body = message.get(..last)?.to_vec();
    let count = additional.checked_sub(1)?;
    body.get_mut(10..12)?.copy_from_slice(&count.to_be_bytes());
    Some(Signed {
        body,
        mac,
        time,
        fudge,
        error,
        algorithm,
        key_name,
    })
}

/// Whether `answer` is signed by `secret` as the answer to the request
/// whose MAC was `request_mac`, with a time within the fudge of `now`.
pub(crate) fn verify_answer(
    answer: &[u8],
    key_name: &str,
    algorithm: Algorithm,
    secret: &[u8],
    request_mac: &[u8],
    request_id: u16,
    now: u64,
) -> bool {
    let Some(signed) = split(answer) else {
        return false;
    };
    if signed.key_name != key_name.trim_end_matches('.').to_ascii_lowercase()
        || signed.algorithm != algorithm.name()
        || signed.error != 0
    {
        return false;
    }
    if now.abs_diff(signed.time) > u64::from(signed.fudge.min(FUDGE)) {
        return false;
    }
    // The answer is digested with the id of the request it answers.
    let mut body = signed.body.clone();
    if let Some(id) = body.get_mut(..2) {
        id.copy_from_slice(&request_id.to_be_bytes());
    }
    let Ok(len) = u16::try_from(request_mac.len()) else {
        return false;
    };
    let vars = variables(key_name, algorithm, signed.time, signed.fudge);
    algorithm.verify(
        secret,
        &[&len.to_be_bytes(), request_mac, &body, &vars],
        signed.mac,
    )
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    const KEY: &[u8] = &[7; 32];

    fn message() -> Vec<u8> {
        let mut out = vec![0x12, 0x34, 0x28, 0, 0, 1, 0, 0, 0, 0, 0, 0];
        name_wire("example.com", &mut out);
        out.extend_from_slice(&[0, 6, 0, 1]);
        out
    }

    fn signed() -> (Vec<u8>, Vec<u8>) {
        let body = message();
        let (record, mac) = sign("k.example", Algorithm::Sha256, KEY, &body, 1000).unwrap();
        let mut wire = body;
        wire[10..12].copy_from_slice(&1_u16.to_be_bytes());
        wire.extend_from_slice(&record);
        (wire, mac)
    }

    #[test]
    fn a_signed_message_is_split_into_its_body_and_its_tsig() {
        let (wire, mac) = signed();

        let parts = split(&wire).unwrap();

        assert_eq!(parts.mac, mac.as_slice());
        assert_eq!(parts.key_name, "k.example");
        assert_eq!(parts.algorithm, "hmac-sha256");
        assert_eq!(parts.time, 1000);
        assert_eq!(parts.fudge, FUDGE);
        assert_eq!(parts.error, 0);
        assert_eq!(parts.body, message());
    }

    #[test]
    fn a_message_cut_anywhere_is_never_split() {
        let (wire, _) = signed();

        for length in 0..wire.len() {
            assert!(split(&wire[..length]).is_none(), "{length}");
        }
        let mut extra = wire.clone();
        extra.push(0);
        assert!(split(&extra).is_none(), "bytes after the TSIG");
    }

    #[test]
    fn a_message_without_tsig_is_not_split() {
        assert!(split(&message()).is_none());
    }

    #[test]
    fn a_last_record_that_is_not_tsig_is_not_split() {
        let (mut wire, _) = signed();
        // The TSIG type follows the key name (11 bytes) after the body.
        let kind = message().len() + 11;
        assert_eq!(&wire[kind..kind + 2], &[0, 250]);
        wire[kind + 1] = 249;
        assert!(split(&wire).is_none());
    }

    #[test]
    fn a_name_that_points_back_to_itself_ends() {
        let mut wire = vec![0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0];
        wire.extend_from_slice(&[0xC0, 12, 0, 1, 0, 1]);

        assert!(split(&wire).is_none());
    }

    #[test]
    fn only_the_hmac_sha2_family_parses() {
        assert_eq!(Algorithm::parse("hmac-sha256"), Some(Algorithm::Sha256));
        assert_eq!(Algorithm::parse("HMAC-SHA384."), Some(Algorithm::Sha384));
        assert_eq!(Algorithm::parse("hmac-sha512"), Some(Algorithm::Sha512));
        for text in ["hmac-md5", "hmac-sha1", "hmac-sha224", "", "sha256"] {
            assert_eq!(Algorithm::parse(text), None, "{text}");
        }
    }

    #[test]
    fn the_macs_differ_by_algorithm_and_have_their_lengths() {
        let parts: &[&[u8]] = &[b"message"];
        let lengths: Vec<usize> = [Algorithm::Sha256, Algorithm::Sha384, Algorithm::Sha512]
            .iter()
            .map(|algorithm| algorithm.mac(KEY, parts).unwrap().len())
            .collect();

        assert_eq!(lengths, [32, 48, 64]);
        for algorithm in [Algorithm::Sha256, Algorithm::Sha384, Algorithm::Sha512] {
            let mac = algorithm.mac(KEY, parts).unwrap();
            assert!(algorithm.verify(KEY, parts, &mac));
            assert!(!algorithm.verify(KEY, &[b"messagf"], &mac));
            assert!(!algorithm.verify(&[8; 32], parts, &mac));
            assert!(!algorithm.verify(KEY, parts, &mac[1..]));
        }
    }

    #[test]
    fn the_time_is_the_low_48_bits() {
        assert_eq!(time_wire(0x0102_0304_0506), [1, 2, 3, 4, 5, 6]);
        assert_eq!(time_wire(0xFFFF_0102_0304_0506), [1, 2, 3, 4, 5, 6]);
    }

    /// An answer to the request whose MAC is `request_mac`, signed with
    /// `mac_of` over what the answer's MAC covers, and carrying `error`.
    fn answer(request_mac: &[u8], algorithm: Algorithm, time: u64, error: u16) -> Vec<u8> {
        answer_as(
            request_mac,
            algorithm,
            time,
            error,
            "k.example",
            algorithm.name(),
        )
    }

    /// An answer whose MAC is right for key `k.example` and `algorithm`,
    /// but that names `wire_key` and `wire_algorithm` in its TSIG record.
    fn answer_as(
        request_mac: &[u8],
        algorithm: Algorithm,
        time: u64,
        error: u16,
        wire_key: &str,
        wire_algorithm: &str,
    ) -> Vec<u8> {
        let body = message();
        let vars = variables("k.example", algorithm, time, FUDGE);
        let len = u16::try_from(request_mac.len()).unwrap().to_be_bytes();
        let mac = algorithm
            .mac(KEY, &[&len, request_mac, &body, &vars])
            .unwrap();
        let mut record = Vec::new();
        name_wire(wire_key, &mut record);
        record.extend_from_slice(&TYPE_TSIG.to_be_bytes());
        record.extend_from_slice(&CLASS_ANY.to_be_bytes());
        record.extend_from_slice(&0_u32.to_be_bytes());
        let mut rdata = Vec::new();
        name_wire(wire_algorithm, &mut rdata);
        rdata.extend_from_slice(&time_wire(time));
        rdata.extend_from_slice(&FUDGE.to_be_bytes());
        rdata.extend_from_slice(&u16::try_from(mac.len()).unwrap().to_be_bytes());
        rdata.extend_from_slice(&mac);
        rdata.extend_from_slice(&body[..2]);
        rdata.extend_from_slice(&error.to_be_bytes());
        rdata.extend_from_slice(&0_u16.to_be_bytes());
        record.extend_from_slice(&u16::try_from(rdata.len()).unwrap().to_be_bytes());
        record.extend_from_slice(&rdata);
        let mut wire = body;
        wire[10..12].copy_from_slice(&1_u16.to_be_bytes());
        wire.extend_from_slice(&record);
        wire
    }

    #[test]
    fn an_answer_is_accepted_only_when_every_part_of_its_tsig_is_right() {
        let request_mac = [9_u8; 32];
        let good = answer(&request_mac, Algorithm::Sha256, 1000, 0);
        let check = |wire: &[u8], key: &str, algorithm, mac: &[u8], id, now| {
            verify_answer(wire, key, algorithm, KEY, mac, id, now)
        };

        assert!(check(
            &good,
            "k.example",
            Algorithm::Sha256,
            &request_mac,
            0x1234,
            1000
        ));
        assert!(check(
            &good,
            "K.Example.",
            Algorithm::Sha256,
            &request_mac,
            0x1234,
            1000 + 300
        ));
        assert!(!check(
            &good,
            "other.example",
            Algorithm::Sha256,
            &request_mac,
            0x1234,
            1000
        ));
        assert!(!check(
            &good,
            "k.example",
            Algorithm::Sha384,
            &request_mac,
            0x1234,
            1000
        ));
        assert!(!check(
            &good,
            "k.example",
            Algorithm::Sha256,
            &[8; 32],
            0x1234,
            1000
        ));
        assert!(!check(
            &good,
            "k.example",
            Algorithm::Sha256,
            &request_mac,
            0x1234,
            1000 + 301
        ));
        assert!(!check(
            &good,
            "k.example",
            Algorithm::Sha256,
            &request_mac,
            0x1234,
            0
        ));
        assert!(!check(
            &message(),
            "k.example",
            Algorithm::Sha256,
            &request_mac,
            0x1234,
            1000
        ));
        let refused = answer(&request_mac, Algorithm::Sha256, 1000, 17);
        assert!(!check(
            &refused,
            "k.example",
            Algorithm::Sha256,
            &request_mac,
            0x1234,
            1000
        ));
        let huge = vec![0_u8; usize::from(u16::MAX) + 1];
        assert!(!check(
            &good,
            "k.example",
            Algorithm::Sha256,
            &huge,
            0x1234,
            1000
        ));
    }

    #[test]
    fn a_tsig_that_names_another_key_or_algorithm_is_refused_even_with_a_right_mac() {
        let request_mac = [9_u8; 32];
        let other_key = answer_as(
            &request_mac,
            Algorithm::Sha256,
            1000,
            0,
            "m.example",
            "hmac-sha256",
        );
        let other_algorithm = answer_as(
            &request_mac,
            Algorithm::Sha256,
            1000,
            0,
            "k.example",
            "hmac-sha384",
        );
        let right = answer(&request_mac, Algorithm::Sha256, 1000, 0);
        for (wire, accepted) in [
            (&other_key, false),
            (&other_algorithm, false),
            (&right, true),
        ] {
            assert_eq!(
                verify_answer(
                    wire,
                    "k.example",
                    Algorithm::Sha256,
                    KEY,
                    &request_mac,
                    0x1234,
                    1000
                ),
                accepted
            );
        }
    }

    #[test]
    fn a_pointer_reaches_an_offset_past_255() {
        let mut msg = vec![0_u8; 260];
        msg.extend_from_slice(&[3, b'a', b'b', b'c', 0]);
        let at = msg.len();
        msg.extend_from_slice(&[0xC1, 0x04]);
        let mut cursor = Cursor { msg: &msg, pos: at };

        assert_eq!(cursor.name().as_deref(), Some("abc"));
        assert_eq!(cursor.pos, at + 2);
    }

    #[test]
    fn a_tsig_of_another_class_or_with_bytes_after_its_fields_is_not_split() {
        let (wire, _) = signed();
        let class = message().len() + 13;
        assert_eq!(&wire[class..class + 2], &[0, 255]);
        let mut other_class = wire.clone();
        other_class[class + 1] = 1;
        assert!(split(&other_class).is_none());

        let mut longer = wire;
        let length = message().len() + 19;
        let old = u16::from_be_bytes([longer[length], longer[length + 1]]);
        longer[length..length + 2].copy_from_slice(&(old + 1).to_be_bytes());
        longer.push(0);
        assert!(split(&longer).is_none());
    }

    #[test]
    fn a_name_may_point_to_a_name_that_is_itself_a_pointer() {
        let msg = [3, b'a', b'b', b'c', 0, 0xC0, 0, 0xC0, 5];
        let mut cursor = Cursor { msg: &msg, pos: 7 };

        assert_eq!(cursor.name().as_deref(), Some("abc"));
        assert_eq!(cursor.pos, 9);
    }

    #[test]
    fn a_tsig_whose_data_is_cut_short_is_never_split() {
        let (wire, _) = signed();
        // After the body: the key name (11 bytes), type, class, TTL, RDLENGTH.
        let rdlen_at = message().len() + 11 + 8;
        let data_at = rdlen_at + 2;

        for length in 0..wire.len() - data_at {
            let mut cut = wire[..data_at + length].to_vec();
            cut[rdlen_at..data_at].copy_from_slice(&u16::try_from(length).unwrap().to_be_bytes());
            assert!(split(&cut).is_none(), "{length}");
        }
        for (at, byte) in [(rdlen_at - 8, 1), (rdlen_at - 6, 1)] {
            let mut other = wire.clone();
            other[at] = byte;
            assert!(split(&other).is_none(), "type or class at {at}");
        }
    }
}
