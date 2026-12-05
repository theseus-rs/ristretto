//! Error types for the `ristretto_jdb` JDWP debugger library and CLI.

use crate::protocol::ErrorCode;

/// Result type alias for `ristretto_jdb` operations.
pub type Result<T> = std::result::Result<T, Error>;

/// Errors returned by JDWP protocol, transport, client, session, and CLI operations.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Underlying I/O error.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    /// Malformed or unexpected JDWP wire-protocol payload.
    #[error("JDWP protocol error: {0}")]
    Protocol(String),
    /// Non-zero JDWP reply error code returned by the target VM.
    #[error("JDWP error: {0}")]
    Jdwp(ErrorCode),
    /// Failure while performing the 14-byte `JDWP-Handshake`.
    #[error("JDWP handshake failed: {0}")]
    Handshake(String),
    /// The JDWP connection to the target VM has closed.
    #[error("JDWP connection closed")]
    Disconnected,
    /// Invalid CLI flag or connector option.
    #[error("invalid option: {0}")]
    InvalidOption(String),
    /// Invalid interactive debugger command or syntax.
    #[error("invalid command: {0}")]
    InvalidCommand(String),
    /// Expression parsing or evaluation failure.
    #[error("evaluation error: {0}")]
    Evaluation(String),
    /// Requested class, method, field, line, thread, or variable could not be found.
    #[error("not found: {0}")]
    NotFound(String),
    /// Operation unsupported by the current target, platform, or VM capabilities.
    #[error("unsupported operation: {0}")]
    Unsupported(String),
}
