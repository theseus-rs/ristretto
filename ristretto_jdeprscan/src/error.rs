//! Error types for `ristretto_jdeprscan`.

use thiserror::Error;

/// Result type alias for `ristretto_jdeprscan` operations.
pub type Result<T> = std::result::Result<T, Error>;

/// Errors returned by `ristretto_jdeprscan` catalog loading, scanning, formatting, and CLI
/// operations.
#[derive(Debug, Error)]
pub enum Error {
    /// Failed to parse a `.class` file.
    #[error(transparent)]
    ClassFile(#[from] ristretto_classfile::Error),
    /// Standard I/O failure.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// Text formatting failure.
    #[error(transparent)]
    Fmt(#[from] std::fmt::Error),
    /// Unsupported or unparseable `--release` value.
    #[error("invalid release: {0}")]
    InvalidRelease(String),
    /// Invalid CLI option or incompatible option combination (e.g., `--for-removal` with release 8).
    #[error("{0}")]
    InvalidOption(String),
    /// Failed to read a JAR, directory, or `JImage` archive.
    #[error("{0}")]
    Archive(String),
    /// Target file (`.jar` or `.class`) could not be found.
    #[error("cannot find file {0}")]
    FileNotFound(String),
    /// Target or referenced class could not be found.
    #[error("cannot find class {0}")]
    ClassNotFound(String),
}
