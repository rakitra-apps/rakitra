//! The system's random source, the only one used here.

use rakitra_core::failpoint;

use crate::AuthError;

/// Fills `buffer` from the operating system's CSPRNG.
pub(crate) fn fill_random(buffer: &mut [u8]) -> Result<(), AuthError> {
    let filled = getrandom::fill(buffer);
    failpoint::inject("auth.random", filled, || getrandom::Error::UNEXPECTED)
        .map_err(AuthError::Random)
}
