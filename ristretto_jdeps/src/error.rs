//! Error types for `ristretto_jdeps`.

use thiserror::Error;

/// Result type alias for `ristretto_jdeps` operations.
pub type Result<T> = std::result::Result<T, Error>;

/// Errors returned by `ristretto_jdeps` analysis, formatting, and CLI operations.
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
    /// Invalid regular expression supplied via `-e`, `-f`, or `-include`.
    #[error("invalid regular expression: {0}")]
    Regex(#[from] regex::Error),
    /// Invalid CLI option or option combination.
    #[error("{0}")]
    InvalidOption(String),
    /// Failed to inspect a JAR, JMOD, directory, or `JImage` archive.
    #[error("{0}")]
    Archive(String),
    /// Requested module could not be found.
    #[error("Module not found: {0}")]
    ModuleNotFound(String),
    /// Multi-release JAR encountered without `--multi-release`.
    #[error("{0} is a multi-release jar file but --multi-release option is not set")]
    MultiReleaseRequired(String),
    /// Missing dependencies detected when `--ignore-missing-deps` is not set.
    #[error("{0}")]
    MissingDependencies(String),
}
