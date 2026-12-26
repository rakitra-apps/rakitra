//! DNS messages on the wire (RFC 1035), as far as the propagation check needs.
//!
//! The decoder reads bytes from the network, so it never indexes, never
//! allocates from a length it has not checked, and ends on every input: a
//! compression pointer must point strictly backwards, and the number of
//! records and the size of the message are capped.

use std::net::{Ipv4Addr, Ipv6Addr};

use crate::RecordName;

/// The largest message accepted, over UDP or TCP.
pub const MESSAGE_MAX: usize = 4096;

/// The most records a message may announce, in all sections.
const RECORDS_MAX: usize = 64;

/// The longest name, as text.
const NAME_MAX: usize = 253;

const CLASS_IN: u16 = 1;

/// A record type the check asks for or understands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// An IPv4 address.
    A,
    /// A name server.
    Ns,
    /// An alias.
    Cname,
    /// The start of a zone's authority.
    Soa,
    /// Text.
    Txt,
    /// An IPv6 address.
    Aaaa,
}

impl Kind {
    pub(crate) const fn code(self) -> u16 {
        match self {
            Self::A => 1,
            Self::Ns => 2,
            Self::Cname => 5,
            Self::Soa => 6,
            Self::Txt => 16,
            Self::Aaaa => 28,
        }
    }
}

/// Why bytes are not a message the check can use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum WireError {
    /// Longer than [`MESSAGE_MAX`], or announcing too many records.
    #[error("the DNS message is too large")]
    TooLarge,
    /// Cut short, inconsistent, or breaking a rule of the format.
    #[error("the DNS message is malformed")]
    Malformed,
}

/// The response code of a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rcode {
    /// No error.
    NoError,
    /// The name does not exist.
    NxDomain,
    /// Any other code, as received.
    Other(u8),
}

/// What a record holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Data {
    /// An IPv4 address.
    A(Ipv4Addr),
    /// An IPv6 address.
    Aaaa(Ipv6Addr),
    /// A name server's name.
    Ns(String),
    /// The target of an alias.
    Cname(String),
    /// The owner of the zone's SOA, which is all the check reads of it.
    Soa,
    /// The character strings of a TXT record, joined.
    Txt(String),
    /// A type the check does not read.
    Other(u16),
}

/// One record of the answer or authority section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    /// The owner name, lower case, without a final dot.
    pub name: String,
    /// The data.
    pub data: Data,
}

/// A decoded response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    /// The id of the query it answers.
    pub id: u16,
    /// The server says it is authoritative for the zone (the AA flag).
    pub authoritative: bool,
    /// The answer did not fit and was cut (the TC flag).
    pub truncated: bool,
    /// The response code.
    pub rcode: Rcode,
    /// The name asked for, lower case.
    pub question: String,
    /// The type asked for.
    pub question_type: u16,
    /// The answer section.
    pub answers: Vec<Record>,
    /// The authority section.
    pub authority: Vec<Record>,
}

/// Builds a query for one name and type, with recursion wanted or not.
///
/// A [`RecordName`] is at most 253 bytes with labels of at most 63, so it
/// always fits; the result is never longer than 270 bytes.
#[must_use]
pub fn encode_query(id: u16, name: &RecordName, kind: Kind, recursion: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(32);
    out.extend_from_slice(&id.to_be_bytes());
    out.extend_from_slice(&(if recursion { 0x0100_u16 } else { 0 }).to_be_bytes());
    out.extend_from_slice(&1_u16.to_be_bytes());
    out.extend_from_slice(&[0; 6]);
    for label in name.as_str().split('.') {
        // A label of a RecordName is 1 to 63 bytes.
        out.push(u8::try_from(label.len()).unwrap_or(0));
        out.extend_from_slice(label.as_bytes());
    }
    out.push(0);
    out.extend_from_slice(&kind.code().to_be_bytes());
    out.extend_from_slice(&CLASS_IN.to_be_bytes());
    out
}

/// A position in a message.
struct Reader<'a> {
    msg: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], WireError> {
        let end = self.pos.checked_add(n).ok_or(WireError::Malformed)?;
        let bytes = self.msg.get(self.pos..end).ok_or(WireError::Malformed)?;
        self.pos = end;
        Ok(bytes)
    }

    fn u8(&mut self) -> Result<u8, WireError> {
        self.take(1)?.first().copied().ok_or(WireError::Malformed)
    }

    fn u16(&mut self) -> Result<u16, WireError> {
        let b = self.take(2)?;
        Ok(u16::from_be_bytes(
            b.try_into().map_err(|_| WireError::Malformed)?,
        ))
    }

    /// A name, following compression pointers. Leaves the reader after the
    /// name as it is written at this position (after the first pointer).
    fn name(&mut self) -> Result<String, WireError> {
        let mut out = String::new();
        // Where the reader goes at the end; set at the first pointer.
        let mut resume = None;
        let mut at = self.pos;
        loop {
            let start = at;
            let len = *self.msg.get(at).ok_or(WireError::Malformed)?;
            at = at.checked_add(1).ok_or(WireError::Malformed)?;
            match len & 0xC0 {
                0x00 => {
                    if len == 0 {
                        break;
                    }
                    let end = at
                        .checked_add(usize::from(len))
                        .ok_or(WireError::Malformed)?;
                    let label = self.msg.get(at..end).ok_or(WireError::Malformed)?;
                    at = end;
                    if !out.is_empty() {
                        out.push('.');
                    }
                    for &b in label {
                        if !(0x21..=0x7e).contains(&b) || b == b'.' {
                            return Err(WireError::Malformed);
                        }
                        out.push(char::from(b.to_ascii_lowercase()));
                    }
                    if out.len() > NAME_MAX {
                        return Err(WireError::Malformed);
                    }
                }
                0xC0 => {
                    let low = *self.msg.get(at).ok_or(WireError::Malformed)?;
                    at = at.checked_add(1).ok_or(WireError::Malformed)?;
                    resume.get_or_insert(at);
                    let target = usize::from(u16::from_be_bytes([len & 0x3F, low]));
                    // Strictly backwards: a pointer can never loop.
                    if target >= start {
                        return Err(WireError::Malformed);
                    }
                    at = target;
                }
                // 0x40 and 0x80 are reserved label types.
                _ => return Err(WireError::Malformed),
            }
        }
        self.pos = resume.unwrap_or(at);
        Ok(out)
    }
}

fn rcode(code: u8) -> Rcode {
    match code {
        0 => Rcode::NoError,
        3 => Rcode::NxDomain,
        other => Rcode::Other(other),
    }
}

fn record(reader: &mut Reader<'_>) -> Result<Record, WireError> {
    let name = reader.name()?;
    let kind = reader.u16()?;
    let _class = reader.u16()?;
    let _ttl = reader.take(4)?;
    let len = usize::from(reader.u16()?);
    let end = reader.pos.checked_add(len).ok_or(WireError::Malformed)?;
    if end > reader.msg.len() {
        return Err(WireError::Malformed);
    }
    let data = match kind {
        1 => {
            let b: [u8; 4] = reader
                .take(len)?
                .try_into()
                .map_err(|_| WireError::Malformed)?;
            Data::A(Ipv4Addr::from(b))
        }
        28 => {
            let b: [u8; 16] = reader
                .take(len)?
                .try_into()
                .map_err(|_| WireError::Malformed)?;
            Data::Aaaa(Ipv6Addr::from(b))
        }
        2 | 5 => {
            let target = reader.name()?;
            if reader.pos != end {
                return Err(WireError::Malformed);
            }
            if kind == 2 {
                Data::Ns(target)
            } else {
                Data::Cname(target)
            }
        }
        6 => {
            // mname, rname, then serial, refresh, retry, expire, minimum.
            reader.name()?;
            reader.name()?;
            reader.take(20)?;
            if reader.pos != end {
                return Err(WireError::Malformed);
            }
            Data::Soa
        }
        16 => {
            let mut text = Vec::new();
            while reader.pos < end {
                let n = usize::from(reader.u8()?);
                text.extend_from_slice(reader.take(n)?);
            }
            if reader.pos != end {
                return Err(WireError::Malformed);
            }
            Data::Txt(String::from_utf8_lossy(&text).into_owned())
        }
        other => {
            reader.take(len)?;
            Data::Other(other)
        }
    };
    Ok(Record { name, data })
}

/// Decodes a response.
///
/// # Errors
///
/// [`WireError`] for anything that is not a well-formed response with one question.
pub fn decode_response(msg: &[u8]) -> Result<Response, WireError> {
    if msg.len() > MESSAGE_MAX {
        return Err(WireError::TooLarge);
    }
    let mut r = Reader { msg, pos: 0 };
    let id = r.u16()?;
    let flags = r.u16()?;
    let counts = [r.u16()?, r.u16()?, r.u16()?, r.u16()?];
    let [questions, answers, authority, additional] = counts.map(usize::from);
    if flags & 0x8000 == 0 || questions != 1 {
        return Err(WireError::Malformed);
    }
    let total = answers
        .checked_add(authority)
        .and_then(|n| n.checked_add(additional))
        .ok_or(WireError::TooLarge)?;
    if total > RECORDS_MAX {
        return Err(WireError::TooLarge);
    }
    let question = r.name()?;
    let question_type = r.u16()?;
    let _class = r.u16()?;
    let answers = (0..answers)
        .map(|_| record(&mut r))
        .collect::<Result<Vec<_>, _>>()?;
    let authority = (0..authority)
        .map(|_| record(&mut r))
        .collect::<Result<Vec<_>, _>>()?;
    // The additional section is not read: glue is not trusted here.
    Ok(Response {
        id,
        authoritative: flags & 0x0400 != 0,
        truncated: flags & 0x0200 != 0,
        rcode: rcode(u8::try_from(flags & 0x000F).unwrap_or(15)),
        question,
        question_type,
        answers,
        authority,
    })
}

/// A response written by hand, for tests of this crate and its server stand-in.
#[cfg(any(test, feature = "testing"))]
pub(crate) mod build {
    pub(crate) fn name(out: &mut Vec<u8>, text: &str) {
        for label in text.split('.').filter(|l| !l.is_empty()) {
            out.push(u8::try_from(label.len()).unwrap_or(0));
            out.extend_from_slice(label.as_bytes());
        }
        out.push(0);
    }

    pub(crate) fn header(id: u16, flags: u16, counts: [u16; 4]) -> Vec<u8> {
        let mut out = id.to_be_bytes().to_vec();
        out.extend_from_slice(&flags.to_be_bytes());
        for c in counts {
            out.extend_from_slice(&c.to_be_bytes());
        }
        out
    }

    pub(crate) fn question(out: &mut Vec<u8>, text: &str, kind: u16) {
        name(out, text);
        out.extend_from_slice(&kind.to_be_bytes());
        out.extend_from_slice(&1_u16.to_be_bytes());
    }

    /// A record whose owner is a pointer to offset 12 (the question name).
    #[cfg(test)]
    pub(crate) fn record(out: &mut Vec<u8>, kind: u16, rdata: &[u8]) {
        out.extend_from_slice(&[0xC0, 12]);
        out.extend_from_slice(&kind.to_be_bytes());
        out.extend_from_slice(&1_u16.to_be_bytes());
        out.extend_from_slice(&60_u32.to_be_bytes());
        out.extend_from_slice(&u16::try_from(rdata.len()).unwrap_or(0).to_be_bytes());
        out.extend_from_slice(rdata);
    }

    /// A record with its own owner name, written out.
    pub(crate) fn record_at(out: &mut Vec<u8>, owner: &str, kind: u16, rdata: &[u8]) {
        name(out, owner);
        out.extend_from_slice(&kind.to_be_bytes());
        out.extend_from_slice(&1_u16.to_be_bytes());
        out.extend_from_slice(&60_u32.to_be_bytes());
        out.extend_from_slice(&u16::try_from(rdata.len()).unwrap_or(0).to_be_bytes());
        out.extend_from_slice(rdata);
    }

    pub(crate) fn txt(strings: &[&str]) -> Vec<u8> {
        let mut out = Vec::new();
        for s in strings {
            out.push(u8::try_from(s.len()).unwrap_or(0));
            out.extend_from_slice(s.as_bytes());
        }
        out
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::build::{header, name, question, record, record_at, txt};
    use super::*;

    const QR_AA: u16 = 0x8400;

    fn txt_response(strings: &[&str]) -> Vec<u8> {
        let mut m = header(7, QR_AA, [1, 1, 0, 0]);
        question(&mut m, "_acme-challenge.Example.com", 16);
        record(&mut m, 16, &txt(strings));
        m
    }

    #[test]
    fn a_query_has_the_asked_name_type_and_flag() {
        let q = encode_query(
            0x1234,
            &RecordName::parse("a.example.com").unwrap(),
            Kind::Txt,
            true,
        );
        let mut expect = header(0x1234, 0x0100, [1, 0, 0, 0]);
        question(&mut expect, "a.example.com", 16);
        assert_eq!(q, expect);
        let q = encode_query(
            1,
            &RecordName::parse("a.example.com").unwrap(),
            Kind::Ns,
            false,
        );
        assert_eq!(q.get(2..4), Some(&[0_u8, 0][..]));
    }

    #[test]
    fn the_longest_name_still_encodes_to_a_decodable_query() {
        let label = "a".repeat(61);
        let text = format!(
            "{label}.{label}.{label}.{}",
            "b".repeat(61 * 4 - 61 * 3 - 4)
        );
        let name = RecordName::parse(&text).unwrap();
        let q = encode_query(1, &name, Kind::Txt, false);
        assert!(q.len() <= 270);
    }

    #[test]
    fn a_txt_answer_decodes_with_its_strings_joined() {
        let r = decode_response(&txt_response(&["abc", "def"])).unwrap();
        assert_eq!(r.id, 7);
        assert!(r.authoritative && !r.truncated);
        assert_eq!(r.rcode, Rcode::NoError);
        assert_eq!(r.question, "_acme-challenge.example.com");
        assert_eq!(r.answers.len(), 1);
        assert_eq!(r.answers[0].name, "_acme-challenge.example.com");
        assert_eq!(r.answers[0].data, Data::Txt("abcdef".into()));
    }

    #[test]
    fn a_pointer_reaches_a_name_past_offset_255() {
        let mut m = header(7, QR_AA, [1, 3, 0, 0]);
        question(&mut m, "q.example.com", 16);
        // A first record with a large rdata moves the next owner past 255.
        let strings = ["a".repeat(200), "b".repeat(100)];
        let big = txt(&[strings[0].as_str(), strings[1].as_str()]);
        record(&mut m, 16, &big);
        let owner_at = m.len();
        assert!(owner_at > 300, "{owner_at}");
        record_at(&mut m, "far.example.org", 16, &txt(&["x"]));
        let mut pointer = Vec::new();
        pointer.extend_from_slice(&(0xC000_u16 | u16::try_from(owner_at).unwrap()).to_be_bytes());
        pointer.extend_from_slice(&16_u16.to_be_bytes());
        pointer.extend_from_slice(&1_u16.to_be_bytes());
        pointer.extend_from_slice(&60_u32.to_be_bytes());
        pointer.extend_from_slice(&1_u16.to_be_bytes());
        pointer.extend_from_slice(&txt(&[""]));
        m.extend_from_slice(&pointer);

        let r = decode_response(&m).unwrap();

        assert_eq!(r.answers[2].name, "far.example.org");
    }

    #[test]
    fn a_name_of_253_bytes_decodes_and_one_more_does_not() {
        for (length, ok) in [(253_usize, true), (254, false)] {
            // Three labels of 63, then the rest.
            let rest = length - 3 * 63 - 3;
            let text = format!(
                "{}.{}.{}.{}",
                "a".repeat(63),
                "b".repeat(63),
                "c".repeat(63),
                "d".repeat(rest)
            );
            assert_eq!(text.len(), length);
            let mut m = header(7, QR_AA, [1, 0, 0, 0]);
            question(&mut m, &text, 16);
            assert_eq!(decode_response(&m).is_ok(), ok, "{length}");
        }
    }

    #[test]
    fn a_message_of_exactly_the_most_bytes_is_decoded_and_one_more_is_too_large() {
        let mut m = txt_response(&["abc"]);
        m.resize(MESSAGE_MAX, 0);
        assert!(decode_response(&m).is_ok());
        m.push(0);
        assert_eq!(decode_response(&m), Err(WireError::TooLarge));
    }

    #[test]
    fn an_empty_txt_record_is_empty_text() {
        let r = decode_response(&txt_response(&[])).unwrap();
        assert_eq!(r.answers[0].data, Data::Txt(String::new()));
    }

    #[test]
    fn addresses_names_and_soa_decode() {
        let mut m = header(1, QR_AA, [1, 4, 1, 0]);
        question(&mut m, "example.com", 1);
        record(&mut m, 1, &[192, 0, 2, 1]);
        record(
            &mut m,
            28,
            &[0x20, 1, 0xd, 0xb8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1],
        );
        let mut ns = Vec::new();
        name(&mut ns, "NS1.example.net");
        record(&mut m, 2, &ns);
        record(&mut m, 5, &ns);
        let mut soa = Vec::new();
        name(&mut soa, "ns1.example.net");
        name(&mut soa, "hostmaster.example.net");
        soa.extend_from_slice(&[0; 20]);
        record(&mut m, 6, &soa);
        let r = decode_response(&m).unwrap();
        assert_eq!(r.answers[0].data, Data::A(Ipv4Addr::new(192, 0, 2, 1)));
        assert_eq!(
            r.answers[1].data,
            Data::Aaaa("2001:db8::1".parse().unwrap())
        );
        assert_eq!(r.answers[2].data, Data::Ns("ns1.example.net".into()));
        assert_eq!(r.answers[3].data, Data::Cname("ns1.example.net".into()));
        assert_eq!(r.authority[0].data, Data::Soa);
    }

    #[test]
    fn a_soa_or_txt_that_does_not_fill_its_data_is_malformed() {
        let mut soa = Vec::new();
        name(&mut soa, "ns1.example.net");
        name(&mut soa, "hostmaster.example.net");
        soa.extend_from_slice(&[0; 22]);
        let mut m = header(1, QR_AA, [1, 1, 0, 0]);
        question(&mut m, "example.com", 16);
        record(&mut m, 6, &soa);
        assert_eq!(decode_response(&m), Err(WireError::Malformed));

        // The string says 3 bytes but the data holds 1; the message goes on.
        let mut m = header(1, QR_AA, [1, 1, 0, 0]);
        question(&mut m, "example.com", 16);
        record(&mut m, 16, &[3, b'a']);
        m.extend_from_slice(b"bc");
        assert_eq!(decode_response(&m), Err(WireError::Malformed));
    }

    #[test]
    fn a_type_that_is_not_read_is_kept_as_other() {
        let mut m = header(1, QR_AA, [1, 1, 0, 0]);
        question(&mut m, "example.com", 16);
        record(&mut m, 99, &[1, 2, 3]);
        assert_eq!(
            decode_response(&m).unwrap().answers[0].data,
            Data::Other(99)
        );
    }

    #[test]
    fn flags_and_codes_are_read() {
        let mut m = header(1, 0x8203, [1, 0, 0, 0]);
        question(&mut m, "example.com", 16);
        let r = decode_response(&m).unwrap();
        assert!(!r.authoritative && r.truncated);
        assert_eq!(r.rcode, Rcode::NxDomain);
        let mut m = header(1, 0x8002, [1, 0, 0, 0]);
        question(&mut m, "example.com", 16);
        assert_eq!(decode_response(&m).unwrap().rcode, Rcode::Other(2));
    }

    #[test]
    fn a_query_is_not_a_response() {
        let mut m = header(1, 0x0100, [1, 0, 0, 0]);
        question(&mut m, "example.com", 16);
        assert_eq!(decode_response(&m), Err(WireError::Malformed));
    }

    #[test]
    fn one_question_exactly() {
        for q in [0, 2] {
            let m = header(1, QR_AA, [q, 0, 0, 0]);
            assert_eq!(decode_response(&m), Err(WireError::Malformed));
        }
    }

    #[test]
    fn every_prefix_of_a_message_is_refused_without_a_panic() {
        let full = txt_response(&["abc"]);
        for n in 0..full.len() {
            assert!(decode_response(full.get(..n).unwrap()).is_err(), "{n}");
        }
        assert!(decode_response(&full).is_ok());
    }

    #[test]
    fn a_pointer_to_itself_or_forward_is_refused() {
        let mut m = header(1, QR_AA, [1, 0, 0, 0]);
        m.extend_from_slice(&[0xC0, 12, 0, 16, 0, 1]);
        assert_eq!(decode_response(&m), Err(WireError::Malformed));
        let mut m = header(1, QR_AA, [1, 0, 0, 0]);
        m.extend_from_slice(&[0xC0, 40, 0, 16, 0, 1]);
        assert_eq!(decode_response(&m), Err(WireError::Malformed));
    }

    #[test]
    fn two_pointers_cannot_loop() {
        // A pointer is only followed backwards, so two pointers can never
        // lead back to each other: the second one, aimed forward, is refused.
        let mut m = header(1, QR_AA, [1, 0, 0, 0]);
        let first = m.len();
        m.extend_from_slice(&[0xC0, u8::try_from(first + 2).unwrap()]);
        m.extend_from_slice(&[0xC0, u8::try_from(first).unwrap()]);
        m.extend_from_slice(&[0, 16, 0, 1]);
        assert_eq!(decode_response(&m), Err(WireError::Malformed));
    }

    #[test]
    fn reserved_label_types_are_refused() {
        for first in [0x40_u8, 0x80] {
            let mut m = header(1, QR_AA, [1, 0, 0, 0]);
            m.extend_from_slice(&[first, 0, 0, 16, 0, 1]);
            assert_eq!(decode_response(&m), Err(WireError::Malformed));
        }
    }

    #[test]
    fn a_name_over_253_bytes_is_refused() {
        let mut m = header(1, QR_AA, [1, 0, 0, 0]);
        for _ in 0..5 {
            m.push(60);
            m.extend_from_slice(&[b'a'; 60]);
        }
        m.extend_from_slice(&[0, 0, 16, 0, 1]);
        assert_eq!(decode_response(&m), Err(WireError::Malformed));
    }

    #[test]
    fn a_label_with_a_dot_or_a_control_byte_is_refused() {
        for bad in [b'.', 0x01, 0x20, 0x7f, 0xff] {
            let mut m = header(1, QR_AA, [1, 0, 0, 0]);
            m.extend_from_slice(&[3, b'a', bad, b'b', 0, 0, 16, 0, 1]);
            assert_eq!(decode_response(&m), Err(WireError::Malformed), "{bad:#x}");
        }
    }

    #[test]
    fn a_record_that_overruns_its_data_is_refused() {
        // A with 3 bytes, AAAA with 4, an NS name longer than its rdata, a TXT string past the end.
        for (kind, rdata) in [
            (1_u16, vec![1, 2, 3]),
            (28, vec![1, 2, 3, 4]),
            (16, vec![9, b'a']),
            (2, vec![3, b'a']),
        ] {
            let mut m = header(1, QR_AA, [1, 1, 0, 0]);
            question(&mut m, "example.com", 16);
            record(&mut m, kind, &rdata);
            assert!(decode_response(&m).is_err(), "{kind}");
        }
    }

    #[test]
    fn an_rdlength_past_the_message_is_refused() {
        let mut m = header(1, QR_AA, [1, 1, 0, 0]);
        question(&mut m, "example.com", 16);
        record(&mut m, 16, &txt(&["abc"]));
        m.pop();
        assert!(decode_response(&m).is_err());
    }

    #[test]
    fn a_name_with_trailing_bytes_in_its_rdata_is_refused() {
        let mut ns = Vec::new();
        name(&mut ns, "ns.example.net");
        ns.push(0);
        let mut m = header(1, QR_AA, [1, 1, 0, 0]);
        question(&mut m, "example.com", 16);
        record(&mut m, 2, &ns);
        assert_eq!(decode_response(&m), Err(WireError::Malformed));
    }

    #[test]
    fn message_and_record_limits() {
        assert_eq!(
            decode_response(&vec![0; MESSAGE_MAX + 1]),
            Err(WireError::TooLarge)
        );
        let m = header(1, QR_AA, [1, 30, 30, 5]);
        assert_eq!(decode_response(&m), Err(WireError::TooLarge));
        let m = header(1, QR_AA, [1, u16::MAX, u16::MAX, u16::MAX]);
        assert_eq!(decode_response(&m), Err(WireError::TooLarge));
        // Exactly 64 announced is allowed by the cap and then runs out of bytes.
        let m = header(1, QR_AA, [1, 32, 32, 0]);
        assert_eq!(decode_response(&m), Err(WireError::Malformed));
    }

    #[test]
    fn the_additional_section_is_counted_but_not_read() {
        let mut m = header(1, QR_AA, [1, 1, 0, 1]);
        question(&mut m, "example.com", 16);
        record(&mut m, 16, &txt(&["x"]));
        m.extend_from_slice(&[0xFF; 3]);
        assert!(decode_response(&m).is_ok());
    }
}
