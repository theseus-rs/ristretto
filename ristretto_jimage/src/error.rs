//! Error handling for Ristretto `JImage`.
//!
//! This module provides a comprehensive error type covering reading, writing, compression,
//! filtering, extraction, and verification of `JImage` files.

/// `JImage` result type.
///
/// This is a type alias for [`core::result::Result`] with the error type defaulting to [`Error`].
pub type Result<T, E = Error> = core::result::Result<T, E>;

/// Errors that can occur while reading, writing, or operating on a `JImage` file.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Failed to create or use an extraction directory.
    #[error("cannot create directory {0}")]
    CannotCreateDirectory(String),
    /// Compression or decompression failure.
    #[error("Compression error: {0}")]
    Compression(String),
    /// Duplicate resource path added to an [`ImageWriter`](crate::ImageWriter).
    #[error("Duplicate resource path: {0}")]
    DuplicateResource(String),
    /// Invalid attribute data in the Image file.
    #[error("Invalid attribute data")]
    InvalidAttributeData,
    /// Invalid attribute type in the Image file.
    #[error("Invalid attribute type: {0}")]
    InvalidAttributeType(u8),
    /// Invalid compression level (must be `0..=9`).
    #[error("Invalid compression level: {0} (expected 0..=9)")]
    InvalidCompressionLevel(u32),
    /// Invalid Image index.
    #[error("Invalid image index: {0}")]
    InvalidIndex(usize),
    /// Invalid magic bytes in the Image file.
    #[error("Invalid magic bytes: {0:?}")]
    InvalidMagicBytes(Vec<u8>),
    /// Invalid `--include` pattern syntax.
    #[error("Invalid pattern: {0}")]
    InvalidPattern(String),
    /// Invalid resource path supplied to [`ImageWriter`](crate::ImageWriter).
    #[error("Invalid resource path: {0}")]
    InvalidResourcePath(String),
    /// IO error.
    #[error(transparent)]
    IoError(#[from] std::io::Error),
    /// Resource path attempted to escape the target extraction directory.
    #[error("Path traversal detected in resource: {0}")]
    PathTraversal(String),
    /// Poisoned lock.
    #[error("Poisoned lock: {0}")]
    PoisonedLock(String),
    /// Resource name does not match the expected name.
    #[error("Resource name mismatch: expected '{expected}', actual '{actual}'")]
    ResourceNameMismatch {
        /// Expected resource name.
        expected: String,
        /// Actual resource name stored at the resolved location.
        actual: String,
    },
    /// An error occurred while trying to convert a number.
    #[error(transparent)]
    TryFromIntError(#[from] std::num::TryFromIntError),
    /// Resource uses a decompressor plugin that is not supported.
    #[error("Unsupported jimage decompressor: {0}")]
    UnsupportedDecompressor(String),
    /// UTF-8 conversion error.
    #[error(transparent)]
    Utf8Error(#[from] std::string::FromUtf8Error),
    /// The Image version is not supported.
    #[error("Version not supported: {0}.{1}")]
    VersionNotSupported(u16, u16),
}
