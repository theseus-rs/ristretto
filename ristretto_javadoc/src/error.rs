use ristretto_vm::Error as VmError;

/// An error reported while running `javadoc`.
///
/// Exit codes match `OpenJDK`'s `jdk.javadoc.internal.tool.Main.Result` status values:
/// - `0`: success (`OK`)
/// - `1`: documentation or tool error (`ERROR`)
/// - `2`: command-line usage error (`CMDERR`)
/// - `3`: unrecoverable system or VM error (`SYSERR`)
/// - `4`: abnormal termination (`ABNORMAL`)
#[derive(Debug, thiserror::Error)]
pub enum JavadocError {
    /// Documentation generation completed with one or more errors (exit code `1`).
    #[error("javadoc reported errors")]
    Error,
    /// Invalid command-line arguments were supplied to `javadoc` (exit code `2`).
    #[error("invalid javadoc command-line arguments")]
    CommandError,
    /// An unrecoverable `javadoc` system error occurred (exit code `3`).
    #[error("javadoc system error")]
    SystemError,
    /// `javadoc` terminated abnormally (exit code `4`).
    #[error("javadoc terminated abnormally")]
    AbnormalTermination,
    /// `javadoc` returned an exit code not defined by `OpenJDK` `javadoc`.
    #[error("unknown javadoc exit code: {0}")]
    UnknownExitCode(i32),
    /// An invalid `-J` VM launcher option was supplied.
    #[error("{0}")]
    InvalidVmOption(String),
    /// The embedded JVM or supporting infrastructure failed.
    #[error(transparent)]
    Vm(#[from] VmError),
}

impl JavadocError {
    /// Return the standard `OpenJDK` `javadoc` process exit code for this error.
    #[must_use]
    pub fn exit_code(&self) -> i32 {
        match self {
            Self::Error | Self::InvalidVmOption(_) => 1,
            Self::CommandError => 2,
            Self::SystemError | Self::Vm(_) => 3,
            Self::AbnormalTermination => 4,
            Self::UnknownExitCode(code) => *code,
        }
    }

    /// Map an `OpenJDK` `javadoc` integer exit status to `Ok(())` or a typed [`JavadocError`].
    ///
    /// # Errors
    ///
    /// Returns a [`JavadocError`] variant corresponding to any nonzero exit code.
    pub fn from_exit_code(exit_code: i32) -> Result<(), Self> {
        match exit_code {
            0 => Ok(()),
            1 => Err(Self::Error),
            2 => Err(Self::CommandError),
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
    fn test_exit_codes() {
        assert_eq!(1, JavadocError::Error.exit_code());
        assert_eq!(1, JavadocError::InvalidVmOption("bad".into()).exit_code());
        assert_eq!(2, JavadocError::CommandError.exit_code());
        assert_eq!(3, JavadocError::SystemError.exit_code());
        assert_eq!(
            3,
            JavadocError::Vm(VmError::InternalError("boom".into())).exit_code()
        );
        assert_eq!(4, JavadocError::AbnormalTermination.exit_code());
        assert_eq!(42, JavadocError::UnknownExitCode(42).exit_code());
    }

    #[test]
    fn test_from_exit_code() {
        assert!(JavadocError::from_exit_code(0).is_ok());
        assert!(matches!(
            JavadocError::from_exit_code(1),
            Err(JavadocError::Error)
        ));
        assert!(matches!(
            JavadocError::from_exit_code(2),
            Err(JavadocError::CommandError)
        ));
        assert!(matches!(
            JavadocError::from_exit_code(3),
            Err(JavadocError::SystemError)
        ));
        assert!(matches!(
            JavadocError::from_exit_code(4),
            Err(JavadocError::AbnormalTermination)
        ));
        assert!(matches!(
            JavadocError::from_exit_code(99),
            Err(JavadocError::UnknownExitCode(99))
        ));
    }
}
