//! Compiler error types and result alias.

use crate::version::ParseVersionError;
use std::io;
use std::path::PathBuf;

/// Convenience result alias for `ristretto_compiler` operations.
pub type Result<T> = std::result::Result<T, Error>;

/// Errors returned by `ristretto_compiler` configuration, I/O, class-path loading, or emission.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Invalid command-line option or compiler configuration.
    #[error("invalid option: {0}")]
    InvalidOption(String),
    /// Unrecognized Java version string.
    #[error(transparent)]
    InvalidVersion(#[from] ParseVersionError),
    /// An I/O error occurred while reading sources, class-path entries, or writing `.class` files.
    #[error("I/O error for {path:?}: {source}")]
    Io {
        /// Path associated with the I/O failure, if any.
        path: Option<PathBuf>,
        /// Underlying OS I/O error.
        #[source]
        source: io::Error,
    },
    /// Failed to read or parse a `JImage` (`lib/modules`) archive.
    #[error("JImage error: {0}")]
    JImage(#[from] ristretto_jimage::Error),
    /// Failed to read a ZIP/JAR/JMOD/`ct.sym` archive.
    #[error("archive error: {0}")]
    Zip(#[from] zip::result::ZipError),
    /// Failed to construct, serialize, or verify a JVM `.class` file.
    #[error("class file error: {0}")]
    ClassFile(#[from] ristretto_classfile::Error),
    /// Bytecode verification or stack map computation failed.
    #[error("bytecode verification error: {0}")]
    Verify(#[from] ristretto_classfile::verifiers::VerifyError),
    /// Compilation failed with one or more semantic/syntax diagnostics.
    #[error("compilation failed with {error_count} error(s)\n{rendered}")]
    CompilationFailed {
        /// Number of reported error diagnostics.
        error_count: usize,
        /// Rendered diagnostic output in the configured error format.
        rendered: String,
    },
    /// Feature requires an external annotation processor host or fallback backend.
    #[error("annotation processing requires a host: {0}")]
    AnnotationProcessingRequired(String),
    /// Internal compiler invariant failure.
    #[error("internal compiler error: {0}")]
    Internal(String),
}

impl Error {
    /// Wrap a plain [`io::Error`] with an optional file path.
    #[must_use]
    pub fn io(path: Option<PathBuf>, source: io::Error) -> Self {
        Self::Io { path, source }
    }
}

impl From<io::Error> for Error {
    fn from(source: io::Error) -> Self {
        Self::Io { path: None, source }
    }
}
