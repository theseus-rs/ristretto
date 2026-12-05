//! Error types for `ristretto_jshell`.

use ristretto_vm::Error as VmError;

/// An error reported while configuring or running `jshell`.
#[derive(Debug, thiserror::Error)]
pub enum JShellError {
    /// `jshell` terminated with a non-zero exit code.
    #[error("jshell exited with code {exit_code}")]
    ExecutionFailed {
        /// The non-zero exit status returned by `JavaShellToolBuilder.start`.
        exit_code: i32,
    },
    /// Invalid arguments or `-J` VM options were supplied.
    #[error("invalid jshell arguments: {0}")]
    InvalidArguments(String),
    /// The underlying Ristretto VM or supporting infrastructure failed.
    #[error(transparent)]
    Vm(#[from] VmError),
}

impl JShellError {
    /// Return the process exit code associated with this error.
    #[must_use]
    pub fn exit_code(&self) -> i32 {
        match self {
            Self::ExecutionFailed { exit_code } => *exit_code,
            Self::InvalidArguments(_) | Self::Vm(_) => 1,
        }
    }

    /// Convert a `JavaShellToolBuilder.start` return code into a `Result`.
    ///
    /// # Errors
    ///
    /// Returns [`Self::ExecutionFailed`] when `exit_code` is non-zero.
    pub(crate) fn from_exit_code(exit_code: i32) -> Result<(), Self> {
        if exit_code == 0 {
            Ok(())
        } else {
            Err(Self::ExecutionFailed { exit_code })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_codes_are_preserved() {
        assert_eq!(1, JShellError::ExecutionFailed { exit_code: 1 }.exit_code());
        assert_eq!(
            42,
            JShellError::ExecutionFailed { exit_code: 42 }.exit_code()
        );
        assert_eq!(1, JShellError::InvalidArguments("bad".into()).exit_code());
        assert_eq!(
            1,
            JShellError::Vm(VmError::InternalError("boom".into())).exit_code()
        );
    }

    #[test]
    fn from_exit_code_maps_zero_and_nonzero() {
        assert!(JShellError::from_exit_code(0).is_ok());
        let err = JShellError::from_exit_code(7).expect_err("expected error");
        assert_eq!(7, err.exit_code());
        assert!(err.to_string().contains('7'));
    }
}
