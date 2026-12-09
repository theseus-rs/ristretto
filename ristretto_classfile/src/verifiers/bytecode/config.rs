//! # Verifier Configuration
//!
//! This module provides configuration options for the bytecode verifier.
//!
//! # Configuration Options
//!
//! - [`VerifyMode`]: Controls which classes are verified
//! - [`VerifierConfig`]: Main configuration struct with all options
//!
//! # Example
//!
//! ```rust,ignore
//! use ristretto_classfile::verifiers::bytecode::config::{VerifierConfig, VerifyMode};
//!
//! let config = VerifierConfig::default()
//!     .with_verify_mode(VerifyMode::All)
//!     .with_verbose(true);
//! ```
//!
//! # References
//!
//! - [JVM Tool Interface: Verification](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.10)

use crate::JAVA_6;
use std::fmt;

use bitflags::bitflags;

bitflags! {
    /// Boolean options for the verifier configuration.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
    pub struct VerifierFlags: u8 {
        /// Enable verbose verification output.
        const VERBOSE = 0b0000_0001;
        /// Enable tracing of all verification steps.
        const TRACE = 0b0000_0010;
        /// Request result caching from integrations that supply a verification cache.
        const CACHE_RESULTS = 0b0000_0100;
        /// Allow JSR/RET instructions.
        const ALLOW_JSR_RET = 0b0000_1000;
        /// Retained for compatibility; exception handler type checking is always enforced.
        const STRICT_EXCEPTION_HANDLERS = 0b0001_0000;
        /// Defer validation of reflection-only attributes (`MethodParameters`, annotations,
        /// type annotations, array `NestHost` descriptors) to runtime reflection per JVMS §4.8.
        const DEFER_REFLECTION_ATTRIBUTES = 0b0010_0000;
    }
}

/// Verification mode controlling which classes are verified.
///
/// This corresponds to the `-Xverify` JVM options:
/// - `-Xverify:all` - Verify all classes
/// - `-Xverify:remote` - Verify only classes loaded from network (default)
/// - `-Xverify:none` - Skip verification entirely
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VerifyMode {
    /// Verify all classes.
    ///
    /// This is the most strict mode and should be used for development
    /// and when loading untrusted code.
    All,

    /// Verify only remote/untrusted classes (default).
    ///
    /// Classes from the bootstrap classpath are not verified.
    /// This is the default JVM behavior.
    #[default]
    Remote,

    /// Skip verification entirely.
    ///
    /// **WARNING**: This is dangerous and should only be used for
    /// performance testing or with fully trusted code.
    None,
}

impl fmt::Display for VerifyMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::All => write!(f, "all"),
            Self::Remote => write!(f, "remote"),
            Self::None => write!(f, "none"),
        }
    }
}

/// Strategy for handling classes without `StackMapTable`.
///
/// Type checking is mandatory for class files version 50.0 and above.
/// Only version 50.0 may fall back to inference after type checking fails.
/// These preferences never relax the requirements for later versions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FallbackStrategy {
    /// Enforce stack-map type checking, with the permitted version 50.0 fallback.
    ///
    /// This is the recommended mode for production.
    #[default]
    Strict,

    /// Allow the version 50.0 fast path to request inference for incomplete stack maps.
    ///
    /// This provides compatibility with bytecode instrumentation tools
    /// that may not properly update `StackMapTable`.
    FallbackToInference,

    /// Prefer type inference for legacy classes below version 50.0.
    ///
    /// Retained for compatibility. Version 50.0 and later always attempt type checking
    /// first; only version 50.0 may subsequently fall back to inference.
    AlwaysInference,
}

impl fmt::Display for FallbackStrategy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Strict => write!(f, "strict"),
            Self::FallbackToInference => write!(f, "fallback"),
            Self::AlwaysInference => write!(f, "inference"),
        }
    }
}

/// Main verifier configuration.
///
/// This struct controls all aspects of bytecode verification behavior.
///
/// # Example
///
/// ```rust,ignore
/// use ristretto_classfile::verifiers::bytecode::config::VerifierConfig;
///
/// // Default configuration (recommended)
/// let config = VerifierConfig::default();
///
/// // Strict configuration for untrusted code
/// let strict = VerifierConfig::strict();
///
/// // Permissive configuration for compatibility
/// let permissive = VerifierConfig::permissive();
/// ```
#[derive(Debug, Clone)]
pub struct VerifierConfig {
    /// Which classes to verify.
    pub verify_mode: VerifyMode,

    /// How to handle missing/invalid `StackMapTable`.
    pub fallback_strategy: FallbackStrategy,

    /// Boolean flags for verification options.
    pub flags: VerifierFlags,

    /// Maximum type inference iterations per instruction.
    ///
    /// Prevents infinite loops in malformed bytecode.
    /// Default is 1000.
    pub max_inference_iterations: usize,

    /// Historical stack-map threshold, retained for source compatibility.
    ///
    /// The specification fixes the type-checking threshold at version 50.0.
    /// Changing this field no longer overrides that requirement.
    pub stackmap_required_version: u16,
}

impl Default for VerifierConfig {
    fn default() -> Self {
        Self {
            verify_mode: VerifyMode::default(),
            fallback_strategy: FallbackStrategy::default(),
            flags: VerifierFlags::STRICT_EXCEPTION_HANDLERS | VerifierFlags::ALLOW_JSR_RET,
            max_inference_iterations: 1000,
            stackmap_required_version: JAVA_6.major(),
        }
    }
}

impl VerifierConfig {
    /// Creates a new configuration with default settings.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a strict configuration suitable for untrusted code.
    ///
    /// - Verifies all classes
    /// - Inference fallback only for version 50.0
    /// - Strict exception handler checking
    #[must_use]
    pub fn strict() -> Self {
        Self {
            verify_mode: VerifyMode::All,
            fallback_strategy: FallbackStrategy::Strict,
            flags: VerifierFlags::STRICT_EXCEPTION_HANDLERS | VerifierFlags::ALLOW_JSR_RET,
            ..Default::default()
        }
    }

    /// Creates a permissive configuration for maximum compatibility.
    ///
    /// - Requests inference fallback for incomplete version 50.0 stack maps
    /// - Enforces exception handler checking
    /// - Allows JSR/RET for old bytecode
    #[must_use]
    pub fn permissive() -> Self {
        Self {
            fallback_strategy: FallbackStrategy::FallbackToInference,
            flags: VerifierFlags::ALLOW_JSR_RET,
            ..Default::default()
        }
    }

    /// Sets the verification mode.
    #[must_use]
    pub const fn with_verify_mode(mut self, mode: VerifyMode) -> Self {
        self.verify_mode = mode;
        self
    }

    /// Sets the fallback strategy.
    #[must_use]
    pub const fn with_fallback_strategy(mut self, strategy: FallbackStrategy) -> Self {
        self.fallback_strategy = strategy;
        self
    }

    /// Enables or disables verbose output.
    #[must_use]
    pub fn with_verbose(mut self, verbose: bool) -> Self {
        self.flags.set(VerifierFlags::VERBOSE, verbose);
        self
    }

    /// Enables or disables detailed tracing.
    #[must_use]
    pub fn with_trace(mut self, trace: bool) -> Self {
        self.flags.set(VerifierFlags::TRACE, trace);
        self
    }

    /// Sets the maximum inference iterations.
    #[must_use]
    pub const fn with_max_inference_iterations(mut self, max: usize) -> Self {
        self.max_inference_iterations = max;
        self
    }

    /// Enables or disables result caching.
    #[must_use]
    pub fn with_cache_results(mut self, cache: bool) -> Self {
        self.flags.set(VerifierFlags::CACHE_RESULTS, cache);
        self
    }

    /// Enables or disables deferring reflection-only attribute validation to runtime reflection.
    #[must_use]
    pub fn with_deferred_reflection_attributes(mut self, defer: bool) -> Self {
        self.flags
            .set(VerifierFlags::DEFER_REFLECTION_ATTRIBUTES, defer);
        self
    }

    /// Returns whether reflection-only attribute validation is deferred to runtime reflection.
    #[must_use]
    pub const fn defer_reflection_attributes(&self) -> bool {
        self.flags
            .contains(VerifierFlags::DEFER_REFLECTION_ATTRIBUTES)
    }

    /// Returns whether verbose output is enabled.
    #[must_use]
    pub const fn verbose(&self) -> bool {
        self.flags.contains(VerifierFlags::VERBOSE)
    }

    /// Returns whether tracing is enabled.
    #[must_use]
    pub const fn trace(&self) -> bool {
        self.flags.contains(VerifierFlags::TRACE)
    }

    /// Checks if verification should be performed for the given context.
    ///
    /// # Arguments
    ///
    /// * `is_trusted` - Whether the class is from a trusted source
    #[must_use]
    pub const fn should_verify(&self, is_trusted: bool) -> bool {
        match self.verify_mode {
            VerifyMode::All => true,
            VerifyMode::Remote => !is_trusted,
            VerifyMode::None => false,
        }
    }

    /// Checks if `StackMapTable` is required for the given class file version.
    #[must_use]
    pub const fn requires_stackmap(&self, major_version: u16) -> bool {
        major_version >= JAVA_6.major()
    }

    /// Returns the legacy inference preference; it cannot override version rules.
    #[must_use]
    pub const fn use_inference(&self) -> bool {
        matches!(self.fallback_strategy, FallbackStrategy::AlwaysInference)
    }

    /// Returns the fallback preference; the verifier additionally restricts fallback to 50.0.
    #[must_use]
    pub const fn allows_inference_fallback(&self) -> bool {
        matches!(
            self.fallback_strategy,
            FallbackStrategy::FallbackToInference | FallbackStrategy::AlwaysInference
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{JAVA_5, JAVA_8, JAVA_21};

    #[test]
    fn test_default_config() {
        let config = VerifierConfig::default();
        assert_eq!(config.verify_mode, VerifyMode::Remote);
        assert_eq!(config.fallback_strategy, FallbackStrategy::Strict);
        assert!(!config.verbose());
        assert!(!config.trace());
    }

    #[test]
    fn test_strict_config() {
        let config = VerifierConfig::strict();
        assert_eq!(config.verify_mode, VerifyMode::All);
        assert_eq!(config.fallback_strategy, FallbackStrategy::Strict);
        assert!(
            config
                .flags
                .contains(VerifierFlags::STRICT_EXCEPTION_HANDLERS)
        );
    }

    #[test]
    fn test_permissive_config() {
        let config = VerifierConfig::permissive();
        assert_eq!(
            config.fallback_strategy,
            FallbackStrategy::FallbackToInference
        );
        assert!(
            !config
                .flags
                .contains(VerifierFlags::STRICT_EXCEPTION_HANDLERS)
        );
        assert!(config.flags.contains(VerifierFlags::ALLOW_JSR_RET));
    }

    #[test]
    fn test_should_verify() {
        let all = VerifierConfig::new().with_verify_mode(VerifyMode::All);
        assert!(all.should_verify(true));
        assert!(all.should_verify(false));

        let remote = VerifierConfig::new().with_verify_mode(VerifyMode::Remote);
        assert!(!remote.should_verify(true));
        assert!(remote.should_verify(false));

        let none = VerifierConfig::new().with_verify_mode(VerifyMode::None);
        assert!(!none.should_verify(true));
        assert!(!none.should_verify(false));
    }

    #[test]
    fn test_requires_stackmap() {
        let config = VerifierConfig::default();
        assert!(!config.requires_stackmap(JAVA_5.major()));
        assert!(config.requires_stackmap(JAVA_6.major()));
        assert!(config.requires_stackmap(JAVA_8.major()));
        assert!(config.requires_stackmap(JAVA_21.major()));
    }

    #[test]
    fn test_display_values() {
        assert_eq!("all", VerifyMode::All.to_string());
        assert_eq!("remote", VerifyMode::Remote.to_string());
        assert_eq!("none", VerifyMode::None.to_string());
        assert_eq!("strict", FallbackStrategy::Strict.to_string());
        assert_eq!(
            "fallback",
            FallbackStrategy::FallbackToInference.to_string()
        );
        assert_eq!("inference", FallbackStrategy::AlwaysInference.to_string());
    }

    #[test]
    fn test_builder_flags_and_inference_modes() {
        let config = VerifierConfig::new()
            .with_fallback_strategy(FallbackStrategy::AlwaysInference)
            .with_verbose(true)
            .with_trace(true)
            .with_cache_results(true)
            .with_max_inference_iterations(17);

        assert!(config.verbose());
        assert!(config.trace());
        assert!(config.flags.contains(VerifierFlags::CACHE_RESULTS));
        assert_eq!(17, config.max_inference_iterations);
        assert!(config.use_inference());
        assert!(config.allows_inference_fallback());

        let fallback =
            VerifierConfig::new().with_fallback_strategy(FallbackStrategy::FallbackToInference);
        assert!(!fallback.use_inference());
        assert!(fallback.allows_inference_fallback());

        let strict = VerifierConfig::new().with_fallback_strategy(FallbackStrategy::Strict);
        assert!(!strict.use_inference());
        assert!(!strict.allows_inference_fallback());

        let disabled = config
            .with_verbose(false)
            .with_trace(false)
            .with_cache_results(false);
        assert!(!disabled.verbose());
        assert!(!disabled.trace());
        assert!(!disabled.flags.contains(VerifierFlags::CACHE_RESULTS));
    }
}
