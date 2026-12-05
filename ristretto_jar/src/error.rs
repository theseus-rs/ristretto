//! Error types for `ristretto_jar`.

use thiserror::Error;

/// Result alias using [`enum@Error`].
pub type Result<T> = std::result::Result<T, Error>;

/// Errors returned by `ristretto_jar` archive, manifest, module, and validation operations.
#[derive(Debug, Error)]
pub enum Error {
    /// I/O error reading or writing archive or input files.
    #[error("{0}")]
    Io(#[from] std::io::Error),

    /// ZIP container error.
    #[error("{0}")]
    Zip(#[from] zip::result::ZipError),

    /// Java `.class` file parsing or serialization error.
    #[error("{0}")]
    ClassFile(#[from] ristretto_classfile::Error),

    /// Malformed or unsupported JAR `MANIFEST.MF`.
    #[error("invalid manifest: {0}")]
    InvalidManifest(String),

    /// Invalid ISO-8601 `--date` timestamp or out-of-range ZIP timestamp.
    #[error("{0}")]
    InvalidDate(String),

    /// Invalid `--release` version (must be an integer `>= 9`).
    #[error("release {0} not valid")]
    InvalidRelease(String),

    /// Invalid archive entry path.
    #[error("invalid entry name: {0}")]
    InvalidEntryName(String),

    /// Rejected zip-slip / path traversal entry during extraction.
    #[error("path traversal rejected for archive entry: {0}")]
    PathTraversal(String),

    /// Missing or invalid `module-info.class` or module descriptor.
    #[error("{0}")]
    InvalidModule(String),

    /// Invalid regular expression passed to `--hash-modules`.
    #[error("invalid pattern for --hash-modules: {0}")]
    InvalidPattern(String),

    /// Mutually exclusive or incompatible options.
    #[error("{0}")]
    ConflictingOptions(String),

    /// Invalid or unrecognized CLI option or argument.
    #[error("{0}")]
    InvalidOption(String),

    /// JAR validation failed with one or more errors.
    #[error("jar validation failed: {}", .0.join("; "))]
    ValidationFailed(Vec<String>),
}
