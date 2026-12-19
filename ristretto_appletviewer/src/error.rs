//! Error types for `ristretto_appletviewer`.

use thiserror::Error;

/// Result type returned by `ristretto_appletviewer` operations.
pub type Result<T> = std::result::Result<T, AppletViewerError>;

/// Errors produced when parsing HTML tags, compiling the runtime harness, verifying archives, or
/// executing an applet inside the Ristretto VM.
#[derive(Debug, Error)]
pub enum AppletViewerError {
    /// No `<applet>`, `<object>`, or `<embed>` tags were found in the HTML document.
    #[error("no applet tags found in {0}")]
    NoAppletsFound(String),
    /// An applet descriptor is missing both `code` and `object` attributes.
    #[error("applet tag is missing required `code` or `object` attribute")]
    MissingCodeAttribute,
    /// Invalid CLI arguments or configuration.
    #[error("invalid appletviewer option: {0}")]
    InvalidOption(String),
    /// I/O error reading HTML or applet files.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    /// Error compiling the clean-room Java applet runtime harness.
    #[error("failed to compile applet runtime classes: {0}")]
    Compiler(String),
    /// Error loading classes into the in-memory classpath.
    #[error("classloader error: {0}")]
    ClassLoader(#[from] ristretto_classloader::Error),
    /// Error executing inside the Ristretto JVM.
    #[error("VM error: {0}")]
    Vm(#[from] ristretto_vm::Error),
    /// Error verifying a signed archive.
    #[error("archive signature verification failed: {0}")]
    SignatureVerification(String),
}
