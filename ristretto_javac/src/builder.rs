#[cfg(feature = "ristretto")]
use crate::{ColorMode, ErrorFormat};
use crate::{Compiler, CompilerBackend, Result};
#[cfg(feature = "openjdk")]
use crate::{Configuration, ConfigurationBuilder};
#[cfg(not(feature = "openjdk"))]
use std::collections::HashMap;
use std::fmt::{Debug, Formatter};
#[cfg(feature = "openjdk")]
use std::io::Read;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::Mutex;

/// Builder for creating a [`Compiler`] with a fluent interface.
///
/// Wraps the compiler backend (`Ristretto` pure-Rust compiler by default when enabled, or
/// `OpenJdk` hosted in `ristretto_vm::VM`), optional diagnostic formatting (`ErrorFormat::Classic`
/// or `ErrorFormat::Annotated` when the `ristretto` feature is enabled), and common JDK/VM settings
/// (`java_home`, `java_version`, `interpreted`, standard I/O streams, and system properties).
pub struct CompilerBuilder {
    #[cfg(feature = "openjdk")]
    configuration_builder: ConfigurationBuilder,
    #[cfg(feature = "openjdk")]
    configuration: Option<Configuration>,
    #[cfg(not(feature = "openjdk"))]
    java_home: Option<PathBuf>,
    #[cfg(not(feature = "openjdk"))]
    java_version: Option<String>,
    #[cfg(not(feature = "openjdk"))]
    stdout: Arc<Mutex<dyn Write + Send + Sync>>,
    #[cfg(not(feature = "openjdk"))]
    stderr: Arc<Mutex<dyn Write + Send + Sync>>,
    #[cfg(not(feature = "openjdk"))]
    system_properties: HashMap<String, String>,
    backend: CompilerBackend,
    #[cfg(feature = "ristretto")]
    error_format: ErrorFormat,
    #[cfg(feature = "ristretto")]
    color_mode: ColorMode,
}

impl Debug for CompilerBuilder {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        let mut s = f.debug_struct("CompilerBuilder");
        #[cfg(feature = "openjdk")]
        {
            s.field("configuration_builder", &self.configuration_builder)
                .field("configuration", &self.configuration);
        }
        #[cfg(not(feature = "openjdk"))]
        {
            s.field("java_home", &self.java_home)
                .field("java_version", &self.java_version)
                .field("system_properties", &self.system_properties);
        }
        s.field("backend", &self.backend);
        #[cfg(feature = "ristretto")]
        {
            s.field("error_format", &self.error_format)
                .field("color_mode", &self.color_mode);
        }
        s.finish_non_exhaustive()
    }
}

#[cfg_attr(
    all(feature = "openjdk", not(feature = "ristretto")),
    expect(
        clippy::derivable_impls,
        reason = "Default initializes non-Default stream and diagnostic fields in other feature configurations"
    )
)]
impl Default for CompilerBuilder {
    fn default() -> Self {
        Self {
            #[cfg(feature = "openjdk")]
            configuration_builder: ConfigurationBuilder::default(),
            #[cfg(feature = "openjdk")]
            configuration: None,
            #[cfg(not(feature = "openjdk"))]
            java_home: None,
            #[cfg(not(feature = "openjdk"))]
            java_version: None,
            #[cfg(not(feature = "openjdk"))]
            stdout: Arc::new(Mutex::new(std::io::stdout())),
            #[cfg(not(feature = "openjdk"))]
            stderr: Arc::new(Mutex::new(std::io::stderr())),
            #[cfg(not(feature = "openjdk"))]
            system_properties: HashMap::new(),
            backend: CompilerBackend::default(),
            #[cfg(feature = "ristretto")]
            error_format: ErrorFormat::Classic,
            #[cfg(feature = "ristretto")]
            color_mode: ColorMode::Never,
        }
    }
}

impl CompilerBuilder {
    /// Create a new [`CompilerBuilder`] with default settings.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Select the compilation backend.
    #[must_use]
    pub const fn backend(mut self, backend: CompilerBackend) -> Self {
        self.backend = backend;
        self
    }

    /// Select the diagnostic output format ([`ErrorFormat::Classic`] or [`ErrorFormat::Annotated`]).
    #[cfg(feature = "ristretto")]
    #[must_use]
    pub const fn error_format(mut self, error_format: ErrorFormat) -> Self {
        self.error_format = error_format;
        self
    }

    /// Select ANSI color mode for diagnostic rendering.
    #[cfg(feature = "ristretto")]
    #[must_use]
    pub const fn color_mode(mut self, color_mode: ColorMode) -> Self {
        self.color_mode = color_mode;
        self
    }

    /// Set the Java home directory for the compiler / JDK classpath.
    #[must_use]
    pub fn java_home<P: Into<PathBuf>>(mut self, java_home: P) -> Self {
        #[cfg(feature = "openjdk")]
        {
            self.configuration_builder = self.configuration_builder.java_home(java_home.into());
        }
        #[cfg(not(feature = "openjdk"))]
        {
            self.java_home = Some(java_home.into());
        }
        self
    }

    /// Set the Java version for the compiler / JDK classpath.
    #[must_use]
    pub fn java_version<S: AsRef<str>>(mut self, version: S) -> Self {
        #[cfg(feature = "openjdk")]
        {
            self.configuration_builder = self.configuration_builder.java_version(version);
        }
        #[cfg(not(feature = "openjdk"))]
        {
            self.java_version = Some(version.as_ref().to_string());
        }
        self
    }

    /// Configure the `OpenJDK` compiler VM to run in interpreted mode instead of JIT mode.
    #[cfg(feature = "openjdk")]
    #[must_use]
    pub fn interpreted(mut self, interpreted: bool) -> Self {
        self.configuration_builder = self.configuration_builder.interpreted(interpreted);
        self
    }

    /// Set the standard input stream for the compiler VM.
    #[cfg(feature = "openjdk")]
    #[must_use]
    pub fn stdin(mut self, stdin: Arc<Mutex<dyn Read + Send + Sync>>) -> Self {
        self.configuration_builder = self.configuration_builder.stdin(stdin);
        self
    }

    /// Set the standard output stream for the compiler.
    #[must_use]
    pub fn stdout(mut self, stdout: Arc<Mutex<dyn Write + Send + Sync>>) -> Self {
        #[cfg(feature = "openjdk")]
        {
            self.configuration_builder = self.configuration_builder.stdout(stdout);
        }
        #[cfg(not(feature = "openjdk"))]
        {
            self.stdout = stdout;
        }
        self
    }

    /// Set the standard error stream for compiler diagnostics.
    #[must_use]
    pub fn stderr(mut self, stderr: Arc<Mutex<dyn Write + Send + Sync>>) -> Self {
        #[cfg(feature = "openjdk")]
        {
            self.configuration_builder = self.configuration_builder.stderr(stderr);
        }
        #[cfg(not(feature = "openjdk"))]
        {
            self.stderr = stderr;
        }
        self
    }

    /// Add a system property to the compiler configuration.
    #[must_use]
    pub fn add_system_property<K, V>(mut self, key: K, value: V) -> Self
    where
        K: AsRef<str>,
        V: AsRef<str>,
    {
        #[cfg(feature = "openjdk")]
        {
            self.configuration_builder = self.configuration_builder.add_system_property(key, value);
        }
        #[cfg(not(feature = "openjdk"))]
        {
            self.system_properties
                .insert(key.as_ref().to_string(), value.as_ref().to_string());
        }
        self
    }

    /// Use a pre-built VM [`Configuration`] instead of this builder's settings.
    #[cfg(feature = "openjdk")]
    #[must_use]
    pub fn configuration(mut self, configuration: Configuration) -> Self {
        self.configuration = Some(configuration);
        self
    }

    /// Build the configuration and initialize the [`Compiler`].
    ///
    /// # Errors
    ///
    /// Returns an error if the configuration is invalid or the compiler backend cannot be initialized.
    pub async fn build(self) -> Result<Compiler> {
        #[cfg(feature = "openjdk")]
        {
            let configuration = match self.configuration {
                Some(configuration) => configuration,
                None => self.configuration_builder.build()?,
            };
            Compiler::with_options(
                configuration,
                self.backend,
                #[cfg(feature = "ristretto")]
                self.error_format,
                #[cfg(feature = "ristretto")]
                self.color_mode,
            )
            .await
        }
        #[cfg(all(feature = "ristretto", not(feature = "openjdk")))]
        {
            Compiler::with_native_options(
                self.java_home.as_deref(),
                self.java_version.as_deref(),
                &self.system_properties,
                self.stdout,
                self.stderr,
                self.error_format,
                self.color_mode,
            )
            .await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builder_formats_with_debug() {
        let mut builder = CompilerBuilder::new()
            .java_home("/tmp/fake-jdk")
            .java_version("25")
            .backend(CompilerBackend::default())
            .stdout(Arc::new(Mutex::new(Vec::<u8>::new())))
            .stderr(Arc::new(Mutex::new(Vec::<u8>::new())))
            .add_system_property("user.language", "en");
        #[cfg(feature = "openjdk")]
        {
            builder = builder
                .interpreted(true)
                .stdin(Arc::new(Mutex::new(std::io::empty())));
        }
        #[cfg(feature = "ristretto")]
        {
            builder = builder
                .error_format(ErrorFormat::Annotated)
                .color_mode(ColorMode::Always);
        }
        let debug = format!("{builder:?}");
        assert!(debug.contains("CompilerBuilder"));
        assert!(debug.contains("25"));
        #[cfg(feature = "ristretto")]
        {
            assert!(debug.contains("Ristretto"));
            assert!(debug.contains("Annotated"));
        }
        #[cfg(all(not(feature = "ristretto"), feature = "openjdk"))]
        assert!(debug.contains("OpenJdk"));
    }

    #[cfg(feature = "openjdk")]
    #[test]
    fn builder_accepts_configuration_override() {
        let configuration = ConfigurationBuilder::new()
            .java_version("21")
            .build()
            .expect("valid configuration");
        let builder = CompilerBuilder::new().configuration(configuration);
        assert!(builder.configuration.is_some());
    }

    #[cfg(all(feature = "openjdk", not(target_family = "wasm")))]
    #[tokio::test(flavor = "current_thread")]
    async fn builder_builds_with_configuration_override() {
        let configuration = ConfigurationBuilder::new()
            .java_version("25")
            .interpreted(true)
            .build()
            .expect("valid configuration");
        let compiler = CompilerBuilder::new()
            .configuration(configuration)
            .build()
            .await
            .expect("build compiler with explicit configuration");
        compiler.shutdown().await.expect("shutdown");
    }
}
