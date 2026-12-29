//! Java compliant `keytool` key and certificate management library.
//!
//! `ristretto_keytool` hosts `OpenJDK`'s `keytool` (`sun.security.tools.keytool.Main`) inside the
//! Ristretto virtual machine, providing both an embeddable async Rust API ([`KeyTool`] and
//! [`KeyToolOptions`]) and an `OpenJDK`-compatible `keytool` CLI binary (enabled via the `cli`
//! feature).
//!
//! # Examples
//!
//! ```rust,no_run
//! use ristretto_keytool::{KeyTool, KeyToolError, KeyToolOptions};
//!
//! #[tokio::main]
//! async fn main() -> Result<(), KeyToolError> {
//!     let keytool = KeyTool::default().await?;
//!     let options = KeyToolOptions::genkeypair()
//!         .alias("server")
//!         .keyalg("RSA")
//!         .keysize(2048)
//!         .dname("CN=example.com, O=Example")
//!         .keystore("keystore.p12")
//!         .storetype("PKCS12")
//!         .storepass("changeit")
//!         .validity(365);
//!     keytool.execute_with_options(&options).await?;
//!     keytool.shutdown().await?;
//!     Ok(())
//! }
//! ```

#![forbid(unsafe_code)]

mod error;
mod options;
mod runtime;
mod vm_options;

pub use error::KeyToolError;
pub use options::{KeyToolCommand, KeyToolOptions};
pub use ristretto_vm::{Configuration, ConfigurationBuilder};
pub use vm_options::{ParsedCliArguments, apply_vm_options, split_vm_options};

/// Return `true` if the given Java version string targets Java 8 (for example `"8"`, `"8u402"`, or
/// `"1.8.0_402"`).
#[must_use]
pub fn is_java_8_version(version: &str) -> bool {
    runtime::java_major_version(version) == Some(runtime::JAVA_8_MAJOR_VERSION)
}

use ristretto_vm::{Error as VmError, VM, Value};
use std::ffi::OsStr;
use std::fmt::{Debug, Formatter};
use std::sync::Arc;
use tokio::sync::Mutex;

const KEYTOOL_MAIN_CLASS: &str = "sun.security.tools.keytool.Main";
const KEYTOOL_MAIN_METHOD: &str = "main([Ljava/lang/String;)V";
const KEYTOOL_RUN_NAME: &str = "run";
const KEYTOOL_RUN_INT_DESCRIPTOR: &str = "([Ljava/lang/String;Ljava/io/PrintStream;)I";
const KEYTOOL_RUN_INT_METHOD: &str = "run([Ljava/lang/String;Ljava/io/PrintStream;)I";

/// An embedded `keytool` key and certificate management runner backed by [`VM`].
///
/// Calls on a single `KeyTool` instance are serialized automatically. On Java 22 and later (such
/// as the default Java 25 runtime), `KeyTool` invokes `sun.security.tools.keytool.Main.run`
/// directly and receives an integer status code without calling `System.exit`, so a single
/// `KeyTool` instance can be reused across any number of successful or failing invocations. On
/// Java 8 through 21, `sun.security.tools.keytool.Main` calls `System.exit(1)` on error; `KeyTool`
/// intercepts that exit cleanly as [`KeyToolError::Error`] without terminating the host process.
///
/// Call [`Self::shutdown`] when finished to wait for non-daemon Java threads and release the
/// underlying VM cleanly before the surrounding Tokio runtime exits.
pub struct KeyTool {
    vm: Arc<VM>,
    execute_lock: Mutex<()>,
}

impl KeyTool {
    /// Create a `keytool` instance with the supplied VM [`Configuration`].
    ///
    /// # Errors
    ///
    /// Returns [`KeyToolError::Vm`] if the underlying JVM cannot be initialized.
    pub async fn new(configuration: Configuration) -> Result<Self, KeyToolError> {
        let vm = VM::new(configuration).await?;
        Ok(Self {
            vm,
            execute_lock: Mutex::new(()),
        })
    }

    /// Create a `keytool` instance with the default VM configuration.
    ///
    /// # Errors
    ///
    /// Returns [`KeyToolError::Vm`] if the default configuration or JVM cannot be initialized.
    pub async fn default() -> Result<Self, KeyToolError> {
        let configuration = ConfigurationBuilder::new().build()?;
        Self::new(configuration).await
    }

    /// Return the full Java runtime version string hosted by this instance.
    #[must_use]
    pub fn java_version(&self) -> &str {
        self.vm.java_version()
    }

    /// Return the Java major feature release hosted by this instance.
    #[must_use]
    pub fn java_major_version(&self) -> u16 {
        self.vm.java_major_version()
    }

    /// Shut down the `keytool` instance and release its VM.
    ///
    /// Waits for non-daemon Java threads and cancels daemon threads so the VM heap is reclaimed
    /// cleanly before dropping.
    ///
    /// # Errors
    ///
    /// Returns [`KeyToolError::Vm`] if waiting for non-daemon threads fails.
    pub async fn shutdown(self) -> Result<(), KeyToolError> {
        self.vm.wait_for_non_daemon_threads().await?;
        Ok(())
    }

    /// Invoke `keytool` with raw command-line arguments.
    ///
    /// Calls on a single `KeyTool` instance are serialized and run on the caller's current Tokio
    /// runtime. When the active JDK exposes `sun.security.tools.keytool.Main.run(String[],
    /// PrintStream) -> int` (Java 22+), it is invoked directly to avoid `System.exit` and keep the
    /// VM reusable after errors; on earlier JDKs (Java 8–21), `sun.security.tools.keytool.Main.main`
    /// is invoked and `System.exit` status codes are captured via [`VmError::Exit`].
    ///
    /// # Errors
    ///
    /// Returns a typed [`KeyToolError`] for every nonzero `keytool` exit status or VM failure.
    pub async fn execute<S>(&self, arguments: &[S]) -> Result<(), KeyToolError>
    where
        S: AsRef<OsStr> + Debug,
    {
        let _guard = self.execute_lock.lock().await;
        let java_arguments = self.vm.to_string_array(arguments).await?;
        let main_class = self.vm.class(KEYTOOL_MAIN_CLASS).await?;

        let has_int_run = main_class
            .method(KEYTOOL_RUN_NAME, KEYTOOL_RUN_INT_DESCRIPTOR)
            .is_some();

        let outcome = if has_int_run {
            let instance = self
                .vm
                .object(KEYTOOL_MAIN_CLASS, "", &[] as &[Value])
                .await?;
            let system_class = self.vm.class("java.lang.System").await?;
            let system_out = system_class.static_value("out").map_err(VmError::from)?;
            match self
                .vm
                .try_invoke(
                    KEYTOOL_MAIN_CLASS,
                    KEYTOOL_RUN_INT_METHOD,
                    &[instance, java_arguments, system_out],
                )
                .await
            {
                Ok(result) => {
                    let exit_code = result.as_i32().map_err(VmError::from)?;
                    KeyToolError::from_exit_code(exit_code)
                }
                Err(error) => self.handle_invocation_error(error).await,
            }
        } else {
            match self
                .vm
                .invoke(
                    KEYTOOL_MAIN_CLASS,
                    KEYTOOL_MAIN_METHOD,
                    std::slice::from_ref(&java_arguments),
                )
                .await
            {
                Ok(_) => Ok(()),
                Err(error) => self.handle_invocation_error(error).await,
            }
        };

        self.flush_standard_streams().await;
        outcome
    }

    /// Invoke `keytool` using a typed [`KeyToolOptions`] configuration.
    ///
    /// # Errors
    ///
    /// Returns a typed [`KeyToolError`] for every nonzero `keytool` exit status or VM failure.
    pub async fn execute_with_options(&self, options: &KeyToolOptions) -> Result<(), KeyToolError> {
        let arguments = options.to_arguments();
        self.execute(&arguments).await
    }

    async fn handle_invocation_error(&self, error: VmError) -> Result<(), KeyToolError> {
        match error {
            VmError::Exit(exit_code) => KeyToolError::from_exit_code(exit_code),
            VmError::Throwable(throwable) => {
                if self.dispatch_uncaught_exception(&throwable).await {
                    Err(KeyToolError::Error)
                } else {
                    Err(KeyToolError::Vm(VmError::Throwable(throwable)))
                }
            }
            other => Err(KeyToolError::Vm(other)),
        }
    }

    async fn dispatch_uncaught_exception(&self, throwable: &Value) -> bool {
        let Ok(thread) = self
            .vm
            .try_invoke(
                "java/lang/Thread",
                "currentThread()Ljava/lang/Thread;",
                &[] as &[Value],
            )
            .await
        else {
            return false;
        };
        self.vm
            .invoke(
                "java/lang/Thread",
                "dispatchUncaughtException(Ljava/lang/Throwable;)V",
                &[thread, throwable.clone()],
            )
            .await
            .is_ok()
    }

    async fn flush_standard_streams(&self) {
        let Ok(system_class) = self.vm.class("java.lang.System").await else {
            return;
        };
        for field in ["out", "err"] {
            if let Ok(stream) = system_class.static_value(field)
                && !stream.is_null()
            {
                let _ = self
                    .vm
                    .invoke("java.io.PrintStream", "flush()V", &[stream])
                    .await;
            }
        }
    }
}

impl Debug for KeyTool {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KeyTool")
            .field("java_version", &self.vm.java_version())
            .finish_non_exhaustive()
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use super::*;

    #[test]
    fn test_is_java_8_version() {
        assert!(is_java_8_version("8"));
        assert!(is_java_8_version("8u402"));
        assert!(is_java_8_version("1.8.0_402"));
        assert!(!is_java_8_version("11.0.33.0.10"));
        assert!(!is_java_8_version("25.0.5.0.10"));
        assert!(!is_java_8_version("*"));
    }

    #[tokio::test(flavor = "current_thread")]
    #[expect(clippy::panic_in_result_fn, reason = "test asserts keytool VM cleanup")]
    async fn test_shutdown_releases_vm() -> Result<(), KeyToolError> {
        let configuration = ConfigurationBuilder::new().interpreted(true).build()?;
        let keytool = KeyTool::new(configuration).await?;
        assert!(format!("{keytool:?}").contains("KeyTool"));
        keytool.execute(&["-version"]).await?;
        let vm = Arc::downgrade(&keytool.vm);
        keytool.shutdown().await?;
        assert!(vm.upgrade().is_none(), "keytool VM survived shutdown");
        Ok(())
    }

    #[tokio::test(flavor = "current_thread")]
    #[expect(
        clippy::panic_in_result_fn,
        reason = "test asserts KeyTool::default, debug, error handling, and stream flushing"
    )]
    async fn test_default_and_invocation_error_handling() -> Result<(), KeyToolError> {
        let keytool = KeyTool::default().await?;
        assert!(format!("{keytool:?}").contains("KeyTool"));
        assert_ne!(keytool.java_version(), "");
        assert!(keytool.java_major_version() >= 8);

        assert!(
            keytool
                .handle_invocation_error(VmError::Exit(0))
                .await
                .is_ok()
        );
        assert!(matches!(
            keytool.handle_invocation_error(VmError::Exit(2)).await,
            Err(KeyToolError::UnknownExitCode(2))
        ));
        assert!(matches!(
            keytool
                .handle_invocation_error(VmError::InternalError("boom".to_string()))
                .await,
            Err(KeyToolError::Vm(VmError::InternalError(_)))
        ));
        // Dispatching a null Throwable triggers a NullPointerException inside Java, so
        // dispatch_uncaught_exception returns false and the original Throwable error is preserved.
        assert!(matches!(
            keytool
                .handle_invocation_error(VmError::Throwable(Value::Object(None)))
                .await,
            Err(KeyToolError::Vm(VmError::Throwable(_)))
        ));

        // Exercise the null-stream branch in flush_standard_streams and restore System.err.
        let system_class = keytool.vm.class("java.lang.System").await?;
        let original_err = system_class.static_value("err").map_err(VmError::from)?;
        let _ = keytool
            .vm
            .invoke(
                "java.lang.System",
                "setErr(Ljava/io/PrintStream;)V",
                &[Value::Object(None)],
            )
            .await?;
        keytool.flush_standard_streams().await;
        let _ = keytool
            .vm
            .invoke(
                "java.lang.System",
                "setErr(Ljava/io/PrintStream;)V",
                &[original_err],
            )
            .await?;

        keytool.shutdown().await?;
        Ok(())
    }
}
