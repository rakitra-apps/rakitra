//! Errors of the CA. None carries a key or a token.

/// What went wrong making or reading a certificate.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum PkiError {
    /// A key, certificate, or request could not be made or read.
    #[error("the certificate machinery refused: {0}")]
    Certificate(String),
    /// A request is not a valid signed certificate request.
    #[error("the certificate request is not valid")]
    BadRequest,
    /// A certificate does not name a worker the way the CA writes it.
    #[error("the certificate does not name one worker")]
    NotAWorker,
    /// A time does not fit a certificate.
    #[error("a time does not fit a certificate")]
    Time,
    /// The system's random source failed.
    #[error("the system random source failed")]
    Random(#[source] getrandom::Error),
}
