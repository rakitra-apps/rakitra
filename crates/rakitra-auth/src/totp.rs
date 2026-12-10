//! TOTP (RFC 6238): HMAC-SHA1, 6 digits, 30-second steps, the defaults
//! every authenticator app reads. A code is taken for the step before, the
//! step of, or the step after now, against clock drift, and never for a
//! step at or before the last one used, so a code seen once cannot be
//! replayed.

use std::fmt;

use ctutils::{Choice, CtEq};
use hmac::{Hmac, KeyInit, Mac};
use rakitra_core::failpoint;
use secrecy::{ExposeSecret, ExposeSecretMut, SecretBox, SecretString};
use sha1::Sha1;
use zeroize::{Zeroize, Zeroizing};

use crate::AuthError;
use crate::base32::{RFC4648, encode};
use crate::random::fill_random;

/// A TOTP secret's length: 160 bits, as RFC 4226 recommends for SHA-1.
pub const TOTP_SECRET_LEN: usize = 20;

// Base32 here encodes whole groups of 5 bytes only.
const _: () = assert!(TOTP_SECRET_LEN.is_multiple_of(5));

/// The length of a step, in seconds.
pub const TOTP_STEP_SECS: u64 = 30;

/// The digits of a code.
pub const TOTP_DIGITS: usize = 6;

/// Codes run from 000000 to 999999.
const MODULUS: u32 = 1_000_000;

/// A TOTP secret, kept by the account and its authenticator app.
pub struct TotpSecret(SecretBox<[u8; TOTP_SECRET_LEN]>);

impl fmt::Debug for TotpSecret {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("TotpSecret(..)")
    }
}

impl TotpSecret {
    /// A new secret from the system's random source.
    ///
    /// # Errors
    ///
    /// [`AuthError::Random`] when the random source fails.
    pub fn generate() -> Result<Self, AuthError> {
        let mut secret = SecretBox::new(Box::new([0_u8; TOTP_SECRET_LEN]));
        fill_random(secret.expose_secret_mut())?;
        Ok(Self(secret))
    }

    /// A stored secret.
    ///
    /// # Errors
    ///
    /// [`AuthError::TotpSecretLength`] when `bytes` is not 20 bytes.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, AuthError> {
        let mut secret = SecretBox::new(Box::new([0_u8; TOTP_SECRET_LEN]));
        if bytes.len() != TOTP_SECRET_LEN {
            return Err(AuthError::TotpSecretLength {
                len: TOTP_SECRET_LEN,
            });
        }
        secret.expose_secret_mut().copy_from_slice(bytes);
        Ok(Self(secret))
    }

    /// The secret's bytes, to seal before they are stored.
    #[must_use]
    pub fn expose_secret(&self) -> &[u8; TOTP_SECRET_LEN] {
        self.0.expose_secret()
    }

    /// The `otpauth://` URI an authenticator app reads, usually as a QR
    /// code. `issuer` and `account` are percent-encoded. It holds the
    /// secret, so it is a secret too.
    ///
    /// # Errors
    ///
    /// [`AuthError::BadLabel`] when `issuer` or `account` is empty or holds
    /// `:`, which the Key URI format reads as their separator even when
    /// percent-encoded: an app would show a wrong or nameless entry.
    pub fn otpauth_uri(&self, issuer: &str, account: &str) -> Result<SecretString, AuthError> {
        if [issuer, account]
            .iter()
            .any(|label| label.is_empty() || label.contains(':'))
        {
            return Err(AuthError::BadLabel);
        }
        let issuer = percent_encode(issuer);
        let account = percent_encode(account);
        let secret = encode(self.0.expose_secret(), RFC4648);
        let parts = [
            "otpauth://totp/",
            &issuer,
            ":",
            &account,
            "?secret=",
            &secret,
            "&issuer=",
            &issuer,
            "&algorithm=SHA1&digits=6&period=30",
        ];
        // Sized up front, so the secret is never left in a freed buffer.
        let mut uri = String::with_capacity(parts.iter().map(|part| part.len()).sum());
        for part in parts {
            uri.push_str(part);
        }
        Ok(SecretString::from(uri))
    }

    /// The step `code` is good for, if it is good now: for the step before
    /// `now_unix_secs`'s, its own, or the one after, and later than
    /// `last_used`. The candidates are all computed and compared in
    /// constant time; the latest that matches wins.
    ///
    /// A code is single use only if the caller stores the step returned
    /// with a compare-and-set (`UPDATE … SET last_used = ? WHERE last_used
    /// IS NULL OR last_used < ?`, one row changed) and treats losing that
    /// race as a failed sign-in: two requests with the same code may both
    /// get the step from here.
    ///
    /// # Errors
    ///
    /// [`AuthError::Hmac`] when HMAC refuses the key (it never does).
    pub fn verify(
        &self,
        code: &TotpCode,
        now_unix_secs: u64,
        last_used: Option<u64>,
    ) -> Result<Option<u64>, AuthError> {
        let now = now_unix_secs
            .checked_div(TOTP_STEP_SECS)
            .unwrap_or_default();
        let steps = [now.saturating_sub(1), now, now.saturating_add(1)];
        let mut matches = [Choice::FALSE; 3];
        for (step, matched) in steps.iter().zip(&mut matches) {
            *matched = hotp(self.0.expose_secret(), *step)?.ct_eq(code.0.expose_secret());
        }
        Ok(steps
            .iter()
            .zip(matches)
            .filter(|&(step, matched)| {
                matched.to_bool() && last_used.is_none_or(|last| *step > last)
            })
            .map(|(step, _)| *step)
            .max())
    }
}

/// A code as typed: six ASCII digits, wiped on drop. It has no `==`: a
/// code is only ever checked with [`TotpSecret::verify`], in constant time.
pub struct TotpCode(SecretBox<[u8; TOTP_DIGITS]>);

/// The longest input read as a code: six digits and some spacing.
const MAX_TYPED_LEN: usize = 16;

impl fmt::Debug for TotpCode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("TotpCode(..)")
    }
}

impl TotpCode {
    /// Reads a typed code: six ASCII digits, with ASCII whitespace allowed
    /// anywhere (apps show `123 456`, some with a non-breaking space, and a
    /// paste may end in a newline).
    ///
    /// # Errors
    ///
    /// [`AuthError::MalformedTotpCode`] for anything else, or more than 16
    /// bytes.
    pub fn new(typed: &SecretString) -> Result<Self, AuthError> {
        let typed = typed.expose_secret();
        if typed.len() > MAX_TYPED_LEN {
            return Err(AuthError::MalformedTotpCode);
        }
        let mut digits = SecretBox::new(Box::new([0_u8; TOTP_DIGITS]));
        let mut slots = digits.expose_secret_mut().iter_mut();
        for character in typed.chars().filter(|character| !character.is_whitespace()) {
            match (slots.next(), u8::try_from(character)) {
                (Some(slot), Ok(byte)) if byte.is_ascii_digit() => *slot = byte,
                _ => return Err(AuthError::MalformedTotpCode),
            }
        }
        if slots.next().is_some() {
            return Err(AuthError::MalformedTotpCode);
        }
        Ok(Self(digits))
    }
}

/// HOTP (RFC 4226) for `counter`, as six ASCII digits, wiped on drop.
fn hotp(key: &[u8], counter: u64) -> Result<Zeroizing<[u8; TOTP_DIGITS]>, AuthError> {
    let mac = <Hmac<Sha1> as KeyInit>::new_from_slice(key);
    let mut mac = failpoint::inject("auth.hmac", mac, || hmac::digest::InvalidLength)
        .map_err(|_| AuthError::Hmac)?;
    mac.update(&counter.to_be_bytes());
    let mut output = mac.finalize().into_bytes();
    let digest = Zeroizing::new(<[u8; 20]>::from(output));
    output.as_mut_slice().zeroize();
    // Dynamic truncation: the low four bits of the last byte pick where the
    // four bytes start, at most 15 of 20, and the top bit is dropped.
    let offset = usize::from(digest.last().copied().unwrap_or_default() & 0x0f);
    let mut window = Zeroizing::new([0_u8; 4]);
    for (slot, byte) in window.iter_mut().zip(digest.iter().skip(offset)) {
        *slot = *byte;
    }
    let mut value = u32::from_be_bytes(*window) & 0x7fff_ffff;
    let mut code = value.wrapping_rem(MODULUS);
    value.zeroize();
    let mut digits = Zeroizing::new([b'0'; TOTP_DIGITS]);
    for digit in digits.iter_mut().rev() {
        // A remainder by 10 always fits a digit.
        *digit = b'0'.wrapping_add(u8::try_from(code.wrapping_rem(10)).unwrap_or_default());
        code = code.wrapping_div(10);
    }
    // Six divisions by ten leave nothing of a code below a million, but say
    // so plainly.
    code.zeroize();
    Ok(digits)
}

/// Percent-encodes everything but RFC 3986's unreserved characters.
fn percent_encode(text: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let digit = |nibble: u8| char::from(HEX.get(usize::from(nibble)).copied().unwrap_or_default());
    let mut encoded = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push('%');
            encoded.push(digit(byte.wrapping_shr(4)));
            encoded.push(digit(byte & 0x0f));
        }
    }
    encoded
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    /// RFC 4226 and RFC 6238's SHA-1 secret.
    const RFC_SECRET: &[u8; 20] = b"12345678901234567890";

    fn rfc_secret() -> TotpSecret {
        TotpSecret::from_bytes(RFC_SECRET).unwrap()
    }

    fn typed(text: &str) -> Result<TotpCode, AuthError> {
        TotpCode::new(&SecretString::from(text.to_owned()))
    }

    fn code(text: &str) -> TotpCode {
        typed(text).unwrap()
    }

    #[test]
    fn hotp_gives_rfc_4226s_codes() {
        // RFC 4226 appendix D.
        let expected = [
            "755224", "287082", "359152", "969429", "338314", "254676", "287922", "162583",
            "399871", "520489",
        ];
        for (counter, want) in (0_u64..).zip(expected) {
            assert_eq!(
                hotp(RFC_SECRET, counter).unwrap().as_slice(),
                want.as_bytes(),
                "{counter}"
            );
        }
    }

    #[test]
    fn totp_takes_rfc_6238s_sha1_codes_cut_to_six_digits() {
        // RFC 6238 appendix B, SHA-1, last six of the eight digits.
        let secret = rfc_secret();
        for (time, want) in [
            (59, "287082"),
            (1_111_111_109, "081804"),
            (1_111_111_111, "050471"),
            (1_234_567_890, "005924"),
            (2_000_000_000, "279037"),
            (20_000_000_000, "353130"),
        ] {
            let step = time / 30;
            assert_eq!(
                secret.verify(&code(want), time, None).unwrap(),
                Some(step),
                "{time}"
            );
        }
    }

    #[test]
    fn a_code_is_good_one_step_either_side_and_no_further() {
        let secret = rfc_secret();
        // 287082 is the code of step 1 (seconds 30 to 59).
        let one = code("287082");

        assert_eq!(secret.verify(&one, 0, None).unwrap(), Some(1));
        assert_eq!(secret.verify(&one, 59, None).unwrap(), Some(1));
        assert_eq!(secret.verify(&one, 89, None).unwrap(), Some(1));
        assert_eq!(secret.verify(&one, 90, None).unwrap(), None);
        // Step 0's code at second 0: no step before it to wrap to.
        assert_eq!(secret.verify(&code("755224"), 0, None).unwrap(), Some(0));
        assert_eq!(secret.verify(&code("000000"), 59, None).unwrap(), None);
    }

    #[test]
    fn a_step_is_never_taken_twice() {
        let secret = rfc_secret();
        let one = code("287082");

        assert_eq!(secret.verify(&one, 45, Some(0)).unwrap(), Some(1));
        assert_eq!(secret.verify(&one, 45, Some(1)).unwrap(), None);
        assert_eq!(secret.verify(&one, 45, Some(2)).unwrap(), None);
    }

    #[test]
    fn the_far_future_does_not_overflow() {
        let secret = rfc_secret();

        assert_eq!(
            secret.verify(&code("000000"), u64::MAX, None).unwrap(),
            None
        );
    }

    #[test]
    fn a_code_is_six_ascii_digits_with_any_spacing() {
        for text in [
            "000000",
            "999999",
            "123 456",
            " 123456\n",
            "1 2 3\t4 5 6",
            "123\u{a0}456",
            "123\u{2009}456",
        ] {
            let digits: String = text.chars().filter(char::is_ascii_digit).collect();
            assert_eq!(
                code(text).0.expose_secret().as_slice(),
                digits.as_bytes(),
                "{text:?}"
            );
        }
        for bad in [
            "",
            "12345",
            "1234567",
            "12345a",
            "123-456",
            "١٢٣٤٥٦",
            "+12345",
            "123 456          ",
        ] {
            assert!(
                matches!(typed(bad), Err(AuthError::MalformedTotpCode)),
                "{bad:?}"
            );
        }
        // Up to 16 bytes are read.
        assert!(typed("123 456         ").is_ok());
    }

    #[test]
    fn a_secret_is_20_random_bytes() {
        let one = TotpSecret::generate().unwrap();
        let two = TotpSecret::generate().unwrap();

        assert_ne!(one.expose_secret(), two.expose_secret());
        assert_ne!(one.expose_secret(), &[0; 20]);
        let read = TotpSecret::from_bytes(one.expose_secret()).unwrap();
        assert_eq!(read.expose_secret(), one.expose_secret());
        for len in [0, 19, 21] {
            assert!(matches!(
                TotpSecret::from_bytes(&vec![1; len]),
                Err(AuthError::TotpSecretLength { len: 20 })
            ));
        }
    }

    #[test]
    fn the_uri_holds_the_secret_in_base32_and_encodes_names() {
        let uri = rfc_secret()
            .otpauth_uri("Rakitra", "ops admin@example")
            .unwrap();
        for (issuer, account) in [
            ("", "admin"),
            ("Rakitra", ""),
            ("", ""),
            ("Rakitra", "ops:admin"),
            ("Rak:itra", "admin"),
        ] {
            assert!(matches!(
                rfc_secret().otpauth_uri(issuer, account),
                Err(AuthError::BadLabel)
            ));
        }

        assert_eq!(
            uri.expose_secret(),
            "otpauth://totp/Rakitra:ops%20admin%40example?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ\
             &issuer=Rakitra&algorithm=SHA1&digits=6&period=30"
        );
        assert_eq!(percent_encode("a-b.c_d~e/é"), "a-b.c_d~e%2F%C3%A9");
    }

    #[test]
    fn debug_shows_no_secret_or_code() {
        assert_eq!(format!("{:?}", rfc_secret()), "TotpSecret(..)");
        assert_eq!(format!("{:?}", code("123456")), "TotpCode(..)");
    }
}
