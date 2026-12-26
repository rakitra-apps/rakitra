//! Errors of sign-in primitives. None of them carries a password, a code or
//! a secret, so all are safe to log.

/// What went wrong with a password, a code or a secret.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum AuthError {
    /// A new password has fewer characters than allowed.
    #[error("a password needs at least {min} characters")]
    PasswordTooShort {
        /// The fewest characters allowed.
        min: usize,
    },
    /// A new password is longer than allowed once normalized.
    #[error("a password has at most {max} bytes once normalized (NFKC)")]
    PasswordTooLong {
        /// The most bytes allowed.
        max: usize,
    },
    /// A new password holds a character it may not: unassigned, private
    /// use, a control, or more than 30 combining marks in a row.
    #[error(
        "a password must not hold unassigned, private-use or control characters, or more than 30 combining marks in a row"
    )]
    PasswordCharacter,
    /// Stored bytes are not a password hash this crate wrote.
    #[error("a stored password hash is malformed")]
    MalformedHash,
    /// Argon2id refused its inputs.
    #[error("hashing a password failed")]
    Hash(#[source] argon2::Error),
    /// A TOTP code is not exactly six ASCII digits.
    #[error("a TOTP code is six digits")]
    MalformedTotpCode,
    /// Stored bytes are not a TOTP secret of the right length.
    #[error("a TOTP secret is exactly {len} bytes")]
    TotpSecretLength {
        /// The length a secret has.
        len: usize,
    },
    /// An `otpauth://` URI needs an issuer and an account to show, without
    /// the `:` that separates them.
    #[error("a TOTP issuer and account must be non-empty and free of ':'")]
    BadLabel,
    /// HMAC refused its key.
    #[error("computing a TOTP code failed")]
    Hmac,
    /// Too many calls are already waiting to check a password.
    #[error("too many passwords are being checked; try again shortly")]
    Busy,
    /// The system's random source failed.
    #[error("the system's random source failed")]
    Random(#[source] getrandom::Error),
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn every_error_names_the_problem_and_keeps_its_cause() {
        let cases = [
            (
                AuthError::PasswordTooShort { min: 12 },
                "a password needs at least 12 characters",
            ),
            (
                AuthError::PasswordTooLong { max: 1024 },
                "a password has at most 1024 bytes once normalized (NFKC)",
            ),
            (
                AuthError::PasswordCharacter,
                "a password must not hold unassigned, private-use or control characters, or more than 30 combining marks in a row",
            ),
            (
                AuthError::MalformedHash,
                "a stored password hash is malformed",
            ),
            (
                AuthError::Hash(argon2::Error::OutOfMemory),
                "hashing a password failed",
            ),
            (AuthError::MalformedTotpCode, "a TOTP code is six digits"),
            (
                AuthError::TotpSecretLength { len: 20 },
                "a TOTP secret is exactly 20 bytes",
            ),
            (
                AuthError::BadLabel,
                "a TOTP issuer and account must be non-empty and free of ':'",
            ),
            (AuthError::Hmac, "computing a TOTP code failed"),
            (
                AuthError::Busy,
                "too many passwords are being checked; try again shortly",
            ),
            (
                AuthError::Random(getrandom::Error::UNEXPECTED),
                "the system's random source failed",
            ),
        ];
        for (error, text) in cases {
            assert_eq!(error.to_string(), text);
            let has_source = matches!(error, AuthError::Hash(_) | AuthError::Random(_));
            assert_eq!(std::error::Error::source(&error).is_some(), has_source);
        }
    }
}
