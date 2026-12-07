//! Error types for `ristretto_serialver`.

/// Result alias for `ristretto_serialver` operations.
pub type Result<T> = std::result::Result<T, Error>;

/// Errors produced while inspecting classes or computing `serialVersionUID` values.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Failed to parse or inspect a JVM `.class` file.
    #[error("class file error: {0}")]
    ClassFile(#[from] ristretto_classfile::Error),

    /// An I/O error occurred while reading files or writing output.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// Failed to read a JAR archive or JDK runtime image.
    #[error("archive error: {0}")]
    Archive(String),

    /// The requested class could not be located on the configured search path.
    #[error("Class {0} not found.")]
    ClassNotFound(String),

    /// The requested class does not implement `java.io.Serializable`.
    #[error("Class {0} is not Serializable.")]
    NotSerializable(String),

    /// A required superclass or superinterface could not be loaded while determining
    /// serializability.
    #[error("Class {missing} not found while resolving hierarchy of {class_name}.")]
    MissingSupertype {
        /// The class being inspected.
        class_name: String,
        /// The missing superclass or superinterface binary name.
        missing: String,
    },

    /// A Modified UTF-8 string exceeded the 65,535-byte limit of `DataOutput.writeUTF`.
    #[error("encoded string length {0} exceeds DataOutput.writeUTF limit (65535)")]
    UtfDataFormat(usize),
}
