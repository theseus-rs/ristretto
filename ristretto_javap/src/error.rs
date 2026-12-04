//! Error types for the `ristretto_javap` disassembler.

/// Result type alias using [`Error`].
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Errors returned while parsing, verifying, or formatting Java class files.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Failed to parse a Java class file.
    #[error(transparent)]
    ClassFile(#[from] ristretto_classfile::Error),
    /// Formatting error while writing disassembly output.
    #[error(transparent)]
    Fmt(#[from] std::fmt::Error),
    /// I/O error while reading class files, archives, or argument files.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// Class file verification failed when verification is requested.
    #[error("{0}")]
    Verification(String),
    /// Requested class could not be found on the configured search paths.
    #[error("class not found: {0}")]
    ClassNotFound(String),
    /// Invalid command-line option or argument combination.
    #[error("{0}")]
    InvalidOption(String),
    /// Archive or jimage container error.
    #[error("{0}")]
    Container(String),
}
