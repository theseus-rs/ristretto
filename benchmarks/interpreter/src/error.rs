//! Error types for the interpreter benchmark harness.

use plotters::drawing::DrawingAreaErrorKind;
use std::fmt;

/// Result type alias using [`Error`].
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Errors produced while running, replaying, or plotting interpreter benchmarks.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Command-line argument parsing error.
    #[error(transparent)]
    Clap(#[from] clap::Error),
    /// Formatting error while building reports or hex digests.
    #[error(transparent)]
    Fmt(#[from] fmt::Error),
    /// I/O error while reading, writing, or managing processes.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// JSON serialization or deserialization error.
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    /// Integer conversion error.
    #[error(transparent)]
    TryFromInt(#[from] std::num::TryFromIntError),
    /// Integer parsing error.
    #[error(transparent)]
    ParseInt(#[from] std::num::ParseIntError),
    /// Floating-point parsing error.
    #[error(transparent)]
    ParseFloat(#[from] std::num::ParseFloatError),
    /// UTF-8 decoding error.
    #[error(transparent)]
    Utf8(#[from] std::string::FromUtf8Error),
    /// Path prefix stripping error.
    #[error(transparent)]
    StripPrefix(#[from] std::path::StripPrefixError),
    /// Duration conversion error.
    #[error(transparent)]
    TryFromFloatSecs(#[from] std::time::TryFromFloatSecsError),
    /// Chart rendering error.
    #[error("{0}")]
    Plot(String),
    /// Benchmark harness validation, protocol, or runtime error.
    #[error("{0}")]
    Message(String),
    /// Error annotated with additional context.
    #[error("{context}: {source}")]
    Context {
        context: String,
        #[source]
        source: Box<Self>,
    },
}

impl Error {
    /// Creates an error from a message string.
    pub fn msg(message: impl Into<String>) -> Self {
        Self::Message(message.into())
    }

    /// Wraps this error with additional context.
    pub fn context(self, context: impl Into<String>) -> Self {
        Self::Context {
            context: context.into(),
            source: Box::new(self),
        }
    }
}

impl<E: std::error::Error + Send + Sync> From<DrawingAreaErrorKind<E>> for Error {
    fn from(error: DrawingAreaErrorKind<E>) -> Self {
        Self::Plot(error.to_string())
    }
}
