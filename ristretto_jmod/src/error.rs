//! Error types for `ristretto_jmod`.

use std::path::PathBuf;

/// Result type alias using [`Error`].
pub type Result<T> = std::result::Result<T, Error>;

/// Errors produced while reading, creating, describing, extracting, or hashing `JMOD` archives.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// An underlying I/O error occurred.
    #[error(transparent)]
    Io(#[from] std::io::Error),

    /// A `ZIP` container error occurred.
    #[error(transparent)]
    Zip(#[from] zip::result::ZipError),

    /// A Java `.class` file parsing or serialization error occurred.
    #[error(transparent)]
    ClassFile(#[from] ristretto_classfile::Error),

    /// A formatting error occurred.
    #[error(transparent)]
    Fmt(#[from] std::fmt::Error),

    /// The input does not begin with the `JMOD` magic number (`JM`).
    #[error("Invalid JMOD file: missing JM magic header")]
    InvalidMagic,

    /// The `JMOD` container version is not supported (only version `1.0` is supported).
    #[error("Unsupported jmod version: {major}.{minor}")]
    UnsupportedVersion {
        /// Major version byte from the `JMOD` header.
        major: u8,
        /// Minor version byte from the `JMOD` header.
        minor: u8,
    },

    /// An archive entry does not belong to a recognized `JMOD` section.
    #[error("Invalid JMOD section: {0}")]
    InvalidSection(String),

    /// An archive entry path is unsafe or malformed (for example, absolute or containing `..`).
    #[error("Invalid JMOD entry path: {0}")]
    InvalidEntryPath(String),

    /// The `JMOD` archive or class path does not contain `classes/module-info.class` or a `Module` attribute.
    #[error("module-info.class not found")]
    MissingModuleInfo,

    /// `module-info.class` is structurally invalid or contains an invalid module attribute.
    #[error("Invalid module-info.class: {0}")]
    InvalidModuleInfo(String),

    /// Refused to overwrite an existing output file when `overwrite` is `false`.
    #[error("file already exists: {}", .0.display())]
    FileAlreadyExists(PathBuf),

    /// An invalid option or argument value was supplied.
    #[error("{0}")]
    InvalidOption(String),

    /// An invalid glob or regular expression pattern was supplied.
    #[error("invalid pattern: {0}")]
    InvalidPattern(String),

    /// No matching modules were found to record hashes for during `jmod hash`.
    #[error("No hashes recorded: no module matching \"{0}\" found to record hashes")]
    NoHashesRecorded(String),
}
