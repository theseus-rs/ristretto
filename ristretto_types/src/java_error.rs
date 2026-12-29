/// Errors that can occur when loading classes
#[derive(Debug, thiserror::Error)]
pub enum JavaError {
    /// `AbstractMethodError`
    ///
    /// # References
    /// - [AbstractMethodError](https://docs.oracle.com/en/java/javase/25/docs/api/java.base/java/lang/AbstractMethodError.html)
    #[error("{0}")]
    AbstractMethodError(String),
    /// `AccessControlException`
    ///
    /// # References
    /// - [AccessControlException](https://docs.oracle.com/en/java/javase/25/docs/api/java.base/java/security/AccessControlException.html)
    #[error("{0}")]
    AccessControlException(String),
    /// `ArithmeticException`
    ///
    /// # References
    /// - [ArithmeticException](https://docs.oracle.com/en/java/javase/25/docs/api/java.base/java/lang/ArithmeticException.html)
    #[error("{0}")]
    ArithmeticException(String),
    /// `ArrayIndexOutOfBoundsException`
    ///
    /// # References
    /// - [ArrayIndexOutOfBoundsException](https://docs.oracle.com/en/java/javase/25/docs/api/java.base/java/lang/ArrayIndexOutOfBoundsException.html)
    #[error("Index {index} out of bounds for length {length}")]
    ArrayIndexOutOfBoundsException { index: i32, length: usize },
    /// `ArrayStoreException`
    ///
    /// # References
    /// - [ArrayStoreException](https://docs.oracle.com/en/java/javase/25/docs/api/java.base/java/lang/ArrayStoreException.html)
    #[error("{0}")]
    ArrayStoreException(String),
    /// `AWTError`
    ///
    /// # References
    /// - [AWTError](https://docs.oracle.com/en/java/javase/25/docs/api/java.desktop/java/awt/AWTError.html)
    #[error("{0}")]
    AwtError(String),
    /// `BindException`
    ///
    /// # References
    /// - [BindException](https://docs.oracle.com/en/java/javase/25/docs/api/java.base/java/net/BindException.html)
    #[error("{0}")]
    BindException(String),
    /// `BootstrapMethodError`
    ///
    /// # References
    /// - [BootstrapMethodError](https://docs.oracle.com/en/java/javase/25/docs/api/java.base/java/lang/BootstrapMethodError.html)
    #[error("{0}")]
    BootstrapMethodError(String),
    /// `ClassCastException`
    ///
    /// # References
    /// - [ClassCastException](https://docs.oracle.com/en/java/javase/25/docs/api/java.base/java/lang/ClassCastException.html)
    #[error("class {source_class_name} cannot be cast to class {target_class_name}")]
    ClassCastException {
        source_class_name: String,
        target_class_name: String,
    },
    /// `ClassCircularityError`
    ///
    /// # References
    /// - [ClassCircularityError](https://docs.oracle.com/en/java/javase/25/docs/api/java.base/java/lang/ClassCircularityError.html)
    #[error("{0}")]
    ClassCircularityError(String),
    /// `ClassFormatError`
    ///
    /// # References
    /// - [ClassFormatError](https://docs.oracle.com/en/java/javase/25/docs/api/java.base/java/lang/ClassFormatError.html)
    #[error("{0}")]
    ClassFormatError(String),
    /// `ClassNotFoundException`
    ///
    /// # References
    /// - [ClassNotFoundException](https://docs.oracle.com/en/java/javase/25/docs/api/java.base/java/lang/ClassNotFoundException.html)
    #[error("{0}")]
    ClassNotFoundException(String),
    /// `CloneNotSupportedException`
    ///
    /// # References
    /// - [CloneNotSupportedException](https://docs.oracle.com/en/java/javase/25/docs/api/java.base/java/lang/CloneNotSupportedException.html)
    #[error("{0}")]
    CloneNotSupportedException(String),
    /// `ConnectException`
    ///
    /// # References
    /// - [ConnectException](https://docs.oracle.com/en/java/javase/25/docs/api/java.base/java/net/ConnectException.html)
    #[error("{0}")]
    ConnectException(String),
    /// `sun.net.ConnectionResetException`
    ///
    /// The JDK NIO dispatchers use this internal `SocketException` subtype to
    /// distinguish a reset connection from an orderly end-of-stream.
    #[error("{0}")]
    ConnectionResetException(String),
    /// `ExceptionInInitializerError`
    ///
    /// # References
    /// - [ExceptionInInitializerError](https://docs.oracle.com/en/java/javase/25/docs/api/java.base/java/lang/ExceptionInInitializerError.html)
    #[error("{0}")]
    ExceptionInInitializerError(String),
    /// `FileNotFoundException`
    ///
    /// # References
    /// - [FileNotFoundException](https://docs.oracle.com/en/java/javase/25/docs/api/java.base/java/io/FileNotFoundException.html)
    #[error("{0}")]
    FileNotFoundException(String),
    /// `HeadlessException`
    ///
    /// # References
    /// - [HeadlessException](https://docs.oracle.com/en/java/javase/25/docs/api/java.desktop/java/awt/HeadlessException.html)
    #[error("{0}")]
    HeadlessException(String),
    /// `IllegalAccessError`
    ///
    /// # References
    /// - [IllegalAccessError](https://docs.oracle.com/en/java/javase/25/docs/api/java.base/java/lang/IllegalAccessError.html)
    #[error("{0}")]
    IllegalAccessError(String),
    /// `IllegalAccessException`
    ///
    /// Thrown when an application tries to reflectively create an instance, set or get a field, or
    /// invoke a method, but the currently executing method does not have access to the definition
    /// of the specified class, field, method or constructor.
    ///
    /// # References
    /// - [IllegalAccessException](https://docs.oracle.com/en/java/javase/25/docs/api/java.base/java/lang/IllegalAccessException.html)
    #[error("{0}")]
    IllegalAccessException(String),
    /// `InaccessibleObjectException`
    ///
    /// Thrown when reflective access fails due to JPMS encapsulation.
    ///
    /// # References
    /// - [InaccessibleObjectException](https://docs.oracle.com/en/java/javase/25/docs/api/java.base/java/lang/reflect/InaccessibleObjectException.html)
    #[error("{0}")]
    InaccessibleObjectException(String),
    /// `IllegalMonitorStateException`
    ///
    /// # References
    /// - [IllegalMonitorStateException](https://docs.oracle.com/en/java/javase/25/docs/api/java.base/java/lang/IllegalMonitorStateException.html)
    #[error("{0}")]
    IllegalMonitorStateException(String),
    /// `IllegalArgumentException`
    ///
    /// # References
    /// - [IllegalArgumentException](https://docs.oracle.com/en/java/javase/25/docs/api/java.base/java/lang/IllegalArgumentException.html)
    #[error("{0}")]
    IllegalArgumentException(String),
    /// `IllegalClassFormatException`
    ///
    /// # References
    /// - [IllegalClassFormatException](https://docs.oracle.com/en/java/javase/25/docs/api/java.instrument/java/lang/instrument/IllegalClassFormatException.html)
    #[error("{0}")]
    IllegalClassFormatException(String),
    /// `IllegalStateException`
    ///
    /// # References
    /// - [IllegalStateException](https://docs.oracle.com/en/java/javase/25/docs/api/java.base/java/lang/IllegalStateException.html)
    #[error("{0}")]
    IllegalStateException(String),
    /// A class linkage failure, including a loading constraint violation.
    #[error("{0}")]
    LinkageError(String),
    /// `IncompatibleClassChangeError`
    ///
    /// # References
    /// - [IncompatibleClassChangeError](https://docs.oracle.com/en/java/javase/25/docs/api/java.base/java/lang/IncompatibleClassChangeError.html)
    #[error("{0}")]
    IncompatibleClassChangeError(String),
    /// `IndexOutOfBoundsException`
    ///
    /// # References
    /// - [IndexOutOfBoundsException](https://docs.oracle.com/en/java/javase/25/docs/api/java.base/java/lang/IndexOutOfBoundsException.html)
    #[error("Index: {index}, Size {size}")]
    IndexOutOfBoundsException { index: i32, size: i32 },
    /// `InstantiationError`
    ///
    /// # References
    /// - [InstantiationError](https://docs.oracle.com/en/java/javase/25/docs/api/java.base/java/lang/InstantiationError.html)
    #[error("{0}")]
    InstantiationError(String),
    /// `InterruptedException`
    ///
    /// Thrown when a thread is waiting, sleeping, or otherwise occupied, and the thread is
    /// interrupted, either before or during the activity.
    ///
    /// # References
    /// - [InterruptedException](https://docs.oracle.com/en/java/javase/25/docs/api/java.base/java/lang/InterruptedException.html)
    #[error("{0}")]
    InterruptedException(String),
    /// `InterruptedIOException`
    #[error("{0}")]
    InterruptedIoException(String),
    /// `IOException`
    ///
    /// # References
    /// - [IOException](https://docs.oracle.com/en/java/javase/25/docs/api/java.base/java/io/IOException.html)
    #[error("{0}")]
    IoException(String),
    /// `NoRouteToHostException`
    ///
    /// # References
    /// - [NoRouteToHostException](https://docs.oracle.com/en/java/javase/25/docs/api/java.base/java/net/NoRouteToHostException.html)
    #[error("{0}")]
    NoRouteToHostException(String),
    /// `PortUnreachableException`
    ///
    /// # References
    /// - [PortUnreachableException](https://docs.oracle.com/en/java/javase/25/docs/api/java.base/java/net/PortUnreachableException.html)
    #[error("{0}")]
    PortUnreachableException(String),
    /// `NoClassDefFoundError`
    ///
    /// # References
    /// - [NoClassDefFoundError](https://docs.oracle.com/en/java/javase/25/docs/api/java.base/java/lang/NoClassDefFoundError.html)
    #[error("{0}")]
    NoClassDefFoundError(String),
    /// `NoSuchFieldError`
    ///
    /// # References
    /// - [NoSuchFieldError](https://docs.oracle.com/en/java/javase/25/docs/api/java.base/java/lang/NoSuchFieldError.html)
    #[error("{0}")]
    NoSuchFieldError(String),
    /// `NoSuchMethodError`
    ///
    /// # References
    /// - [NoSuchMethodError](https://docs.oracle.com/en/java/javase/25/docs/api/java.base/java/lang/NoSuchMethodError.html)
    #[error("{0}")]
    NoSuchMethodError(String),
    /// `NegativeArraySizeException`
    ///
    /// # References
    /// - [NegativeArraySizeException](https://docs.oracle.com/en/java/javase/25/docs/api/java.base/java/lang/NegativeArraySizeException.html)
    #[error("{0}")]
    NegativeArraySizeException(String),
    /// `NullPointerException`
    ///
    /// # References
    /// - [NullPointerException](https://docs.oracle.com/en/java/javase/25/docs/api/java.base/java/lang/NullPointerException.html)
    #[error("{}", .0.as_deref().unwrap_or("null"))]
    NullPointerException(Option<String>),
    /// `OutOfMemoryError`
    ///
    /// # References
    /// - [OutOfMemoryError](https://docs.oracle.com/en/java/javase/25/docs/api/java.base/java/lang/OutOfMemoryError.html)
    #[error("{0}")]
    OutOfMemoryError(String),
    /// `ProtocolException`
    ///
    /// # References
    /// - [ProtocolException](https://docs.oracle.com/en/java/javase/25/docs/api/java.base/java/net/ProtocolException.html)
    #[error("{0}")]
    ProtocolException(String),
    /// `RuntimeException`
    ///
    /// # References
    /// - [RuntimeException](https://docs.oracle.com/en/java/javase/25/docs/api/java.base/java/lang/RuntimeException.html)
    #[error("{0}")]
    RuntimeException(String),
    /// `SecurityException`
    ///
    /// # References
    /// - [SecurityException](https://docs.oracle.com/en/java/javase/25/docs/api/java.base/java/lang/SecurityException.html)
    #[error("{0}")]
    SecurityException(String),
    /// `SocketException`
    ///
    /// # References
    /// - [SocketException](https://docs.oracle.com/en/java/javase/25/docs/api/java.base/java/net/SocketException.html)
    #[error("{0}")]
    SocketException(String),
    /// `SocketTimeoutException`
    ///
    /// # References
    /// - [SocketTimeoutException](https://docs.oracle.com/en/java/javase/25/docs/api/java.base/java/net/SocketTimeoutException.html)
    #[error("{0}")]
    SocketTimeoutException(String),
    /// `StackOverflowError`
    ///
    /// # References
    /// - [StackOverflowError](https://docs.oracle.com/en/java/javase/25/docs/api/java.base/java/lang/StackOverflowError.html)
    #[error("{0}")]
    StackOverflowError(String),
    /// `StringIndexOutOfBoundsException`
    ///
    /// # References
    /// - [StringIndexOutOfBoundsException](https://docs.oracle.com/en/java/javase/25/docs/api/java.base/java/lang/StringIndexOutOfBoundsException.html)
    #[error("{0}")]
    StringIndexOutOfBoundsException(String),
    /// `SyncFailedException`
    ///
    /// # References
    /// - [SyncFailedException](https://docs.oracle.com/en/java/javase/25/docs/api/java.base/java/io/SyncFailedException.html)
    #[error("{0}")]
    SyncFailedException(String),
    /// `UnmodifiableClassException`
    ///
    /// # References
    /// - [UnmodifiableClassException](https://docs.oracle.com/en/java/javase/25/docs/api/java.instrument/java/lang/instrument/UnmodifiableClassException.html)
    #[error("{0}")]
    UnmodifiableClassException(String),
    /// `UnsatisfiedLinkError`
    ///
    /// # References
    /// - [UnsatisfiedLinkError](https://docs.oracle.com/en/java/javase/25/docs/api/java.base/java/lang/UnsatisfiedLinkError.html)
    #[error("{0}")]
    UnsatisfiedLinkError(String),
    /// `UnsupportedClassVersionError`
    ///
    /// # References
    /// - [UnsupportedClassVersionError](https://docs.oracle.com/en/java/javase/25/docs/api/java.base/java/lang/UnsupportedClassVersionError.html)
    #[error("{0}")]
    UnsupportedClassVersionError(String),
    /// `UnsupportedOperationException`
    ///
    /// # References
    /// - [UnsupportedOperationException](https://docs.oracle.com/en/java/javase/25/docs/api/java.base/java/lang/UnsupportedOperationException.html)
    #[error("{0}")]
    UnsupportedOperationException(String),
    /// `UnknownHostException`
    #[error("{0}")]
    UnknownHostException(String),
    /// Signature-polymorphic invocation cannot adapt the call site type.
    #[error("{0}")]
    WrongMethodTypeException(String),
    /// `VerifyError`
    /// See: <https://docs.oracle.com/en/java/javase/25/docs/api/java.base/java/lang/VerifyError.html>
    #[error("{0}")]
    VerifyError(String),
}

impl JavaError {
    /// Get the Java class name for the error
    #[must_use]
    pub fn class_name(&self) -> &str {
        match self {
            Self::AbstractMethodError(_) => "java.lang.AbstractMethodError",
            Self::AccessControlException { .. } => "java.security.AccessControlException",
            Self::ArrayIndexOutOfBoundsException { .. } => {
                "java.lang.ArrayIndexOutOfBoundsException"
            }
            Self::ArithmeticException(_) => "java.lang.ArithmeticException",
            Self::BindException(_) => "java.net.BindException",
            Self::BootstrapMethodError(_) => "java.lang.BootstrapMethodError",
            Self::ClassCastException { .. } => "java.lang.ClassCastException",
            Self::ClassCircularityError(_) => "java.lang.ClassCircularityError",
            Self::ClassFormatError(_) => "java.lang.ClassFormatError",
            Self::ClassNotFoundException(_) => "java.lang.ClassNotFoundException",
            Self::CloneNotSupportedException(_) => "java.lang.CloneNotSupportedException",
            Self::ConnectException(_) => "java.net.ConnectException",
            Self::ConnectionResetException(_) => "sun.net.ConnectionResetException",
            Self::ExceptionInInitializerError(_) => "java.lang.ExceptionInInitializerError",
            Self::FileNotFoundException(_) => "java.io.FileNotFoundException",
            Self::HeadlessException(_) => "java.awt.HeadlessException",
            Self::IllegalAccessError(_) => "java.lang.IllegalAccessError",
            Self::IllegalAccessException(_) => "java.lang.IllegalAccessException",
            Self::InaccessibleObjectException(_) => "java.lang.reflect.InaccessibleObjectException",
            Self::IllegalMonitorStateException(_) => "java.lang.IllegalMonitorStateException",
            Self::IllegalArgumentException(_) => "java.lang.IllegalArgumentException",
            Self::IllegalClassFormatException(_) => {
                "java.lang.instrument.IllegalClassFormatException"
            }
            Self::IllegalStateException(_) => "java.lang.IllegalStateException",
            Self::LinkageError(_) => "java.lang.LinkageError",
            Self::IncompatibleClassChangeError(_) => "java.lang.IncompatibleClassChangeError",
            Self::IndexOutOfBoundsException { .. } => "java.lang.IndexOutOfBoundsException",
            Self::InstantiationError(_) => "java.lang.InstantiationError",
            Self::InterruptedException(_) => "java.lang.InterruptedException",
            Self::InterruptedIoException(_) => "java.io.InterruptedIOException",
            Self::IoException(_) => "java.io.IOException",
            Self::NoRouteToHostException(_) => "java.net.NoRouteToHostException",
            Self::PortUnreachableException(_) => "java.net.PortUnreachableException",
            Self::NoClassDefFoundError(_) => "java.lang.NoClassDefFoundError",
            Self::NoSuchFieldError(_) => "java.lang.NoSuchFieldError",
            Self::NoSuchMethodError(_) => "java.lang.NoSuchMethodError",
            Self::ArrayStoreException(_) => "java.lang.ArrayStoreException",
            Self::AwtError(_) => "java.awt.AWTError",
            Self::NegativeArraySizeException(_) => "java.lang.NegativeArraySizeException",
            Self::NullPointerException(_) => "java.lang.NullPointerException",
            Self::OutOfMemoryError(_) => "java.lang.OutOfMemoryError",
            Self::ProtocolException(_) => "java.net.ProtocolException",
            Self::RuntimeException(_) => "java.lang.RuntimeException",
            Self::SecurityException(_) => "java.lang.SecurityException",
            Self::SocketException(_) => "java.net.SocketException",
            Self::SocketTimeoutException(_) => "java.net.SocketTimeoutException",
            Self::StackOverflowError(_) => "java.lang.StackOverflowError",
            Self::StringIndexOutOfBoundsException(_) => "java.lang.StringIndexOutOfBoundsException",
            Self::SyncFailedException(_) => "java.io.SyncFailedException",
            Self::UnmodifiableClassException(_) => {
                "java.lang.instrument.UnmodifiableClassException"
            }
            Self::UnsatisfiedLinkError(_) => "java.lang.UnsatisfiedLinkError",
            Self::UnsupportedClassVersionError(_) => "java.lang.UnsupportedClassVersionError",
            Self::UnsupportedOperationException(_) => "java.lang.UnsupportedOperationException",
            Self::UnknownHostException(_) => "java.net.UnknownHostException",
            Self::WrongMethodTypeException(_) => "java.lang.invoke.WrongMethodTypeException",
            Self::VerifyError(_) => "java.lang.VerifyError",
        }
    }

    /// Get the error message
    #[must_use]
    pub fn message(&self) -> String {
        self.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_abstract_method_error() {
        let error = JavaError::AbstractMethodError("foo".to_string());
        assert_eq!(error.class_name(), "java.lang.AbstractMethodError");
        assert_eq!(error.message(), "foo");
    }

    #[test]
    fn test_access_control_exception() {
        let error = JavaError::AccessControlException("foo".to_string());
        assert_eq!(error.class_name(), "java.security.AccessControlException");
        assert_eq!(error.message(), "foo");
    }

    #[test]
    fn test_arithmetic_exception() {
        let error = JavaError::ArithmeticException("division by zero".to_string());
        assert_eq!(error.class_name(), "java.lang.ArithmeticException");
        assert_eq!(error.message(), "division by zero");
    }

    #[test]
    fn test_array_index_out_of_bounds_exception() {
        let error = JavaError::ArrayIndexOutOfBoundsException {
            index: 5,
            length: 3,
        };
        assert_eq!(
            error.class_name(),
            "java.lang.ArrayIndexOutOfBoundsException"
        );
        assert_eq!(error.message(), "Index 5 out of bounds for length 3");
    }

    #[test]
    fn test_array_store_exception() {
        let error = JavaError::ArrayStoreException("java.lang.String".to_string());
        assert_eq!(error.class_name(), "java.lang.ArrayStoreException");
        assert_eq!(error.message(), "java.lang.String");
    }

    #[test]
    fn test_bind_exception() {
        let error = JavaError::BindException("Address already in use".to_string());
        assert_eq!(error.class_name(), "java.net.BindException");
        assert_eq!(error.message(), "Address already in use");
    }

    #[test]
    fn test_bootstrap_method_error() {
        let error = JavaError::BootstrapMethodError("foo".to_string());
        assert_eq!(error.class_name(), "java.lang.BootstrapMethodError");
        assert_eq!(error.message(), "foo");
    }

    #[test]
    fn test_class_cast_exception() {
        let error = JavaError::ClassCastException {
            source_class_name: "java.lang.String".to_string(),
            target_class_name: "java.lang.Integer".to_string(),
        };
        assert_eq!(error.class_name(), "java.lang.ClassCastException");
        assert_eq!(
            error.message(),
            "class java.lang.String cannot be cast to class java.lang.Integer"
        );
    }

    #[test]
    fn test_class_circularity_error() {
        let error = JavaError::ClassCircularityError("foo".to_string());
        assert_eq!(error.class_name(), "java.lang.ClassCircularityError");
        assert_eq!(error.message(), "foo");
    }

    #[test]
    fn test_class_format_error() {
        let error = JavaError::ClassFormatError("invalid class format".to_string());
        assert_eq!(error.class_name(), "java.lang.ClassFormatError");
        assert_eq!(error.message(), "invalid class format");
    }

    #[test]
    fn test_class_not_found_error() {
        let error = JavaError::ClassNotFoundException("foo".to_string());
        assert_eq!(error.class_name(), "java.lang.ClassNotFoundException");
        assert_eq!(error.message(), "foo");
    }

    #[test]
    fn test_clone_not_supported_exception() {
        let error = JavaError::CloneNotSupportedException("foo".to_string());
        assert_eq!(error.class_name(), "java.lang.CloneNotSupportedException");
        assert_eq!(error.message(), "foo");
    }

    #[test]
    fn test_connect_exception() {
        let error = JavaError::ConnectException("Connection refused".to_string());
        assert_eq!(error.class_name(), "java.net.ConnectException");
        assert_eq!(error.message(), "Connection refused");
    }

    #[test]
    fn test_connection_reset_exception() {
        let error = JavaError::ConnectionResetException("Connection reset".to_string());
        assert_eq!(error.class_name(), "sun.net.ConnectionResetException");
        assert_eq!(error.message(), "Connection reset");
    }

    #[test]
    fn test_exception_in_initializer_error() {
        let error = JavaError::ExceptionInInitializerError("initialization failed".to_string());
        assert_eq!(error.class_name(), "java.lang.ExceptionInInitializerError");
        assert_eq!(error.message(), "initialization failed");
    }

    #[test]
    fn test_file_not_found_exception() {
        let error = JavaError::FileNotFoundException("foo".to_string());
        assert_eq!(error.class_name(), "java.io.FileNotFoundException");
        assert_eq!(error.message(), "foo");
    }

    #[test]
    fn test_illegal_access_error() {
        let error = JavaError::IllegalAccessError("foo".to_string());
        assert_eq!(error.class_name(), "java.lang.IllegalAccessError");
        assert_eq!(error.message(), "foo");
    }

    #[test]
    fn test_illegal_access_exception() {
        let error = JavaError::IllegalAccessException(
            "class Test cannot access a member of class Foo with modifiers \"private\"".to_string(),
        );
        assert_eq!(error.class_name(), "java.lang.IllegalAccessException");
        assert_eq!(
            error.message(),
            "class Test cannot access a member of class Foo with modifiers \"private\""
        );
    }

    #[test]
    fn test_inaccessible_object_exception() {
        let error =
            JavaError::InaccessibleObjectException("Unable to access private field".to_string());
        assert_eq!(
            error.class_name(),
            "java.lang.reflect.InaccessibleObjectException"
        );
        assert_eq!(error.message(), "Unable to access private field");
    }

    #[test]
    fn test_illegal_monitor_state_exception() {
        let error =
            JavaError::IllegalMonitorStateException("Unable to release monitor".to_string());
        assert_eq!(error.class_name(), "java.lang.IllegalMonitorStateException");
        assert_eq!(error.message(), "Unable to release monitor");
    }

    #[test]
    fn test_illegal_argument_exception() {
        let error = JavaError::IllegalArgumentException("invalid argument".to_string());
        assert_eq!(error.class_name(), "java.lang.IllegalArgumentException");
        assert_eq!(error.message(), "invalid argument");
    }

    #[test]
    fn test_out_of_memory_error() {
        let error = JavaError::OutOfMemoryError("native allocation failed".to_string());
        assert_eq!(error.class_name(), "java.lang.OutOfMemoryError");
        assert_eq!(error.message(), "native allocation failed");
    }

    #[test]
    fn test_index_out_of_bounds_exception() {
        let error = JavaError::IndexOutOfBoundsException { index: 5, size: 3 };
        assert_eq!(error.class_name(), "java.lang.IndexOutOfBoundsException");
        assert_eq!(error.message(), "Index: 5, Size 3");
    }

    #[test]
    fn test_interrupted_exception() {
        let error = JavaError::InterruptedException("Thread was interrupted".to_string());
        assert_eq!(error.class_name(), "java.lang.InterruptedException");
        assert_eq!(error.message(), "Thread was interrupted");
    }

    #[test]
    fn test_incompatible_class_change_error() {
        let error = JavaError::IncompatibleClassChangeError("foo".to_string());
        assert_eq!(error.class_name(), "java.lang.IncompatibleClassChangeError");
        assert_eq!(error.message(), "foo");
    }

    #[test]
    fn test_instantiation_error() {
        let error = JavaError::InstantiationError("AbstractTarget".to_string());
        assert_eq!(error.class_name(), "java.lang.InstantiationError");
        assert_eq!(error.message(), "AbstractTarget");
    }

    #[test]
    fn test_io_exception() {
        let error = JavaError::IoException("foo".to_string());
        assert_eq!(error.class_name(), "java.io.IOException");
        assert_eq!(error.message(), "foo");
    }

    #[test]
    fn test_no_route_to_host_exception() {
        let error = JavaError::NoRouteToHostException("No route to host".to_string());
        assert_eq!(error.class_name(), "java.net.NoRouteToHostException");
        assert_eq!(error.message(), "No route to host");
    }

    #[test]
    fn test_port_unreachable_exception() {
        let error = JavaError::PortUnreachableException("Port unreachable".to_string());
        assert_eq!(error.class_name(), "java.net.PortUnreachableException");
        assert_eq!(error.message(), "Port unreachable");
    }

    #[test]
    fn test_no_class_def_found_error() {
        let error = JavaError::NoClassDefFoundError("java.lang.String".to_string());
        assert_eq!(error.class_name(), "java.lang.NoClassDefFoundError");
        assert_eq!(error.message(), "java.lang.String");
    }

    #[test]
    fn test_no_such_field_error() {
        let error = JavaError::NoSuchFieldError("foo".to_string());
        assert_eq!(error.class_name(), "java.lang.NoSuchFieldError");
        assert_eq!(error.message(), "foo");
    }

    #[test]
    fn test_no_such_method_error() {
        let error = JavaError::NoSuchMethodError("foo".to_string());
        assert_eq!(error.class_name(), "java.lang.NoSuchMethodError");
        assert_eq!(error.message(), "foo");
    }

    #[test]
    fn test_negative_array_size_exception() {
        let error = JavaError::NegativeArraySizeException("-1".to_string());
        assert_eq!(error.class_name(), "java.lang.NegativeArraySizeException");
        assert_eq!(error.message(), "-1");
    }

    #[test]
    fn test_null_pointer_exception() {
        let error = JavaError::NullPointerException(Some("null".to_string()));
        assert_eq!(error.class_name(), "java.lang.NullPointerException");
        assert_eq!(error.message(), "null");
    }

    #[test]
    fn test_protocol_exception() {
        let error = JavaError::ProtocolException("Protocol error".to_string());
        assert_eq!(error.class_name(), "java.net.ProtocolException");
        assert_eq!(error.message(), "Protocol error");
    }

    #[test]
    fn test_runtime_exception() {
        let error = JavaError::RuntimeException("foo".to_string());
        assert_eq!(error.class_name(), "java.lang.RuntimeException");
        assert_eq!(error.message(), "foo");
    }

    #[test]
    fn test_socket_exception() {
        let error = JavaError::SocketException("Connection reset".to_string());
        assert_eq!(error.class_name(), "java.net.SocketException");
        assert_eq!(error.message(), "Connection reset");
    }

    #[test]
    fn test_socket_timeout_exception() {
        let error = JavaError::SocketTimeoutException("Read timed out".to_string());
        assert_eq!(error.class_name(), "java.net.SocketTimeoutException");
        assert_eq!(error.message(), "Read timed out");
    }

    #[test]
    fn test_stack_overflow_error() {
        let error = JavaError::StackOverflowError("foo".to_string());
        assert_eq!(error.class_name(), "java.lang.StackOverflowError");
        assert_eq!(error.message(), "foo");
    }

    #[test]
    fn test_sync_failed_exception() {
        let error = JavaError::SyncFailedException("sync failed".to_string());
        assert_eq!(error.class_name(), "java.io.SyncFailedException");
        assert_eq!(error.message(), "sync failed");
    }

    #[test]
    fn test_unsatisfied_link_error() {
        let error = JavaError::UnsatisfiedLinkError("foo".to_string());
        assert_eq!(error.class_name(), "java.lang.UnsatisfiedLinkError");
        assert_eq!(error.message(), "foo");
    }

    #[test]
    fn test_unsupported_operation_exception() {
        let error = JavaError::UnsupportedOperationException("foo".to_string());
        assert_eq!(
            error.class_name(),
            "java.lang.UnsupportedOperationException"
        );
        assert_eq!(error.message(), "foo");
    }

    #[test]
    fn test_verify_error() {
        let error = JavaError::VerifyError("Invalid bytecode".to_string());
        assert_eq!(error.class_name(), "java.lang.VerifyError");
        assert_eq!(error.message(), "Invalid bytecode");
    }

    #[test]
    fn test_additional_java_error_class_names() {
        let cases = [
            (
                JavaError::HeadlessException("no display".to_string()),
                "java.awt.HeadlessException",
            ),
            (
                JavaError::IllegalClassFormatException("bad class".to_string()),
                "java.lang.instrument.IllegalClassFormatException",
            ),
            (
                JavaError::LinkageError("link".to_string()),
                "java.lang.LinkageError",
            ),
            (JavaError::AwtError("awt".to_string()), "java.awt.AWTError"),
            (
                JavaError::SecurityException("denied".to_string()),
                "java.lang.SecurityException",
            ),
            (
                JavaError::UnmodifiableClassException("unmod".to_string()),
                "java.lang.instrument.UnmodifiableClassException",
            ),
            (
                JavaError::UnsupportedClassVersionError("ver".to_string()),
                "java.lang.UnsupportedClassVersionError",
            ),
            (
                JavaError::UnknownHostException("host".to_string()),
                "java.net.UnknownHostException",
            ),
            (
                JavaError::WrongMethodTypeException("wmt".to_string()),
                "java.lang.invoke.WrongMethodTypeException",
            ),
            (
                JavaError::AccessControlException("denied".to_string()),
                "java.security.AccessControlException",
            ),
            (
                JavaError::InaccessibleObjectException("inaccessible".to_string()),
                "java.lang.reflect.InaccessibleObjectException",
            ),
            (
                JavaError::NoRouteToHostException("no route".to_string()),
                "java.net.NoRouteToHostException",
            ),
            (
                JavaError::PortUnreachableException("unreachable".to_string()),
                "java.net.PortUnreachableException",
            ),
            (
                JavaError::InterruptedIoException("interrupted".to_string()),
                "java.io.InterruptedIOException",
            ),
            (
                JavaError::ProtocolException("protocol".to_string()),
                "java.net.ProtocolException",
            ),
            (
                JavaError::SyncFailedException("sync".to_string()),
                "java.io.SyncFailedException",
            ),
            (
                JavaError::IllegalStateException("state".to_string()),
                "java.lang.IllegalStateException",
            ),
            (
                JavaError::ConnectionResetException("reset".to_string()),
                "sun.net.ConnectionResetException",
            ),
        ];
        for (err, expected) in cases {
            assert_eq!(err.class_name(), expected);
            assert_ne!(err.message(), "");
        }
    }
}
