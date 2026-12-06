use ristretto_vm::Error as VmError;

/// An error reported while running `keytool`.
///
/// Exit codes match `OpenJDK`'s `sun.security.tools.keytool.Main` process status values:
/// - `0`: success
/// - `1`: tool, command-line, or keystore/certificate error
#[derive(Debug, thiserror::Error)]
pub enum KeyToolError {
    /// `keytool` completed with an error (exit code `1`).
    #[error("keytool reported an error")]
    Error,
    /// `keytool` returned a non-standard nonzero exit code.
    #[error("unknown keytool exit code: {0}")]
    UnknownExitCode(i32),
    /// An invalid `-J` VM launcher option was supplied.
    #[error("{0}")]
    InvalidVmOption(String),
    /// The embedded JVM or supporting infrastructure failed.
    #[error(transparent)]
    Vm(#[from] VmError),
}

impl KeyToolError {
    /// Return the standard `OpenJDK` `keytool` process exit code for this error.
    #[must_use]
    pub fn exit_code(&self) -> i32 {
        match self {
            Self::UnknownExitCode(code) | Self::Vm(VmError::Exit(code)) => *code,
            Self::Error | Self::InvalidVmOption(_) | Self::Vm(_) => 1,
        }
    }

    /// Map an `OpenJDK` `keytool` integer exit status to `Ok(())` or a typed [`KeyToolError`].
    ///
    /// # Errors
    ///
    /// Returns a [`KeyToolError`] variant corresponding to any nonzero exit code.
    pub fn from_exit_code(exit_code: i32) -> Result<(), Self> {
        match exit_code {
            0 => Ok(()),
            1 => Err(Self::Error),
            code => Err(Self::UnknownExitCode(code)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_exit_codes() {
        assert_eq!(1, KeyToolError::Error.exit_code());
        assert_eq!(1, KeyToolError::InvalidVmOption("bad".into()).exit_code());
        assert_eq!(
            1,
            KeyToolError::Vm(VmError::InternalError("boom".into())).exit_code()
        );
        assert_eq!(7, KeyToolError::Vm(VmError::Exit(7)).exit_code());
        assert_eq!(42, KeyToolError::UnknownExitCode(42).exit_code());
    }

    #[test]
    fn test_from_exit_code() {
        assert!(KeyToolError::from_exit_code(0).is_ok());
        assert!(matches!(
            KeyToolError::from_exit_code(1),
            Err(KeyToolError::Error)
        ));
        assert!(matches!(
            KeyToolError::from_exit_code(2),
            Err(KeyToolError::UnknownExitCode(2))
        ));
        assert!(matches!(
            KeyToolError::from_exit_code(99),
            Err(KeyToolError::UnknownExitCode(99))
        ));
    }
}
