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
    /// The compiler VM or supporting infrastructure failed.
    #[error(transparent)]
    Vm(#[from] ristretto_vm::Error),
}

impl Error {
    /// Return the standard `javac` process exit code for this error.
    #[must_use]
    pub fn exit_code(&self) -> i32 {
        match self {
            Self::CompilationFailed => 1,
            Self::InvalidArguments => 2,
            Self::SystemError | Self::Vm(_) => 3,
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
        assert_eq!(4, Error::AbnormalTermination.exit_code());
        assert_eq!(17, Error::UnknownExitCode(17).exit_code());
    }
}
