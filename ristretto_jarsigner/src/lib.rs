//! Java compliant `jarsigner` JAR signing and verification library.
//!
//! `ristretto_jarsigner` hosts `OpenJDK`'s `jarsigner` tool (`sun.security.tools.jarsigner.Main`)
//! inside the Ristretto virtual machine, providing both an embeddable async Rust API
//! ([`JarSigner`], [`SignOptions`], and [`VerifyOptions`]) and an `OpenJDK`-compatible `jarsigner`
//! CLI binary (enabled via the `cli` feature).
//!
//! # Examples
//!
//! ```rust,no_run
//! use ristretto_jarsigner::{JarSigner, JarSignerError, SignOptions, VerifyOptions};
//!
//! #[tokio::main]
//! async fn main() -> Result<(), JarSignerError> {
//!     let jarsigner = JarSigner::default().await?;
//!
//!     let sign = SignOptions::new("app.jar", "mykey")
//!         .keystore("keystore.p12")
//!         .store_pass("changeit")
//!         .signed_jar("app-signed.jar");
//!     jarsigner.sign(&sign).await?;
//!
//!     let verify = VerifyOptions::new("app-signed.jar")
//!         .keystore("keystore.p12")
//!         .store_pass("changeit")
//!         .strict(true)
//!         .alias("mykey");
//!     jarsigner.verify(&verify).await?;
//!
//!     jarsigner.shutdown().await?;
//!     Ok(())
//! }
//! ```

#![forbid(unsafe_code)]

mod error;
mod options;
mod runtime;
mod vm_options;

pub use error::{
    JarSignerError, STRICT_ALIAS_ERROR, STRICT_CERT_CHAIN_ERROR, STRICT_KEY_USAGE_ERROR,
    STRICT_TSA_CHAIN_ERROR, STRICT_UNSIGNED_ENTRY, STRICT_WARNING_MASK,
};
pub use options::{SignOptions, VerboseMode, VerifyOptions};
pub use ristretto_vm::{Configuration, ConfigurationBuilder};
pub use vm_options::{ParsedCliArguments, apply_vm_options, split_vm_options};

/// Return `true` if the given Java version string targets Java 8 (for example `"8"`, `"8u402"`, or
/// `"1.8.0_402"`).
#[must_use]
pub fn is_java_8_version(version: &str) -> bool {
    runtime::java_major_version(version) == Some(runtime::JAVA_8_MAJOR_VERSION)
}

use ristretto_vm::{Error as VmError, VM, Value};
use runtime::ConfigSnapshot;
use std::ffi::OsStr;
use std::fmt::{Debug, Formatter};
use std::sync::Arc;
use tokio::sync::Mutex;

const JARSIGNER_MAIN_CLASS: &str = "sun.security.tools.jarsigner.Main";
const RUN_METHOD_NAME: &str = "run";
const RUN_INT_DESCRIPTOR: &str = "([Ljava/lang/String;)I";
const RUN_INT_METHOD: &str = "run([Ljava/lang/String;)I";
const RUN_VOID_METHOD: &str = "run([Ljava/lang/String;)V";

/// An embedded `jarsigner` JAR signing and verification runner backed by [`VM`].
///
/// A single `JarSigner` instance can be reused across multiple [`Self::execute`], [`Self::sign`],
/// and [`Self::verify`] calls; calls on one instance are serialized automatically.
///
/// On Java 25+, `sun.security.tools.jarsigner.Main.run(String[])` returns an exit code directly
/// without calling `System.exit`. On Java 8 through Java 21, `Main.run(String[])` returns `void`
/// and may call `System.exit` for `-help`, `-version`, errors, or `-strict` warnings; `JarSigner`
/// captures `VmError::Exit(code)` cleanly without terminating the host process and transparently
/// reinitializes the underlying VM on any subsequent call.
///
/// Call [`Self::shutdown`] when finished to wait for non-daemon Java threads and release the
/// underlying VM cleanly before the surrounding Tokio runtime exits.
pub struct JarSigner {
    vm: Mutex<Arc<VM>>,
    java_version: String,
    java_major_version: u16,
    config_snapshot: ConfigSnapshot,
}

impl JarSigner {
    /// Create a `jarsigner` instance with the supplied VM [`Configuration`].
    ///
    /// On Java 8 runtimes, `lib/tools.jar` is automatically prepended to the bootstrap class path
    /// so `sun.security.tools.jarsigner.Main` is available.
    ///
    /// # Errors
    ///
    /// Returns [`JarSignerError::Vm`] if the underlying JVM or Java 8 `tools.jar` cannot be
    /// initialized.
    pub async fn new(mut configuration: Configuration) -> Result<Self, JarSignerError> {
        if let Some(tools_jar) = runtime::java8_tools_jar(&configuration).await? {
            configuration.prepend_bootstrap_class_path(tools_jar);
        }
        let config_snapshot = ConfigSnapshot::capture(&configuration);
        let vm = VM::new(configuration).await?;
        let java_version = vm.java_version().to_string();
        let java_major_version = vm.java_major_version();
        Ok(Self {
            vm: Mutex::new(vm),
            java_version,
            java_major_version,
            config_snapshot,
        })
    }

    /// Create a `jarsigner` instance with the default VM configuration.
    ///
    /// # Errors
    ///
    /// Returns [`JarSignerError::Vm`] if the default configuration or JVM cannot be initialized.
    pub async fn default() -> Result<Self, JarSignerError> {
        let configuration = ConfigurationBuilder::new().build()?;
        Self::new(configuration).await
    }

    /// Return the full Java runtime version string hosted by this instance.
    #[must_use]
    pub fn java_version(&self) -> &str {
        &self.java_version
    }

    /// Return the Java major feature release hosted by this instance.
    #[must_use]
    pub fn java_major_version(&self) -> u16 {
        self.java_major_version
    }

    /// Shut down the `jarsigner` instance and release its VM.
    ///
    /// Waits for non-daemon Java threads and cancels daemon threads so the VM heap is reclaimed
    /// cleanly before dropping.
    ///
    /// # Errors
    ///
    /// Returns [`JarSignerError::Vm`] if waiting for non-daemon threads fails.
    pub async fn shutdown(self) -> Result<(), JarSignerError> {
        let vm = self.vm.into_inner();
        vm.wait_for_non_daemon_threads().await?;
        Ok(())
    }

    /// Invoke `jarsigner` with raw command-line arguments.
    ///
    /// Calls on a single `JarSigner` instance are serialized and run on the caller's current Tokio
    /// runtime. Instantiates a fresh `sun.security.tools.jarsigner.Main` per invocation so state
    /// never leaks between calls.
    ///
    /// # Errors
    ///
    /// Returns a typed [`JarSignerError`] for every nonzero `jarsigner` exit status or VM failure.
    pub async fn execute<S>(&self, arguments: &[S]) -> Result<(), JarSignerError>
    where
        S: AsRef<OsStr> + Debug,
    {
        let mut vm_guard = self.vm.lock().await;
        if vm_guard.exit_code().is_some() {
            let _ = vm_guard.wait_for_non_daemon_threads().await;
            let configuration = self.config_snapshot.rebuild()?;
            *vm_guard = VM::new(configuration).await?;
        }
        let vm = Arc::clone(&vm_guard);

        let main_class = vm.class(JARSIGNER_MAIN_CLASS).await?;
        let run_returns_int = main_class
            .method(RUN_METHOD_NAME, RUN_INT_DESCRIPTOR)
            .is_some();

        let main_instance = vm.object(JARSIGNER_MAIN_CLASS, "", &[] as &[Value]).await?;
        let java_arguments = vm.to_string_array(arguments).await?;

        let exit_code = if run_returns_int {
            match vm
                .try_invoke(
                    JARSIGNER_MAIN_CLASS,
                    RUN_INT_METHOD,
                    &[main_instance, java_arguments],
                )
                .await
            {
                Ok(result) => result.as_i32().map_err(VmError::from)?,
                Err(VmError::Exit(code)) => code,
                Err(error) => return Err(JarSignerError::Vm(error)),
            }
        } else {
            match vm
                .invoke(
                    JARSIGNER_MAIN_CLASS,
                    RUN_VOID_METHOD,
                    &[main_instance, java_arguments],
                )
                .await
            {
                Ok(_) => 0,
                Err(VmError::Exit(code)) => code,
                Err(error) => return Err(JarSignerError::Vm(error)),
            }
        };

        JarSignerError::from_exit_code(exit_code)
    }

    /// Sign a JAR archive using typed [`SignOptions`].
    ///
    /// # Errors
    ///
    /// Returns a typed [`JarSignerError`] for any signing failure, `-strict` warning error, or VM
    /// failure.
    pub async fn sign(&self, options: &SignOptions) -> Result<(), JarSignerError> {
        let arguments = options.to_arguments();
        self.execute(&arguments).await
    }

    /// Verify a signed JAR archive using typed [`VerifyOptions`].
    ///
    /// # Errors
    ///
    /// Returns a typed [`JarSignerError`] for any verification failure, `-strict` warning error,
    /// or VM failure.
    pub async fn verify(&self, options: &VerifyOptions) -> Result<(), JarSignerError> {
        let arguments = options.to_arguments();
        self.execute(&arguments).await
    }
}

impl Debug for JarSigner {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JarSigner")
            .field("java_version", &self.java_version)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod unit_tests {
    use super::*;

    #[test]
    fn test_is_java_8_version() {
        assert!(is_java_8_version("8"));
        assert!(is_java_8_version("8u402"));
        assert!(is_java_8_version("1.8.0_402"));
        assert!(!is_java_8_version("11"));
        assert!(!is_java_8_version("17.0.21"));
        assert!(!is_java_8_version("21"));
        assert!(!is_java_8_version("25.0.5"));
        assert!(!is_java_8_version("invalid"));
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use super::*;

    #[tokio::test(flavor = "current_thread")]
    #[expect(
        clippy::panic_in_result_fn,
        reason = "test asserts jarsigner VM cleanup"
    )]
    async fn test_shutdown_releases_vm() -> Result<(), JarSignerError> {
        let configuration = ConfigurationBuilder::new().interpreted(true).build()?;
        let jarsigner = JarSigner::new(configuration).await?;
        assert!(format!("{jarsigner:?}").contains("JarSigner"));
        assert_ne!(jarsigner.java_version(), "");
        jarsigner.execute(&["-version"]).await?;
        let vm = {
            let guard = jarsigner.vm.lock().await;
            Arc::downgrade(&guard)
        };
        jarsigner.shutdown().await?;
        assert!(vm.upgrade().is_none(), "jarsigner VM survived shutdown");
        Ok(())
    }

    #[tokio::test(flavor = "current_thread")]
    #[expect(
        clippy::panic_in_result_fn,
        reason = "test asserts JarSigner::default initializes and runs"
    )]
    async fn test_default_creates_instance() -> Result<(), JarSignerError> {
        let jarsigner = JarSigner::default().await?;
        assert_ne!(jarsigner.java_version(), "");
        assert!(jarsigner.java_major_version() >= 8);
        jarsigner.execute(&["-version"]).await?;
        jarsigner.shutdown().await?;
        Ok(())
    }
}
