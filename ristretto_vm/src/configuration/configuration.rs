//! VM configuration for the Ristretto Virtual Machine.
//!
//! This module provides the `Configuration` struct which contains all settings
//! needed to configure and run the VM.

use super::{MainModule, ModuleExport, ModuleOpens, ModulePatch, ModuleRead};
use crate::cds::ShareMode;
use crate::intrinsic_methods::CustomIntrinsic;
use ahash::{AHashMap, AHashSet};
pub use ristretto_classfile::VerifyMode;
use ristretto_classloader::{ClassPath, ClassPathEntry};
use ristretto_gc::GarbageCollector;
use ristretto_types::ResourceEntry;
pub use ristretto_types::{
    AssertionConfiguration, DisplayBackend, JavaAgent, JdwpOptions, JdwpTransport, JvmtiAgentKind,
    JvmtiAgentSpec, NativeAgent, SandboxPolicy,
};
use std::fmt::Debug;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::Mutex;

/// Configuration for the Ristretto Virtual Machine (VM).
///
/// This struct contains all the settings needed to configure and run
/// the VM, including classpath, main class, Java version, system properties,
/// I/O streams, and JPMS module configuration.
///
/// Use [`ConfigurationBuilder`](super::ConfigurationBuilder) to create instances.
#[expect(clippy::struct_excessive_bools)]
pub struct Configuration {
    pub(super) class_path: ClassPath,
    pub(super) bootstrap_class_path: ClassPath,
    pub(super) main_class: Option<String>,
    pub(super) jar: Option<PathBuf>,
    pub(super) java_home: Option<PathBuf>,
    pub(super) java_version: Option<String>,
    pub(super) class_data_archive: Option<PathBuf>,
    pub(super) share_mode: ShareMode,
    pub(super) system_properties: AHashMap<String, String>,
    pub(super) runtime_arguments: Vec<String>,
    pub(super) assertions: AssertionConfiguration,
    pub(super) java_agents: Vec<JavaAgent>,
    pub(super) jdwp: Option<JdwpOptions>,
    pub(super) native_agents: Vec<JvmtiAgentSpec>,
    pub(super) interpreted: bool,
    pub(super) batch_compilation: bool,
    pub(super) preview_features: bool,
    pub(super) finalization_enabled: bool,
    pub(super) allow_native_memory_access: bool,
    pub(super) check_jni: bool,
    pub(super) verify_mode: VerifyMode,
    pub(super) max_java_stack_size: usize,
    pub(super) max_heap_size: usize,
    pub(super) initial_heap_size: usize,
    pub(super) max_metaspace_size: usize,
    // Garbage collector
    pub(super) garbage_collector: Option<Arc<GarbageCollector>>,
    // JPMS module configuration fields
    pub(super) module_path: Vec<PathBuf>,
    pub(super) upgrade_module_path: Vec<PathBuf>,
    pub(super) main_module: Option<MainModule>,
    pub(super) add_modules: Vec<String>,
    pub(super) limit_modules: AHashSet<String>,
    pub(super) add_reads: Vec<ModuleRead>,
    pub(super) add_exports: Vec<ModuleExport>,
    pub(super) add_opens: Vec<ModuleOpens>,
    pub(super) patch_modules: Vec<ModulePatch>,
    // Custom runtime-registered intrinsics and pre-registered typed resources
    pub(super) custom_intrinsics: AHashMap<String, CustomIntrinsic>,
    pub(super) resources: Vec<ResourceEntry>,
    // I/O streams
    pub(super) stdin: Arc<Mutex<dyn Read + Send + Sync>>,
    pub(super) stdout: Arc<Mutex<dyn Write + Send + Sync>>,
    pub(super) stderr: Arc<Mutex<dyn Write + Send + Sync>>,
    pub(super) stdin_redirected: bool,
    pub(super) stdout_redirected: bool,
    pub(super) stderr_redirected: bool,
    // Display backend and sandbox policy
    pub(super) display_backend: Option<Arc<dyn DisplayBackend>>,
    pub(super) sandbox_policy: Arc<SandboxPolicy>,
    #[cfg(target_family = "wasm")]
    pub(super) wasm_jit_host: Option<Arc<dyn ristretto_jit::fast::WasmJitHost>>,
}

impl Configuration {
    /// Prepends an entry to the bootstrap class path.
    ///
    /// Entries on the bootstrap class path are searched before the runtime's standard
    /// bootstrap libraries (for example, prepending Java 8's `lib/tools.jar`).
    pub fn prepend_bootstrap_class_path<P: AsRef<std::ffi::OsStr>>(&mut self, path: P) {
        let mut entries = vec![ClassPathEntry::new(path)];
        entries.extend(self.bootstrap_class_path.iter().cloned());
        self.bootstrap_class_path = ClassPath::new(entries);
    }

    pub(crate) fn append_class_path_entry(&mut self, entry: ClassPathEntry) {
        let mut entries: Vec<ClassPathEntry> = self.class_path.iter().cloned().collect();
        entries.push(entry);
        self.class_path = ClassPath::new(entries);
    }

    /// Returns a reference to the bootstrap class path configuration.
    #[must_use]
    pub fn bootstrap_class_path(&self) -> &ClassPath {
        &self.bootstrap_class_path
    }

    /// Returns a reference to the class path configuration.
    ///
    /// The class path determines where the VM will look for classes during execution.
    #[must_use]
    pub fn class_path(&self) -> &ClassPath {
        &self.class_path
    }

    /// Returns the name of the main class to be executed, if specified.
    ///
    /// This is the class containing the `main` method that will be invoked when the VM starts.
    /// Returns `None` if no main class has been specified.
    #[must_use]
    pub fn main_class(&self) -> Option<&String> {
        self.main_class.as_ref()
    }

    /// Returns the path to the JAR file to be executed, if specified.
    ///
    /// When running a JAR file, the VM will look for the main class in the JAR's manifest.
    /// Returns `None` if no JAR file has been specified.
    #[must_use]
    pub fn jar(&self) -> Option<&PathBuf> {
        self.jar.as_ref()
    }

    /// Returns the path to the Java home directory, if specified.
    ///
    /// This is used to locate the standard Java libraries.
    /// Returns `None` if no Java home has been specified.
    #[must_use]
    pub fn java_home(&self) -> Option<&PathBuf> {
        self.java_home.as_ref()
    }

    /// Returns the Java version to be used, if specified.
    ///
    /// This determines which version of the Java standard libraries will be used.
    /// Returns `None` if no specific Java version has been requested.
    #[must_use]
    pub fn java_version(&self) -> Option<&String> {
        self.java_version.as_ref()
    }

    /// Returns the optional Class Data Sharing (CDS) archive path (`-XX:SharedArchiveFile`).
    #[must_use]
    pub fn class_data_archive(&self) -> Option<&PathBuf> {
        self.class_data_archive.as_ref()
    }

    /// Returns the Class Data Sharing mode (`-Xshare:{off,auto,on,dump}`).
    #[must_use]
    pub fn share_mode(&self) -> ShareMode {
        self.share_mode
    }

    /// Returns a reference to the system properties map.
    ///
    /// System properties are key-value pairs accessible via `System.getProperty()` in Java code.
    /// These properties configure various aspects of the Java runtime environment.
    #[must_use]
    pub fn system_properties(&self) -> &AHashMap<String, String> {
        &self.system_properties
    }

    /// Returns the raw JVM runtime arguments passed before the main class, JAR, or module target.
    #[must_use]
    pub fn runtime_arguments(&self) -> &[String] {
        &self.runtime_arguments
    }

    /// Returns the assertion status configuration (`-ea`, `-da`, `-esa`, `-dsa`).
    #[must_use]
    pub fn assertion_configuration(&self) -> &AssertionConfiguration {
        &self.assertions
    }

    /// Returns the configured Java instrumentation agents (`-javaagent`).
    #[must_use]
    pub fn java_agents(&self) -> &[JavaAgent] {
        &self.java_agents
    }

    /// Returns the configured JDWP debugger agent options (`-agentlib:jdwp=...` / `-Xrunjdwp:...`),
    /// if any.
    #[must_use]
    pub fn jdwp(&self) -> Option<&JdwpOptions> {
        self.jdwp.as_ref()
    }

    /// Returns the configured native JVMTI agents (`-agentlib` / `-agentpath`).
    #[must_use]
    pub fn native_agents(&self) -> &[JvmtiAgentSpec] {
        &self.native_agents
    }

    /// Returns whether the VM should run in interpreted mode.
    ///
    /// When `true`, the VM will interpret bytecode rather than using JIT compilation.
    /// This may be slower but can be useful for debugging or testing.
    #[must_use]
    pub fn interpreted(&self) -> bool {
        self.interpreted
    }

    /// Returns whether Java preview features should be enabled.
    ///
    /// When `true`, the VM will allow the use of preview features from the Java language.
    /// Preview features are not finalized and may change in future Java releases.
    #[must_use]
    pub fn preview_features(&self) -> bool {
        self.preview_features
    }

    /// Returns whether object finalization is enabled (JEP 421).
    ///
    /// Defaults to `true`. Set to `false` via `--finalization=disabled`.
    #[must_use]
    pub fn finalization_enabled(&self) -> bool {
        self.finalization_enabled
    }

    /// Returns whether arbitrary raw host native memory access outside VM-managed allocations
    /// was explicitly enabled via [`ConfigurationBuilder::allow_native_memory_access`](super::ConfigurationBuilder::allow_native_memory_access).
    ///
    /// Defaults to `false`. Foreign host pointer access is also automatically enabled when
    /// `--enable-native-access` or `jdk.module.enable.native.access.*` is passed.
    #[must_use]
    pub fn allow_native_memory_access(&self) -> bool {
        self.allow_native_memory_access
    }

    /// Returns whether foreign host native memory access should be enabled on this VM,
    /// combining the explicit configuration toggle with `--enable-native-access` runtime
    /// arguments and `jdk.module.enable.native.access.*` system properties.
    #[must_use]
    pub(crate) fn allows_foreign_host_memory(&self) -> bool {
        if self.allow_native_memory_access {
            return true;
        }
        if self.system_properties.iter().any(|(key, value)| {
            key.starts_with("jdk.module.enable.native.access.")
                && value.split(',').any(|target| !target.is_empty())
        }) {
            return true;
        }
        let mut idx = 0;
        while let Some(arg) = self.runtime_arguments.get(idx) {
            if let Some(spec) = arg.strip_prefix("--enable-native-access=") {
                if spec.split(',').any(|target| !target.is_empty()) {
                    return true;
                }
            } else if arg == "--enable-native-access" {
                if let Some(spec) = self.runtime_arguments.get(idx + 1) {
                    if spec.split(',').any(|target| !target.is_empty()) {
                        return true;
                    }
                    idx += 1;
                }
            } else if matches!(
                arg.as_str(),
                "-cp"
                    | "-classpath"
                    | "--class-path"
                    | "-p"
                    | "--module-path"
                    | "--upgrade-module-path"
                    | "--add-modules"
                    | "--limit-modules"
                    | "--add-exports"
                    | "--add-opens"
                    | "--add-reads"
                    | "--patch-module"
                    | "-m"
                    | "--module"
                    | "-jar"
                    | "--describe-module"
                    | "--source"
                    | "--finalization"
                    | "--illegal-native-access"
                    | "--sun-misc-unsafe-memory-access"
            ) {
                idx += 1;
            }
            idx += 1;
        }
        false
    }

    /// Returns whether `-Xcheck:jni` runtime JNI validation is enabled.
    #[must_use]
    pub fn check_jni(&self) -> bool {
        self.check_jni
            || self
                .runtime_arguments
                .iter()
                .any(|arg| arg == "-Xcheck:jni")
    }

    /// Returns the verification mode for class files.
    #[must_use]
    pub fn verify_mode(&self) -> VerifyMode {
        self.verify_mode
    }

    /// Returns the maximum size in bytes of each Java stack.
    ///
    /// The value is rounded down to a whole stored-value slot and shared by interpreted
    /// and compiled frames. Native machine-stack consumption is separate.
    #[must_use]
    pub fn max_java_stack_size(&self) -> usize {
        self.max_java_stack_size
    }

    /// Returns the configured maximum managed heap size in bytes (`usize::MAX` if unlimited).
    #[must_use]
    pub fn max_heap_size(&self) -> usize {
        self.max_heap_size
    }

    /// Returns the configured initial heap size hint in bytes (`0` if unspecified).
    #[must_use]
    pub fn initial_heap_size(&self) -> usize {
        self.initial_heap_size
    }

    /// Returns the configured maximum metaspace size in bytes (`usize::MAX` if unlimited).
    #[must_use]
    pub fn max_metaspace_size(&self) -> usize {
        self.max_metaspace_size
    }

    /// Returns the garbage collector, if one was configured.
    ///
    /// Returns `None` if no garbage collector was explicitly configured,
    /// in which case the VM will create a default one.
    #[must_use]
    pub fn garbage_collector(&self) -> Option<&Arc<GarbageCollector>> {
        self.garbage_collector.as_ref()
    }

    /// Returns a reference to the standard input stream.
    ///
    /// This stream is used for normal input from the VM and executed Java programs.
    /// The stream is wrapped in an `Arc<Mutex>` to allow for thread-safe access.
    #[must_use]
    pub fn stdin(&self) -> Arc<Mutex<dyn Read + Send + Sync>> {
        self.stdin.clone()
    }

    /// Returns a reference to the standard output stream.
    ///
    /// This stream is used for normal output from the VM and executed Java programs.
    /// The stream is wrapped in an `Arc<Mutex>` to allow for thread-safe access.
    #[must_use]
    pub fn stdout(&self) -> Arc<Mutex<dyn Write + Send + Sync>> {
        self.stdout.clone()
    }

    /// Returns a reference to the standard error stream.
    ///
    /// This stream is used for error messages from the VM and executed Java programs.
    /// The stream is wrapped in an `Arc<Mutex>` to allow for thread-safe access.
    #[must_use]
    pub fn stderr(&self) -> Arc<Mutex<dyn Write + Send + Sync>> {
        self.stderr.clone()
    }

    /// Returns whether background batch compilation is enabled.
    ///
    /// When `true`, the VM will perform compilation in the background, allowing
    /// for faster startup times in some cases.
    #[must_use]
    pub fn batch_compilation(&self) -> bool {
        self.batch_compilation
    }

    /// Returns the module path (-p or --module-path).
    #[must_use]
    pub fn module_path(&self) -> &[PathBuf] {
        &self.module_path
    }

    /// Returns the upgrade module path (--upgrade-module-path).
    #[must_use]
    pub fn upgrade_module_path(&self) -> &[PathBuf] {
        &self.upgrade_module_path
    }

    /// Returns the main module specification (--module or -m), if set.
    #[must_use]
    pub fn main_module(&self) -> Option<&MainModule> {
        self.main_module.as_ref()
    }

    /// Returns the main module name, if specified.
    #[must_use]
    pub fn main_module_name(&self) -> Option<&str> {
        self.main_module.as_ref().map(|m| m.name.as_str())
    }

    /// Returns the main class within the main module, if specified.
    #[must_use]
    pub fn main_module_class(&self) -> Option<&str> {
        let m = self.main_module.as_ref()?;
        m.main_class.as_deref()
    }

    /// Returns true if module mode is enabled (--module was specified).
    #[must_use]
    pub fn is_module_mode(&self) -> bool {
        self.main_module.is_some()
    }

    /// Returns the additional modules to add (--add-modules).
    #[must_use]
    pub fn add_modules(&self) -> &[String] {
        &self.add_modules
    }

    /// Returns the modules to limit observability (--limit-modules).
    #[must_use]
    pub fn limit_modules(&self) -> &AHashSet<String> {
        &self.limit_modules
    }

    /// Returns the read edges to add (--add-reads).
    #[must_use]
    pub fn add_reads(&self) -> &[ModuleRead] {
        &self.add_reads
    }

    /// Returns the exports to add (--add-exports).
    #[must_use]
    pub fn add_exports(&self) -> &[ModuleExport] {
        &self.add_exports
    }

    /// Adds an export directive (e.g. from an executable JAR manifest's `Add-Exports`).
    pub(crate) fn push_add_export(&mut self, export: ModuleExport) {
        self.add_exports.push(export);
    }

    /// Returns the opens to add (--add-opens).
    #[must_use]
    pub fn add_opens(&self) -> &[ModuleOpens] {
        &self.add_opens
    }

    /// Adds an opens directive (e.g. from an executable JAR manifest's `Add-Opens`).
    pub(crate) fn push_add_opens(&mut self, opens: ModuleOpens) {
        self.add_opens.push(opens);
    }

    /// Returns the patch modules (--patch-module).
    #[must_use]
    pub fn patch_modules(&self) -> &[ModulePatch] {
        &self.patch_modules
    }

    /// Returns the custom runtime-registered intrinsic methods configured for this VM.
    #[must_use]
    pub fn custom_intrinsics(&self) -> &AHashMap<String, CustomIntrinsic> {
        &self.custom_intrinsics
    }

    /// Transfers the pre-registered resources to the VM during bootstrap.
    #[must_use]
    pub(crate) fn take_resources(&mut self) -> Vec<ResourceEntry> {
        std::mem::take(&mut self.resources)
    }

    /// Returns `true` if standard input was redirected from the default host stream.
    #[must_use]
    pub fn is_stdin_redirected(&self) -> bool {
        self.stdin_redirected
    }

    /// Returns `true` if standard output was redirected from the default host stream.
    #[must_use]
    pub fn is_stdout_redirected(&self) -> bool {
        self.stdout_redirected
    }

    /// Returns `true` if standard error was redirected from the default host stream.
    #[must_use]
    pub fn is_stderr_redirected(&self) -> bool {
        self.stderr_redirected
    }

    /// Returns the attached display backend, if configured.
    #[must_use]
    pub fn display_backend(&self) -> Option<Arc<dyn DisplayBackend>> {
        self.display_backend.clone()
    }

    /// Returns the VM-level sandbox policy.
    #[must_use]
    pub fn sandbox_policy(&self) -> &Arc<SandboxPolicy> {
        &self.sandbox_policy
    }

    /// Returns the WebAssembly JIT host bridge (`ristretto:jit/compiler`), if configured.
    #[cfg(target_family = "wasm")]
    #[must_use]
    pub fn wasm_jit_host(&self) -> Option<Arc<dyn ristretto_jit::fast::WasmJitHost>> {
        self.wasm_jit_host.clone()
    }
}

#[expect(clippy::missing_fields_in_debug)]
impl Debug for Configuration {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Configuration")
            .field("class_path", &self.class_path)
            .field("main_class", &self.main_class)
            .field("jar", &self.jar)
            .field("java_home", &self.java_home)
            .field("java_version", &self.java_version)
            .field("system_properties", &self.system_properties)
            .field("runtime_arguments", &self.runtime_arguments)
            .field("assertions", &self.assertions)
            .field("java_agents", &self.java_agents)
            .field("jdwp", &self.jdwp)
            .field("native_agents", &self.native_agents)
            .field("interpreted", &self.interpreted)
            .field("batch_compilation", &self.batch_compilation)
            .field("preview_features", &self.preview_features)
            .field("finalization_enabled", &self.finalization_enabled)
            .field(
                "allow_native_memory_access",
                &self.allow_native_memory_access,
            )
            .field("check_jni", &self.check_jni)
            .field("verify_mode", &self.verify_mode)
            .field("max_java_stack_size", &self.max_java_stack_size)
            .field("max_heap_size", &self.max_heap_size)
            .field("initial_heap_size", &self.initial_heap_size)
            .field("max_metaspace_size", &self.max_metaspace_size)
            .field("module_path", &self.module_path)
            .field("upgrade_module_path", &self.upgrade_module_path)
            .field("main_module", &self.main_module)
            .field("add_modules", &self.add_modules)
            .field("limit_modules", &self.limit_modules)
            .field("add_reads", &self.add_reads)
            .field("add_exports", &self.add_exports)
            .field("add_opens", &self.add_opens)
            .field("patch_modules", &self.patch_modules)
            .field("custom_intrinsics", &self.custom_intrinsics)
            .field("resources", &self.resources)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::super::ConfigurationBuilder;
    use super::*;
    use crate::Result;
    use ristretto_classloader::DEFAULT_JAVA_VERSION;

    #[test]
    fn test_class_path() -> Result<()> {
        let config = ConfigurationBuilder::new()
            .class_path(ClassPath::from(&["/path/to/classes"]))
            .build()?;
        assert!(config.class_path().to_string().contains("path/to/classes"));
        Ok(())
    }

    #[test]
    fn test_main_class() -> Result<()> {
        let config = ConfigurationBuilder::new()
            .main_class("com.example.Main")
            .build()?;
        assert_eq!(Some(&"com.example.Main".to_string()), config.main_class());
        Ok(())
    }

    #[test]
    fn test_main_class_none() -> Result<()> {
        let config = ConfigurationBuilder::new().build()?;
        assert!(config.main_class().is_none());
        Ok(())
    }

    #[test]
    fn test_jar() -> Result<()> {
        let config = ConfigurationBuilder::new()
            .jar(PathBuf::from("/path/to/app.jar"))
            .build()?;
        assert_eq!(Some(&PathBuf::from("/path/to/app.jar")), config.jar());
        Ok(())
    }

    #[test]
    fn test_java_home() -> Result<()> {
        let config = ConfigurationBuilder::new()
            .java_home(PathBuf::from("/usr/lib/jvm/java-21"))
            .build()?;
        assert_eq!(
            Some(&PathBuf::from("/usr/lib/jvm/java-21")),
            config.java_home()
        );
        assert!(config.java_version().is_none());
        Ok(())
    }

    #[test]
    fn test_java_version() -> Result<()> {
        let config = ConfigurationBuilder::new().java_version("21").build()?;
        assert_eq!(Some(&"21".to_string()), config.java_version());
        Ok(())
    }

    #[test]
    fn test_default_java_version() -> Result<()> {
        let config = ConfigurationBuilder::new().build()?;
        assert_eq!(
            Some(&DEFAULT_JAVA_VERSION.to_string()),
            config.java_version()
        );
        Ok(())
    }

    #[test]
    fn test_system_properties() -> Result<()> {
        let config = ConfigurationBuilder::new()
            .add_system_property("key1", "value1")
            .add_system_property("key2", "value2")
            .build()?;
        let props = config.system_properties();
        assert_eq!(Some(&"value1".to_string()), props.get("key1"));
        assert_eq!(Some(&"value2".to_string()), props.get("key2"));
        Ok(())
    }

    #[test]
    fn test_interpreted() -> Result<()> {
        let config = ConfigurationBuilder::new().interpreted(true).build()?;
        assert!(config.interpreted());
        Ok(())
    }

    #[test]
    fn test_preview_features() -> Result<()> {
        let config = ConfigurationBuilder::new().preview_features().build()?;
        assert!(config.preview_features());
        Ok(())
    }

    #[test]
    fn test_batch_compilation() -> Result<()> {
        let config = ConfigurationBuilder::new()
            .batch_compilation(false)
            .build()?;
        assert!(!config.batch_compilation());
        Ok(())
    }

    #[test]
    fn test_verify_mode() -> Result<()> {
        let config = ConfigurationBuilder::new()
            .verify_mode(VerifyMode::All)
            .build()?;
        assert_eq!(VerifyMode::All, config.verify_mode());
        Ok(())
    }

    #[test]
    fn test_module_path() -> Result<()> {
        let config = ConfigurationBuilder::new()
            .module_path(vec![PathBuf::from("/mods")])
            .build()?;
        assert_eq!(1, config.module_path().len());
        assert_eq!(Some(&PathBuf::from("/mods")), config.module_path().first());
        Ok(())
    }

    #[test]
    fn test_upgrade_module_path() -> Result<()> {
        let config = ConfigurationBuilder::new()
            .upgrade_module_path(vec![PathBuf::from("/upgrade")])
            .build()?;
        assert_eq!(1, config.upgrade_module_path().len());
        Ok(())
    }

    #[test]
    fn test_main_module() -> Result<()> {
        let config = ConfigurationBuilder::new()
            .main_module(MainModule::with_main_class("my.module", "com.example.Main"))
            .build()?;
        assert!(config.is_module_mode());
        assert_eq!(Some("my.module"), config.main_module_name());
        assert_eq!(Some("com.example.Main"), config.main_module_class());
        Ok(())
    }

    #[test]
    fn test_add_modules() -> Result<()> {
        let config = ConfigurationBuilder::new()
            .add_module("java.sql")
            .add_module("java.xml")
            .build()?;
        assert_eq!(2, config.add_modules().len());
        Ok(())
    }

    #[test]
    fn test_limit_modules() -> Result<()> {
        let config = ConfigurationBuilder::new()
            .limit_module("java.base")
            .build()?;
        assert!(config.limit_modules().contains("java.base"));
        Ok(())
    }

    #[test]
    fn test_add_reads() -> Result<()> {
        let config = ConfigurationBuilder::new()
            .add_read(ModuleRead::new("my.module", "java.sql"))
            .build()?;
        assert_eq!(1, config.add_reads().len());
        Ok(())
    }

    #[test]
    fn test_add_exports() -> Result<()> {
        let config = ConfigurationBuilder::new()
            .add_export(ModuleExport::new("java.base", "java.lang", "ALL-UNNAMED"))
            .build()?;
        assert_eq!(1, config.add_exports().len());
        Ok(())
    }

    #[test]
    fn test_add_opens() -> Result<()> {
        let config = ConfigurationBuilder::new()
            .add_opens(ModuleOpens::new(
                "java.base",
                "java.lang.reflect",
                "ALL-UNNAMED",
            ))
            .build()?;
        assert_eq!(1, config.add_opens().len());
        Ok(())
    }

    #[test]
    fn test_patch_modules() -> Result<()> {
        let config = ConfigurationBuilder::new()
            .add_patch(ModulePatch::new("java.base", "/patch"))
            .build()?;
        assert_eq!(1, config.patch_modules().len());
        Ok(())
    }

    #[test]
    fn test_allow_native_memory_access_defaults_and_opt_ins() -> Result<()> {
        let default_config = ConfigurationBuilder::new().build()?;
        assert!(!default_config.allow_native_memory_access());
        assert!(!default_config.allows_foreign_host_memory());

        let explicit = ConfigurationBuilder::new()
            .allow_native_memory_access(true)
            .build()?;
        assert!(explicit.allow_native_memory_access());
        assert!(explicit.allows_foreign_host_memory());

        let equals_arg = ConfigurationBuilder::new()
            .add_runtime_argument("--enable-native-access=ALL-UNNAMED")
            .build()?;
        assert!(!equals_arg.allow_native_memory_access());
        assert!(equals_arg.allows_foreign_host_memory());

        let split_arg = ConfigurationBuilder::new()
            .add_runtime_argument("--enable-native-access")
            .add_runtime_argument("ALL-UNNAMED")
            .build()?;
        assert!(split_arg.allows_foreign_host_memory());

        let empty_arg = ConfigurationBuilder::new()
            .add_runtime_argument("--enable-native-access=")
            .build()?;
        assert!(!empty_arg.allows_foreign_host_memory());

        let property = ConfigurationBuilder::new()
            .add_system_property("jdk.module.enable.native.access.0", "ALL-UNNAMED")
            .build()?;
        assert!(property.allows_foreign_host_memory());

        Ok(())
    }

    #[test]
    fn test_debug() -> Result<()> {
        let config = ConfigurationBuilder::new()
            .main_class("com.example.Main")
            .build()?;
        let debug_str = format!("{config:?}");
        assert!(debug_str.contains("Configuration"));
        assert!(debug_str.contains("com.example.Main"));
        Ok(())
    }
}
