//! Java compliant `javadoc` API documentation generator library.
//!
//! `ristretto_javadoc` hosts `OpenJDK`'s `javadoc` tool inside the Ristretto virtual machine,
//! providing both an embeddable async Rust API ([`Javadoc`] and [`JavadocOptions`]) and an
//! `OpenJDK`-compatible `javadoc` CLI binary (enabled via the `cli` feature).
//!
//! # Examples
//!
//! ```rust,no_run
//! use ristretto_javadoc::{Javadoc, JavadocError, JavadocOptions, Visibility};
//!
//! #[tokio::main]
//! async fn main() -> Result<(), JavadocError> {
//!     let javadoc = Javadoc::default().await?;
//!     let options = JavadocOptions::new()
//!         .output_directory("docs/api")
//!         .visibility(Visibility::Public)
//!         .doc_title("My Library")
//!         .source_file("HelloWorld.java");
//!     javadoc.generate_with_options(&options).await?;
//!     javadoc.shutdown().await?;
//!     Ok(())
//! }
//! ```

#![forbid(unsafe_code)]

mod error;
mod options;
mod runtime;
mod vm_options;

pub use error::JavadocError;
pub use options::{JavadocOptions, Visibility};
pub use ristretto_vm::{Configuration, ConfigurationBuilder};
pub use vm_options::{ParsedCliArguments, apply_vm_options, split_vm_options};

/// Return `true` if the given Java version string targets Java 8 (for example `"8"`, `"8u402"`, or
/// `"1.8.0_402"`).
#[must_use]
pub fn is_java_8_version(version: &str) -> bool {
    runtime::java_major_version(version) == Some(runtime::JAVA_8_MAJOR_VERSION)
}

use ristretto_vm::{Error as VmError, VM};
use std::ffi::OsStr;
use std::fmt::{Debug, Formatter};
use std::sync::Arc;
use tokio::sync::Mutex;

const JAVA_8_JAVADOC_MAIN_CLASS: &str = "com.sun.tools.javadoc.Main";
const JAVADOC_MAIN_CLASS: &str = "jdk.javadoc.internal.tool.Main";
const JAVADOC_EXECUTE_METHOD: &str = "execute([Ljava/lang/String;)I";

/// An embedded `javadoc` documentation generator backed by [`VM`].
///
/// A single `Javadoc` instance can be reused across multiple [`Self::generate`] or
/// [`Self::generate_with_options`] calls; calls on one instance are serialized automatically.
///
/// Call [`Self::shutdown`] when finished to wait for non-daemon Java threads and release the
/// underlying VM cleanly before the surrounding Tokio runtime exits.
pub struct Javadoc {
    vm: Arc<VM>,
    generate_lock: Mutex<()>,
}

impl Javadoc {
    /// Create a `javadoc` instance with the supplied VM [`Configuration`].
    ///
    /// On Java 8 runtimes, `lib/tools.jar` is automatically prepended to the bootstrap class path
    /// so `com.sun.tools.javadoc.Main` is available.
    ///
    /// # Errors
    ///
    /// Returns [`JavadocError::Vm`] if the underlying JVM or Java 8 `tools.jar` cannot be
    /// initialized.
    pub async fn new(mut configuration: Configuration) -> Result<Self, JavadocError> {
        if let Some(tools_jar) = runtime::java8_tools_jar(&configuration).await? {
            configuration.prepend_bootstrap_class_path(tools_jar);
        }
        let vm = VM::new(configuration).await?;
        Ok(Self {
            vm,
            generate_lock: Mutex::new(()),
        })
    }

    /// Create a `javadoc` instance with the default VM configuration.
    ///
    /// # Errors
    ///
    /// Returns [`JavadocError::Vm`] if the default configuration or JVM cannot be initialized.
    pub async fn default() -> Result<Self, JavadocError> {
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

    /// Shut down the `javadoc` instance and release its VM.
    ///
    /// Waits for non-daemon Java threads and cancels daemon threads so the VM heap is reclaimed
    /// cleanly before dropping.
    ///
    /// # Errors
    ///
    /// Returns [`JavadocError::Vm`] if waiting for non-daemon threads fails.
    pub async fn shutdown(self) -> Result<(), JavadocError> {
        self.vm.wait_for_non_daemon_threads().await?;
        Ok(())
    }

    /// Invoke `javadoc` with raw command-line arguments.
    ///
    /// Calls on a single `Javadoc` instance are serialized and run on the caller's current Tokio
    /// runtime. On Java 9+, this invokes `jdk.javadoc.internal.tool.Main.execute(String...)`; on
    /// Java 8, it invokes `com.sun.tools.javadoc.Main.execute(String...)`.
    ///
    /// # Errors
    ///
    /// Returns a typed [`JavadocError`] for every nonzero `javadoc` exit status or VM failure.
    pub async fn generate<S>(&self, arguments: &[S]) -> Result<(), JavadocError>
    where
        S: AsRef<OsStr> + Debug,
    {
        let _guard = self.generate_lock.lock().await;
        let main_class = if self.vm.java_major_version() <= runtime::JAVA_8_MAJOR_VERSION {
            JAVA_8_JAVADOC_MAIN_CLASS
        } else {
            JAVADOC_MAIN_CLASS
        };
        let java_arguments = self.vm.to_string_array(arguments).await?;
        let result = self
            .vm
            .try_invoke(
                main_class,
                JAVADOC_EXECUTE_METHOD,
                std::slice::from_ref(&java_arguments),
            )
            .await?;
        let exit_code = result.as_i32().map_err(VmError::from)?;
        JavadocError::from_exit_code(exit_code)
    }

    /// Invoke `javadoc` using a typed [`JavadocOptions`] configuration.
    ///
    /// # Errors
    ///
    /// Returns a typed [`JavadocError`] for every nonzero `javadoc` exit status or VM failure.
    pub async fn generate_with_options(
        &self,
        options: &JavadocOptions,
    ) -> Result<(), JavadocError> {
        let arguments = options.to_arguments();
        self.generate(&arguments).await
    }
}

impl Debug for Javadoc {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Javadoc")
            .field("java_version", &self.vm.java_version())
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
        assert!(!is_java_8_version("25.0.5"));
        assert!(!is_java_8_version("invalid"));
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use super::*;

    #[tokio::test(flavor = "current_thread")]
    #[expect(clippy::panic_in_result_fn, reason = "test asserts javadoc VM cleanup")]
    async fn test_shutdown_releases_vm() -> Result<(), JavadocError> {
        let configuration = ConfigurationBuilder::new().interpreted(true).build()?;
        let javadoc = Javadoc::new(configuration).await?;
        assert!(format!("{javadoc:?}").contains("Javadoc"));
        assert_ne!(javadoc.java_version(), "");
        javadoc.generate(&["--version"]).await?;
        let vm = Arc::downgrade(&javadoc.vm);
        javadoc.shutdown().await?;
        assert!(vm.upgrade().is_none(), "javadoc VM survived shutdown");
        Ok(())
    }

    #[tokio::test(flavor = "current_thread")]
    #[expect(
        clippy::panic_in_result_fn,
        reason = "test asserts Javadoc::default initializes and runs"
    )]
    async fn test_default_creates_instance() -> Result<(), JavadocError> {
        let javadoc = Javadoc::default().await?;
        assert!(format!("{javadoc:?}").contains("Javadoc"));
        assert_ne!(javadoc.java_version(), "");
        assert!(javadoc.java_major_version() >= 8);
        javadoc.generate(&["--version"]).await?;
        javadoc.shutdown().await?;
        Ok(())
    }
}
