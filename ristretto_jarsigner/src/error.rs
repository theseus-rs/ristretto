use ristretto_vm::Error as VmError;

/// Strict-mode exit code bit indicating a certificate chain, validity, self-signed certificate,
/// or disabled algorithm warning (`0x04`).
pub const STRICT_CERT_CHAIN_ERROR: i32 = 4;

/// Strict-mode exit code bit indicating a bad key usage, extended key usage, or Netscape
/// certificate type warning (`0x08`).
pub const STRICT_KEY_USAGE_ERROR: i32 = 8;

/// Strict-mode exit code bit indicating unsigned entries in the JAR archive (`0x10`).
pub const STRICT_UNSIGNED_ENTRY: i32 = 16;

/// Strict-mode exit code bit indicating entries not signed by the specified alias(es) or an alias
/// not present in the keystore (`0x20`).
pub const STRICT_ALIAS_ERROR: i32 = 32;

/// Strict-mode exit code bit indicating a Timestamping Authority (TSA) certificate chain
/// validation failure (`0x40`).
pub const STRICT_TSA_CHAIN_ERROR: i32 = 64;

/// Bitmask covering all `OpenJDK` `jarsigner -strict` warning exit code flags (`0x7c`).
pub const STRICT_WARNING_MASK: i32 = STRICT_CERT_CHAIN_ERROR
    | STRICT_KEY_USAGE_ERROR
    | STRICT_UNSIGNED_ENTRY
    | STRICT_ALIAS_ERROR
    | STRICT_TSA_CHAIN_ERROR;

/// An error reported while running `jarsigner`.
///
/// Exit codes match `OpenJDK`'s `sun.security.tools.jarsigner.Main` status values:
/// - `0`: success
/// - `1`: signing or verification failure, invalid command-line arguments, keystore error, or
///   security exception (for example, a tampered JAR digest)
/// - Bitwise OR of [`STRICT_CERT_CHAIN_ERROR`] (`4`), [`STRICT_KEY_USAGE_ERROR`] (`8`),
///   [`STRICT_UNSIGNED_ENTRY`] (`16`), [`STRICT_ALIAS_ERROR`] (`32`), and
///   [`STRICT_TSA_CHAIN_ERROR`] (`64`): warning(s) promoted to errors under `-strict`
#[derive(Debug, thiserror::Error)]
pub enum JarSignerError {
    /// `jarsigner` failed (exit code `1`), such as invalid arguments, keystore failure, I/O error,
    /// or JAR signature/digest verification failure.
    #[error("jarsigner operation failed")]
    Failed,
    /// `jarsigner -strict` promoted one or more signer/verification warnings to an error bitmask.
    #[error("jarsigner strict warning error (exit code {0})")]
    StrictWarning(i32),
    /// `jarsigner` returned an exit code not defined by `OpenJDK` `jarsigner`.
    #[error("unknown jarsigner exit code: {0}")]
    UnknownExitCode(i32),
    /// An invalid `-J` VM launcher option was supplied.
    #[error("{0}")]
    InvalidVmOption(String),
    /// The embedded JVM or supporting infrastructure failed.
    #[error(transparent)]
    Vm(#[from] VmError),
}

impl JarSignerError {
    /// Return the standard `OpenJDK` `jarsigner` process exit code for this error.
    #[must_use]
    pub fn exit_code(&self) -> i32 {
        match self {
            Self::Failed | Self::InvalidVmOption(_) | Self::Vm(_) => 1,
            Self::StrictWarning(code) | Self::UnknownExitCode(code) => *code,
        }
    }

    /// Return the `-strict` warning bitmask if this error is [`Self::StrictWarning`].
    #[must_use]
    pub fn strict_warning_mask(&self) -> Option<i32> {
        match self {
            Self::StrictWarning(mask) => Some(*mask),
            _ => None,
        }
    }

    /// Return `true` if this error is [`Self::StrictWarning`] and includes all bits in `flag`.
    #[must_use]
    pub fn has_strict_warning(&self, flag: i32) -> bool {
        self.strict_warning_mask()
            .is_some_and(|mask| flag != 0 && (mask & flag) == flag)
    }

    /// Map an `OpenJDK` `jarsigner` integer exit status to `Ok(())` or a typed [`JarSignerError`].
    ///
    /// # Errors
    ///
    /// Returns a [`JarSignerError`] variant corresponding to any nonzero exit code.
    pub fn from_exit_code(exit_code: i32) -> Result<(), Self> {
        match exit_code {
            0 => Ok(()),
            1 => Err(Self::Failed),
            code if code > 0 && (code & !STRICT_WARNING_MASK) == 0 => {
                Err(Self::StrictWarning(code))
            }
            code => Err(Self::UnknownExitCode(code)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_exit_codes() {
        assert_eq!(1, JarSignerError::Failed.exit_code());
        assert_eq!(1, JarSignerError::InvalidVmOption("bad".into()).exit_code());
        assert_eq!(
            1,
            JarSignerError::Vm(VmError::InternalError("boom".into())).exit_code()
        );
        assert_eq!(
            STRICT_CERT_CHAIN_ERROR,
            JarSignerError::StrictWarning(STRICT_CERT_CHAIN_ERROR).exit_code()
        );
        assert_eq!(
            STRICT_CERT_CHAIN_ERROR | STRICT_UNSIGNED_ENTRY,
            JarSignerError::StrictWarning(STRICT_CERT_CHAIN_ERROR | STRICT_UNSIGNED_ENTRY)
                .exit_code()
        );
        assert_eq!(99, JarSignerError::UnknownExitCode(99).exit_code());
    }

    #[test]
    fn test_from_exit_code() {
        assert!(JarSignerError::from_exit_code(0).is_ok());
        assert!(matches!(
            JarSignerError::from_exit_code(1),
            Err(JarSignerError::Failed)
        ));
        for code in [
            STRICT_CERT_CHAIN_ERROR,
            STRICT_KEY_USAGE_ERROR,
            STRICT_UNSIGNED_ENTRY,
            STRICT_ALIAS_ERROR,
            STRICT_TSA_CHAIN_ERROR,
            STRICT_CERT_CHAIN_ERROR | STRICT_UNSIGNED_ENTRY,
            STRICT_WARNING_MASK,
        ] {
            let err = JarSignerError::from_exit_code(code).expect_err("strict warning must fail");
            assert!(matches!(err, JarSignerError::StrictWarning(mask) if mask == code));
            assert_eq!(Some(code), err.strict_warning_mask());
        }
        assert!(matches!(
            JarSignerError::from_exit_code(2),
            Err(JarSignerError::UnknownExitCode(2))
        ));
        assert!(matches!(
            JarSignerError::from_exit_code(3),
            Err(JarSignerError::UnknownExitCode(3))
        ));
        assert!(matches!(
            JarSignerError::from_exit_code(128),
            Err(JarSignerError::UnknownExitCode(128))
        ));
        assert!(matches!(
            JarSignerError::from_exit_code(-1),
            Err(JarSignerError::UnknownExitCode(-1))
        ));
    }

    #[test]
    fn test_strict_warning_helpers() {
        let combined = JarSignerError::StrictWarning(STRICT_CERT_CHAIN_ERROR | STRICT_ALIAS_ERROR);
        assert!(combined.has_strict_warning(STRICT_CERT_CHAIN_ERROR));
        assert!(combined.has_strict_warning(STRICT_ALIAS_ERROR));
        assert!(!combined.has_strict_warning(STRICT_UNSIGNED_ENTRY));
        assert!(!combined.has_strict_warning(0));
        assert!(!JarSignerError::Failed.has_strict_warning(STRICT_CERT_CHAIN_ERROR));
        assert_eq!(None, JarSignerError::Failed.strict_warning_mask());
    }
}
