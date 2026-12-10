//! Memory figures from `/proc/<pid>/status`.

use thiserror::Error;

/// A memory field that is missing or not written as `<number> kB`.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("/proc status has no readable {field} in kB")]
pub struct StatusError {
    /// The field asked for, such as `VmRSS`.
    pub field: String,
}

/// Reads a memory field such as `VmRSS` or `VmHWM`, in KiB, from the text of
/// `/proc/<pid>/status`.
///
/// # Errors
///
/// [`StatusError`] when the field is missing or not a whole number of kB.
pub fn kib(status: &str, field: &str) -> Result<u64, StatusError> {
    status
        .lines()
        .find_map(|line| line.strip_prefix(field)?.strip_prefix(':'))
        .and_then(|value| value.trim().strip_suffix(" kB")?.trim_end().parse().ok())
        .ok_or_else(|| StatusError {
            field: field.to_owned(),
        })
}
