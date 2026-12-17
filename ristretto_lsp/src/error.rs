//! Error and result types for `ristretto_lsp`.

use thiserror::Error;

/// Result alias for `ristretto_lsp` operations.
pub type Result<T> = std::result::Result<T, Error>;

/// Errors produced by the Ristretto Java Language Server.
#[derive(Debug, Error)]
pub enum Error {
    /// Underlying compiler or workspace error.
    #[error(transparent)]
    Compiler(#[from] ristretto_compiler::Error),

    /// JSON serialization or deserialization error.
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    /// I/O error on transport or filesystem access.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// Invalid LSP URI or document path.
    #[error("invalid URI: {0}")]
    InvalidUri(String),

    /// Protocol framing or JSON-RPC error.
    #[error("protocol error: {0}")]
    Protocol(String),
}
