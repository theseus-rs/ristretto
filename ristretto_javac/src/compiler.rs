use crate::bridge::{
    BRIDGE_CLASS, BRIDGE_COMPILE_METHOD, parse_bridge_result, register_bridge_classes,
    validate_memory_arguments,
};
use crate::runtime::java8_tools_jar;
use crate::{
    CompiledClasses, CompilerBuilder, Configuration, ConfigurationBuilder, Error, JavaSource,
    Result, VM,
};
use ristretto_vm::Error as VmError;
use std::ffi::OsStr;
use std::fmt::{Debug, Formatter};
use std::sync::Arc;
use tokio::sync::Mutex;

const JAVAC_MAIN_CLASS: &str = "com.sun.tools.javac.Main";
const JAVAC_COMPILE_METHOD: &str = "compile([Ljava/lang/String;)I";

/// An embedded Java compiler backed by [`VM`].
///
/// Call [`Self::shutdown`] when finished to stop Java daemon threads and release the VM
/// before the surrounding Tokio runtime exits.
pub struct Compiler {
    vm: Arc<VM>,
    compile_lock: Mutex<()>,
}

impl Compiler {
    /// Return a fluent [`CompilerBuilder`] for configuring and initializing a [`Compiler`].
    #[must_use]
    pub fn builder() -> CompilerBuilder {
        CompilerBuilder::new()
    }

    /// Create a compiler with the supplied VM [`Configuration`].
    ///
    /// # Errors
    ///
    /// Returns an error if the compiler VM or its embedded bridge classes cannot be initialized.
    pub async fn new(mut configuration: Configuration) -> Result<Self> {
        if let Some(tools_jar) = java8_tools_jar(&configuration).await? {
            configuration.prepend_bootstrap_class_path(tools_jar);
        }
        let vm = VM::new(configuration).await?;
        register_bridge_classes(&vm).await?;
        Ok(Self {
            vm,
            compile_lock: Mutex::new(()),
        })
    }

    /// Create a compiler with the default VM configuration.
    ///
    /// # Errors
    ///
    /// Returns an error if the default configuration or compiler VM cannot be initialized.
    pub async fn default() -> Result<Self> {
        let configuration = ConfigurationBuilder::new().build()?;
        Self::new(configuration).await
    }

    /// Return a reference to the underlying [`VM`] hosting `javac`.
    #[must_use]
    pub fn vm(&self) -> &Arc<VM> {
        &self.vm
    }

    /// Shut down the compiler and release its VM.
    ///
    /// Waits for non-daemon Java threads and cancels daemon threads, which can otherwise
    /// keep the compiler's heap alive after the compiler is dropped.
    ///
    /// # Errors
    ///
    /// Returns an error if waiting for the VM's threads fails.
    pub async fn shutdown(self) -> Result<()> {
        self.vm.wait_for_non_daemon_threads().await?;
        Ok(())
    }

    /// Compile Java files using `javac` command-line arguments.
    ///
    /// Calls on one compiler are serialized and run on the caller's current Tokio runtime.
    ///
    /// # Errors
    ///
    /// Returns a typed [`Error`] for every nonzero `javac` status or VM failure.
    pub async fn compile<S>(&self, arguments: &[S]) -> Result<()>
    where
        S: AsRef<OsStr> + Debug,
    {
        let _guard = self.compile_lock.lock().await;
        let arguments = self.vm.to_object(arguments).await?;
        let result = self
            .vm
            .try_invoke(
                JAVAC_MAIN_CLASS,
                JAVAC_COMPILE_METHOD,
                std::slice::from_ref(&arguments),
            )
            .await?;
        let exit_code = result.as_i32().map_err(VmError::from)?;
        Error::from_exit_code(exit_code)
    }

    /// Compile one Java source from memory with default compiler options.
    ///
    /// # Errors
    ///
    /// Returns an error if the source does not compile or the compiler cannot be invoked.
    pub async fn compile_source<N, S>(&self, class_name: N, source: S) -> Result<CompiledClasses>
    where
        N: AsRef<str>,
        S: AsRef<str>,
    {
        self.compile_source_with_options(class_name, source, &[] as &[&str])
            .await
    }

    /// Compile one Java source from memory with compiler options.
    ///
    /// File-output options such as `-d`, `-s`, and `-h` are rejected because generated artifacts
    /// remain in memory.
    ///
    /// # Errors
    ///
    /// Returns an error if the arguments are invalid, the source does not compile, or the
    /// compiler cannot be invoked.
    pub async fn compile_source_with_options<N, S, O>(
        &self,
        class_name: N,
        source: S,
        options: &[O],
    ) -> Result<CompiledClasses>
    where
        N: AsRef<str>,
        S: AsRef<str>,
        O: AsRef<OsStr> + Debug,
    {
        let source = JavaSource::new(class_name.as_ref(), source.as_ref());
        self.compile_sources(std::slice::from_ref(&source), options)
            .await
    }

    /// Compile mutually dependent Java sources entirely in memory.
    ///
    /// File-output options such as `-d`, `-s`, and `-h` are rejected because generated artifacts
    /// remain in memory.
    ///
    /// # Errors
    ///
    /// Returns an error if the arguments are invalid, a source does not compile, or the compiler
    /// cannot be invoked.
    pub async fn compile_sources<O>(
        &self,
        sources: &[JavaSource],
        options: &[O],
    ) -> Result<CompiledClasses>
    where
        O: AsRef<OsStr> + Debug,
    {
        validate_memory_arguments(sources, options)?;
        let _guard = self.compile_lock.lock().await;

        let class_names = sources
            .iter()
            .map(|source| source.class_name.as_str())
            .collect::<Vec<_>>();
        let source_text = sources
            .iter()
            .map(|source| source.source.as_str())
            .collect::<Vec<_>>();
        let class_names = self.vm.to_object(class_names.as_slice()).await?;
        let source_text = self.vm.to_object(source_text.as_slice()).await?;
        let options = self.vm.to_object(options).await?;
        let result = self
            .vm
            .try_invoke(
                BRIDGE_CLASS,
                BRIDGE_COMPILE_METHOD,
                &[class_names, source_text, options],
            )
            .await?;
        parse_bridge_result(&result)
    }
}

impl Debug for Compiler {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Compiler").finish_non_exhaustive()
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use super::*;

    #[tokio::test(flavor = "current_thread")]
    #[expect(
        clippy::panic_in_result_fn,
        reason = "test asserts compiler VM cleanup"
    )]
    async fn test_shutdown_releases_compiler_vm() -> Result<()> {
        for interpreted in [true, false] {
            let compiler = Compiler::builder().interpreted(interpreted).build().await?;
            compiler
                .compile_source("Shutdown", "public class Shutdown {}")
                .await?;
            let vm = Arc::downgrade(compiler.vm());
            compiler.shutdown().await?;
            assert!(vm.upgrade().is_none(), "compiler VM survived shutdown");
        }
        Ok(())
    }
}
