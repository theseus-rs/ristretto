/// Convenience result type for `ristretto_javac` operations.
pub type Result<T> = std::result::Result<T, Error>;

/// An error reported while running `javac`.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Java source did not compile successfully.
    #[error("Java compilation failed")]
    CompilationFailed,
    /// The supplied compiler arguments were invalid.
    #[error("invalid javac arguments")]
    InvalidArguments,
    /// An unrecoverable compiler system error occurred.
    #[error("javac system error")]
    SystemError,
    /// The compiler terminated abnormally.
    #[error("javac terminated abnormally")]
    AbnormalTermination,
    /// The compiler returned an exit code not defined by `javac`.
    #[error("unknown javac exit code: {0}")]
    UnknownExitCode(i32),
    /// A class loader or runtime resolution error occurred.
    #[error(transparent)]
    ClassLoader(#[from] ristretto_classloader::Error),
    /// An internal compiler infrastructure error occurred.
    #[error("{0}")]
    InternalError(String),
    /// The compiler VM or supporting infrastructure failed.
    #[cfg(feature = "openjdk")]
    #[error(transparent)]
    Vm(#[from] ristretto_vm::Error),
}

impl Error {
    pub(crate) fn internal(message: String) -> Self {
        Self::InternalError(message)
    }

    /// Return the standard `javac` process exit code for this error.
    #[must_use]
    pub fn exit_code(&self) -> i32 {
        match self {
            Self::CompilationFailed => 1,
            Self::InvalidArguments => 2,
            Self::SystemError | Self::ClassLoader(_) | Self::InternalError(_) => 3,
            #[cfg(feature = "openjdk")]
            Self::Vm(_) => 3,
            Self::AbnormalTermination => 4,
            Self::UnknownExitCode(code) => *code,
        }
    }

    pub(crate) fn from_exit_code(exit_code: i32) -> Result<()> {
        match exit_code {
            0 => Ok(()),
            1 => Err(Self::CompilationFailed),
            2 => Err(Self::InvalidArguments),
            3 => Err(Self::SystemError),
            4 => Err(Self::AbnormalTermination),
            code => Err(Self::UnknownExitCode(code)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_exit_codes() {
        assert_eq!(1, Error::CompilationFailed.exit_code());
        assert_eq!(2, Error::InvalidArguments.exit_code());
        assert_eq!(3, Error::SystemError.exit_code());
        let internal = Error::internal("boom".to_string());
        let loader = Error::from(ristretto_classloader::Error::FileNotFound(
            "missing".to_string(),
        ));
        assert_eq!(3, internal.exit_code());
        assert_eq!(3, loader.exit_code());
        assert!(matches!(internal, Error::InternalError(_)));
        assert!(matches!(loader, Error::ClassLoader(_)));
        #[cfg(feature = "openjdk")]
        {
            let vm = Error::from(ristretto_vm::Error::InternalError("vm boom".to_string()));
            assert_eq!(3, vm.exit_code());
            assert!(matches!(
                vm,
                Error::Vm(ristretto_vm::Error::InternalError(_))
            ));
        }
        assert_eq!(4, Error::AbnormalTermination.exit_code());
        assert_eq!(17, Error::UnknownExitCode(17).exit_code());
        assert!(Error::from_exit_code(0).is_ok());
        assert!(matches!(
            Error::from_exit_code(1),
            Err(Error::CompilationFailed)
        ));
        assert!(matches!(
            Error::from_exit_code(2),
            Err(Error::InvalidArguments)
        ));
        assert!(matches!(Error::from_exit_code(3), Err(Error::SystemError)));
        assert!(matches!(
            Error::from_exit_code(4),
            Err(Error::AbnormalTermination)
        ));
        assert!(matches!(
            Error::from_exit_code(99),
            Err(Error::UnknownExitCode(99))
        ));
    }
}
