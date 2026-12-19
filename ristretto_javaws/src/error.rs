//! Error types for `ristretto_javaws`.

use thiserror::Error;

/// Result type returned by `ristretto_javaws` operations.
pub type Result<T> = std::result::Result<T, JavaWsError>;

/// Errors produced while parsing JNLP XML, resolving cached/remote resources, verifying JAR
/// signatures, or launching a Java Web Start application/applet.
#[derive(Debug, Error)]
pub enum JavaWsError {
    /// XML parsing failed.
    #[error("invalid JNLP XML: {0}")]
    Xml(String),
    /// A required JNLP attribute or descriptor element is missing.
    #[error("invalid JNLP descriptor: {0}")]
    InvalidDescriptor(String),
    /// Remote fetch was requested while disabled or in offline mode.
    #[error("remote resource fetch blocked for {0}: {1}")]
    RemoteFetchBlocked(String, String),
    /// Downloading or locating a resource failed.
    #[error("resource unavailable ({0}): {1}")]
    ResourceUnavailable(String, String),
    /// User or security policy denied elevated permissions (`<all-permissions/>`).
    #[error("security policy denied launch: {0}")]
    SecurityDenied(String),
    /// I/O error accessing local JNLP files or cache.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    /// Error compiling `javax.jnlp.*` runtime classes via `ristretto_compiler`.
    #[error("failed to compile JNLP runtime classes: {0}")]
    Compiler(String),
    /// Classloader error.
    #[error("classloader error: {0}")]
    ClassLoader(#[from] ristretto_classloader::Error),
    /// `AppletViewer` error (for `<applet-desc>`).
    #[error("applet viewer error: {0}")]
    AppletViewer(#[from] ristretto_appletviewer::AppletViewerError),
    /// VM execution error.
    #[error("VM error: {0}")]
    Vm(#[from] ristretto_vm::Error),
}
