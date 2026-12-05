//! Error and result types for `ristretto_jfr`.

use std::io;

/// Result type returned by `ristretto_jfr` operations.
pub type Result<T> = std::result::Result<T, Error>;

/// Errors produced when parsing, processing, or configuring Java Flight Recorder recordings.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Underlying I/O failure.
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),

    /// Invalid or unsupported JFR chunk header.
    #[error("invalid JFR chunk header: {0}")]
    InvalidHeader(String),

    /// Malformed binary JFR record, checkpoint, or chunk structure.
    #[error("invalid JFR format: {0}")]
    InvalidFormat(String),

    /// Unexpected end of input while decoding binary JFR data.
    #[error("unexpected end of JFR data: {0}")]
    UnexpectedEof(String),

    /// Malformed metadata descriptor event.
    #[error("invalid JFR metadata: {0}")]
    InvalidMetadata(String),

    /// Malformed `.jfc` XML configuration or option specification.
    #[error("invalid JFC configuration: {0}")]
    InvalidJfc(String),

    /// Invalid CLI or API argument.
    #[error("{0}")]
    InvalidArgument(String),

    /// Unknown view or event type name requested in `view`.
    #[error("unknown view or event type: {0}")]
    UnknownView(String),
}
