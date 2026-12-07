//! Error types for `ristretto_jnativescan`.

use thiserror::Error;

/// Convenience result alias using [`enum@Error`].
pub type Result<T> = std::result::Result<T, Error>;

/// Errors produced while parsing class files, resolving archives/modules, or validating options.
#[derive(Debug, Error)]
pub enum Error {
    /// Failed to parse a `.class` file or resolve constant-pool entries.
    #[error("class file error: {0}")]
    ClassFile(#[from] ristretto_classfile::Error),

    /// Failed to read or inspect a filesystem path, JAR, or module archive.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// An archive (JAR or module) is malformed or cannot be read.
    #[error("{0}")]
    Archive(String),

    /// A `--class-path` entry is neither an existing `.jar` file nor a directory.
    #[error("Path does not appear to be a jar file, or directory containing classes: {0}")]
    InvalidClassPath(String),

    /// A required or requested JPMS module could not be found.
    #[error("{0}")]
    ModuleNotFound(String),

    /// A module descriptor or automatic module is invalid (for example, contains classes in the
    /// unnamed package).
    #[error("{0}")]
    InvalidModule(String),

    /// Invalid `--release` version string (fails JEP 322 `Runtime.Version` grammar).
    #[error("Invalid release: {value}: {reason}")]
    InvalidRelease {
        /// The raw version string supplied by the caller.
        value: String,
        /// The parse failure reason.
        reason: String,
    },

    /// Valid version string whose feature release is outside the supported range (`8..=25`).
    #[error("Release: {0} not supported")]
    UnsupportedRelease(u32),

    /// Invalid command-line option or invocation error.
    #[error("{0}")]
    InvalidOption(String),
}
