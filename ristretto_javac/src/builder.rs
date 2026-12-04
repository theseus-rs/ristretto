use crate::{Compiler, Configuration, ConfigurationBuilder, Result};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::Mutex;

/// Builder for creating a [`Compiler`] with a fluent interface.
///
/// Wraps the most common compiler VM settings from [`ConfigurationBuilder`] (`java_home`,
/// `java_version`, `interpreted`, standard I/O streams, and system properties) while also
/// accepting a pre-built [`Configuration`] escape hatch for full VM customization.
#[derive(Debug, Default)]
pub struct CompilerBuilder {
    configuration_builder: ConfigurationBuilder,
    configuration: Option<Configuration>,
}

impl CompilerBuilder {
    /// Create a new [`CompilerBuilder`] with default VM settings.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Set the Java home directory for the compiler VM.
    #[must_use]
    pub fn java_home<P: Into<PathBuf>>(mut self, java_home: P) -> Self {
        self.configuration_builder = self.configuration_builder.java_home(java_home.into());
        self
    }

    /// Set the Java version for the compiler VM.
    #[must_use]
    pub fn java_version<S: AsRef<str>>(mut self, version: S) -> Self {
        self.configuration_builder = self.configuration_builder.java_version(version);
        self
    }

    /// Configure the compiler VM to run in interpreted mode instead of JIT mode.
    #[must_use]
    pub fn interpreted(mut self, interpreted: bool) -> Self {
        self.configuration_builder = self.configuration_builder.interpreted(interpreted);
        self
    }

    /// Set the standard input stream for the compiler VM.
    #[must_use]
    pub fn stdin(mut self, stdin: Arc<Mutex<dyn Read + Send + Sync>>) -> Self {
        self.configuration_builder = self.configuration_builder.stdin(stdin);
        self
    }

    /// Set the standard output stream for the compiler VM.
    #[must_use]
    pub fn stdout(mut self, stdout: Arc<Mutex<dyn Write + Send + Sync>>) -> Self {
        self.configuration_builder = self.configuration_builder.stdout(stdout);
        self
    }

    /// Set the standard error stream for the compiler VM.
    #[must_use]
    pub fn stderr(mut self, stderr: Arc<Mutex<dyn Write + Send + Sync>>) -> Self {
        self.configuration_builder = self.configuration_builder.stderr(stderr);
        self
    }

    /// Add a system property to the compiler VM.
    #[must_use]
    pub fn add_system_property<K, V>(mut self, key: K, value: V) -> Self
    where
        K: AsRef<str>,
        V: AsRef<str>,
    {
        self.configuration_builder = self.configuration_builder.add_system_property(key, value);
        self
    }

    /// Use a pre-built VM [`Configuration`] instead of this builder's settings.
    #[must_use]
    pub fn configuration(mut self, configuration: Configuration) -> Self {
        self.configuration = Some(configuration);
        self
    }

    /// Build the [`Configuration`] and initialize the [`Compiler`].
    ///
    /// # Errors
    ///
    /// Returns an error if the configuration is invalid or the compiler VM cannot be initialized.
    pub async fn build(self) -> Result<Compiler> {
        let configuration = match self.configuration {
            Some(configuration) => configuration,
            None => self.configuration_builder.build()?,
        };
        Compiler::new(configuration).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builder_formats_with_debug() {
        let builder = CompilerBuilder::new()
            .java_version("25")
            .interpreted(true)
            .add_system_property("user.language", "en");
        let debug = format!("{builder:?}");
        assert!(debug.contains("CompilerBuilder"));
        assert!(debug.contains("25"));
    }

    #[test]
    fn builder_accepts_configuration_override() {
        let configuration = ConfigurationBuilder::new()
            .java_version("21")
            .build()
            .expect("valid configuration");
        let builder = CompilerBuilder::new().configuration(configuration);
        assert!(builder.configuration.is_some());
    }
}
