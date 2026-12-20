//! Configuration builder for the Ristretto Virtual Machine.
//!
//! This module provides the `ConfigurationBuilder` struct for creating
//! VM configurations with a fluent interface.

use super::{
    AssertionConfiguration, Configuration, DEFAULT_MAX_JAVA_STACK_SIZE, JAVA_STACK_SLOT_SIZE,
    JavaAgent, JdwpOptions, JvmtiAgentSpec, MainModule, ModuleExport, ModuleOpens, ModulePatch,
    ModuleRead, VerifyMode,
};
use crate::Error::{ConfigurationError, InternalError};
use crate::Result;
use crate::cds::ShareMode;
use crate::intrinsic_methods::{CustomIntrinsic, validate_custom_intrinsic_signature};
use crate::thread::Thread;
use ahash::{AHashMap, AHashSet};
use ristretto_classloader::{ClassPath, DEFAULT_JAVA_VERSION, Value};
use ristretto_gc::GarbageCollector;
use ristretto_types::{DisplayBackend, Parameters, ResourceEntry, SandboxPolicy};
use std::any::{Any, TypeId};
use std::fmt::Debug;
use std::future::Future;
use std::io::{Read, Write, stderr, stdin, stdout};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::Mutex;

/// Builder for creating a `Configuration` with a fluent interface.
///
/// This builder provides methods to set all the configuration options
/// and then create a `Configuration` instance with the `build()` method.
///
/// # Example
///
/// ```rust
/// use ristretto_vm::ConfigurationBuilder;
/// use ristretto_classloader::ClassPath;
///
/// let config = ConfigurationBuilder::new()
///     .class_path(ClassPath::from(&["."]))
///     .main_class("com.example.Main")
///     .java_version("21")
///     .build()
///     .unwrap();
/// ```
#[expect(clippy::struct_excessive_bools)]
pub struct ConfigurationBuilder {
    class_path: Option<ClassPath>,
    bootstrap_class_path: Option<ClassPath>,
    main_class: Option<String>,
    jar: Option<PathBuf>,
    java_home: Option<PathBuf>,
    java_version: Option<String>,
    class_data_archive: Option<PathBuf>,
    share_mode: ShareMode,
    system_properties: AHashMap<String, String>,
    runtime_arguments: Vec<String>,
    assertion_configuration: AssertionConfiguration,
    java_agents: Vec<JavaAgent>,
    jdwp: Option<JdwpOptions>,
    native_agents: Vec<JvmtiAgentSpec>,
    interpreted: bool,
    batch_compilation: bool,
    preview_features: bool,
    finalization_enabled: bool,
    allow_native_memory_access: bool,
    check_jni: bool,
    verify_mode: VerifyMode,
    max_java_stack_size: usize,
    max_heap_size: usize,
    initial_heap_size: usize,
    max_metaspace_size: usize,
    // Garbage collector
    garbage_collector: Option<Arc<GarbageCollector>>,
    // JPMS module configuration fields
    module_path: Vec<PathBuf>,
    upgrade_module_path: Vec<PathBuf>,
    main_module: Option<MainModule>,
    add_modules: Vec<String>,
    limit_modules: AHashSet<String>,
    add_reads: Vec<ModuleRead>,
    add_exports: Vec<ModuleExport>,
    add_opens: Vec<ModuleOpens>,
    patch_modules: Vec<ModulePatch>,
    // Custom runtime-registered intrinsics and pre-registered typed resources
    custom_intrinsics: Vec<(String, CustomIntrinsic)>,
    resources: AHashMap<TypeId, ResourceEntry>,
    // I/O streams
    stdin: Arc<Mutex<dyn Read + Send + Sync>>,
    stdout: Arc<Mutex<dyn Write + Send + Sync>>,
    stderr: Arc<Mutex<dyn Write + Send + Sync>>,
    stdin_redirected: bool,
    stdout_redirected: bool,
    stderr_redirected: bool,
    display_backend: Option<Arc<dyn DisplayBackend>>,
    sandbox_policy: Option<Arc<SandboxPolicy>>,
    #[cfg(target_family = "wasm")]
    wasm_jit_host: Option<Arc<dyn ristretto_jit::fast::WasmJitHost>>,
}

impl ConfigurationBuilder {
    /// Creates a new `ConfigurationBuilder` with default values.
    ///
    /// Default values include:
    /// - No class path (will be set to "." when building)
    /// - No main class
    /// - No JAR file
    /// - No Java home
    /// - Default Java version (will be set when building if no Java home is provided)
    /// - Empty system properties
    /// - JIT mode enabled
    /// - Background batch compilation enabled
    /// - Preview features disabled
    /// - Verify mode set to Remote (verify only remote/untrusted classes)
    /// - Maximum Java stack budget equivalent to 65,536 stored values per thread
    /// - Standard output and error streams directed to system stdout/stderr
    #[must_use]
    pub fn new() -> Self {
        Self {
            class_path: None,
            bootstrap_class_path: None,
            main_class: None,
            jar: None,
            java_home: None,
            java_version: None,
            class_data_archive: None,
            share_mode: ShareMode::Off,
            system_properties: AHashMap::default(),
            runtime_arguments: Vec::new(),
            assertion_configuration: AssertionConfiguration::new(),
            java_agents: Vec::new(),
            jdwp: None,
            native_agents: Vec::new(),
            interpreted: false,
            batch_compilation: true,
            preview_features: false,
            finalization_enabled: true,
            allow_native_memory_access: false,
            check_jni: false,
            verify_mode: VerifyMode::default(),
            max_java_stack_size: DEFAULT_MAX_JAVA_STACK_SIZE,
            max_heap_size: usize::MAX,
            initial_heap_size: 0,
            max_metaspace_size: usize::MAX,
            garbage_collector: None,
            module_path: Vec::new(),
            upgrade_module_path: Vec::new(),
            main_module: None,
            add_modules: Vec::new(),
            limit_modules: AHashSet::default(),
            add_reads: Vec::new(),
            add_exports: Vec::new(),
            add_opens: Vec::new(),
            patch_modules: Vec::new(),
            custom_intrinsics: Vec::new(),
            resources: AHashMap::default(),
            stdin: Arc::new(Mutex::new(stdin())),
            stdout: Arc::new(Mutex::new(stdout())),
            stderr: Arc::new(Mutex::new(stderr())),
            stdin_redirected: false,
            stdout_redirected: false,
            stderr_redirected: false,
            display_backend: None,
            sandbox_policy: None,
            #[cfg(target_family = "wasm")]
            wasm_jit_host: None,
        }
    }

    /// Set the VM class path
    #[must_use]
    pub fn class_path(mut self, class_path: ClassPath) -> Self {
        self.class_path = Some(class_path);
        self
    }

    /// Set the bootstrap class path entries prepended before the runtime's standard libraries
    #[must_use]
    pub fn bootstrap_class_path(mut self, bootstrap_class_path: ClassPath) -> Self {
        self.bootstrap_class_path = Some(bootstrap_class_path);
        self
    }

    /// Set the main class to run
    #[must_use]
    pub fn main_class<S: AsRef<str>>(mut self, main_class: S) -> Self {
        self.main_class = Some(main_class.as_ref().to_string());
        self
    }

    /// Set the jar
    #[must_use]
    pub fn jar(mut self, jar: PathBuf) -> Self {
        self.jar = Some(jar);
        self
    }

    /// Set the Java home path
    #[must_use]
    pub fn java_home(mut self, java_home: PathBuf) -> Self {
        self.java_home = Some(java_home);
        self
    }

    /// Set the Java version
    #[must_use]
    pub fn java_version<S: AsRef<str>>(mut self, version: S) -> Self {
        self.java_version = Some(version.as_ref().to_string());
        self
    }

    /// Set the Class Data Sharing (CDS) archive file path (`-XX:SharedArchiveFile`).
    ///
    /// If `share_mode` has not been explicitly configured yet, this switches it from
    /// [`ShareMode::Off`] to [`ShareMode::Auto`].
    #[must_use]
    pub fn class_data_archive(mut self, path: PathBuf) -> Self {
        self.class_data_archive = Some(path);
        if self.share_mode == ShareMode::Off {
            self.share_mode = ShareMode::Auto;
        }
        self
    }

    /// Set the Class Data Sharing mode (`-Xshare:{off,auto,on,dump}`).
    #[must_use]
    pub fn share_mode(mut self, mode: ShareMode) -> Self {
        self.share_mode = mode;
        self
    }

    /// Add a system property
    #[must_use]
    pub fn add_system_property<K, V>(mut self, key: K, value: V) -> Self
    where
        K: AsRef<str>,
        V: AsRef<str>,
    {
        let key = key.as_ref().to_string();
        let value = value.as_ref().to_string();
        self.system_properties.insert(key, value);
        self
    }

    /// Set all system properties
    #[must_use]
    pub fn system_properties(mut self, properties: AHashMap<String, String>) -> Self {
        self.system_properties = properties;
        self
    }

    /// Set the raw JVM runtime arguments passed before the main class, JAR, or module target.
    #[must_use]
    pub fn runtime_arguments(mut self, runtime_arguments: Vec<String>) -> Self {
        self.runtime_arguments = runtime_arguments;
        self
    }

    /// Append a single raw JVM runtime argument.
    #[must_use]
    pub fn add_runtime_argument(mut self, argument: impl Into<String>) -> Self {
        self.runtime_arguments.push(argument.into());
        self
    }

    /// Set the VM assertion configuration (`-ea`, `-da`, `-esa`, `-dsa`).
    #[must_use]
    pub fn assertion_configuration(
        mut self,
        assertion_configuration: AssertionConfiguration,
    ) -> Self {
        self.assertion_configuration = assertion_configuration;
        self
    }

    /// Set the list of Java instrumentation agents (`-javaagent`).
    #[must_use]
    pub fn java_agents(mut self, java_agents: Vec<JavaAgent>) -> Self {
        self.java_agents = java_agents;
        self
    }

    /// Add a Java instrumentation agent (`-javaagent:<jarpath>[=<options>]`).
    #[must_use]
    pub fn add_java_agent(mut self, agent: JavaAgent) -> Self {
        self.java_agents.push(agent);
        self
    }

    /// Configure the in-process JDWP debugging agent (`-agentlib:jdwp=<opts>` or `-Xrunjdwp:<opts>`).
    #[must_use]
    pub fn jdwp(mut self, jdwp: JdwpOptions) -> Self {
        self.jdwp = Some(jdwp);
        self
    }

    /// Set the list of native JVMTI agents (`-agentlib` / `-agentpath`).
    #[must_use]
    pub fn native_agents(mut self, native_agents: Vec<JvmtiAgentSpec>) -> Self {
        self.native_agents = native_agents;
        self
    }

    /// Add a native JVMTI agent (`-agentlib:<name>[=<opts>]` or `-agentpath:<path>[=<opts>]`).
    #[must_use]
    pub fn add_native_agent(mut self, agent: JvmtiAgentSpec) -> Self {
        self.native_agents.push(agent);
        self
    }

    /// Configure the VM to run in interpreted mode
    #[must_use]
    pub fn interpreted(mut self, interpreted: bool) -> Self {
        self.interpreted = interpreted;
        self
    }

    /// Configure the VM to use background batch compilation
    #[must_use]
    pub fn batch_compilation(mut self, batch_compilation: bool) -> Self {
        self.batch_compilation = batch_compilation;
        self
    }

    /// Enable preview features
    #[must_use]
    pub fn preview_features(mut self) -> Self {
        self.preview_features = true;
        self
    }

    /// Configure whether object finalization is enabled (JEP 421 `--finalization=enabled|disabled`)
    #[must_use]
    pub fn finalization_enabled(mut self, finalization_enabled: bool) -> Self {
        self.finalization_enabled = finalization_enabled;
        self
    }

    /// Configure whether arbitrary raw host native memory access outside VM-managed allocations
    /// is permitted (defaults to `false`).
    ///
    /// Foreign host pointer access is also automatically enabled when `--enable-native-access`
    /// or `jdk.module.enable.native.access.*` is passed to the VM.
    #[must_use]
    pub fn allow_native_memory_access(mut self, allow_native_memory_access: bool) -> Self {
        self.allow_native_memory_access = allow_native_memory_access;
        self
    }

    /// Enable or disable `-Xcheck:jni` runtime JNI validation (defaults to `false`).
    ///
    /// Also enabled automatically when `-Xcheck:jni` is present in runtime arguments.
    #[must_use]
    pub fn check_jni(mut self, check_jni: bool) -> Self {
        self.check_jni = check_jni;
        self
    }

    /// Set the class verification mode
    #[must_use]
    pub fn verify_mode(mut self, verify_mode: VerifyMode) -> Self {
        self.verify_mode = verify_mode;
        self
    }

    /// Set the maximum size in bytes of each Java stack.
    ///
    /// The size is rounded down to a whole stored-value slot. Interpreted and compiled
    /// frames each consume one control slot plus their declared local-variable and
    /// operand-stack capacities.
    /// This logical budget does not measure native machine-stack consumption.
    #[must_use]
    pub fn max_java_stack_size(mut self, max_java_stack_size: usize) -> Self {
        self.max_java_stack_size = max_java_stack_size;
        self
    }

    /// Set the maximum managed heap size in bytes (`-Xmx`). Passing `0` or `usize::MAX`
    /// configures an unlimited heap.
    #[must_use]
    pub fn max_heap_size(mut self, max_heap_size: usize) -> Self {
        self.max_heap_size = if max_heap_size == 0 {
            usize::MAX
        } else {
            max_heap_size
        };
        self
    }

    /// Set the initial heap size hint in bytes (`-Xms`). Passing `0` leaves it unspecified.
    #[must_use]
    pub fn initial_heap_size(mut self, initial_heap_size: usize) -> Self {
        self.initial_heap_size = initial_heap_size;
        self
    }

    /// Set the maximum metaspace size in bytes (`-XX:MaxMetaspaceSize`). Passing `0` or
    /// `usize::MAX` configures unlimited metaspace.
    #[must_use]
    pub fn max_metaspace_size(mut self, max_metaspace_size: usize) -> Self {
        self.max_metaspace_size = if max_metaspace_size == 0 {
            usize::MAX
        } else {
            max_metaspace_size
        };
        self
    }

    /// Set the garbage collector
    ///
    /// If not set, the VM will create a default garbage collector.
    #[must_use]
    pub fn garbage_collector(mut self, garbage_collector: Arc<GarbageCollector>) -> Self {
        self.garbage_collector = Some(garbage_collector);
        self
    }

    /// Set the module path (-p or --module-path)
    #[must_use]
    pub fn module_path(mut self, paths: Vec<PathBuf>) -> Self {
        self.module_path = paths;
        self
    }

    /// Add a path to the module path
    #[must_use]
    pub fn add_module_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.module_path.push(path.into());
        self
    }

    /// Set the upgrade module path (--upgrade-module-path)
    #[must_use]
    pub fn upgrade_module_path(mut self, paths: Vec<PathBuf>) -> Self {
        self.upgrade_module_path = paths;
        self
    }

    /// Add a path to the upgrade module path
    #[must_use]
    pub fn add_upgrade_module_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.upgrade_module_path.push(path.into());
        self
    }

    /// Set the main module (--module or -m)
    #[must_use]
    pub fn main_module(mut self, main_module: MainModule) -> Self {
        self.main_module = Some(main_module);
        self
    }

    /// Set the additional modules to add (--add-modules)
    #[must_use]
    pub fn set_add_modules(mut self, modules: Vec<String>) -> Self {
        self.add_modules = modules;
        self
    }

    /// Add a module to the additional modules list (--add-modules)
    #[must_use]
    pub fn add_module(mut self, module: impl Into<String>) -> Self {
        self.add_modules.push(module.into());
        self
    }

    /// Set the modules to limit observability (--limit-modules)
    #[must_use]
    pub fn set_limit_modules(mut self, modules: AHashSet<String>) -> Self {
        self.limit_modules = modules;
        self
    }

    /// Add a module to the limit modules set (--limit-modules)
    #[must_use]
    pub fn limit_module(mut self, module: impl Into<String>) -> Self {
        self.limit_modules.insert(module.into());
        self
    }

    /// Set the read edges to add (--add-reads)
    #[must_use]
    pub fn set_add_reads(mut self, reads: Vec<ModuleRead>) -> Self {
        self.add_reads = reads;
        self
    }

    /// Add a read edge (--add-reads)
    #[must_use]
    pub fn add_read(mut self, read: ModuleRead) -> Self {
        self.add_reads.push(read);
        self
    }

    /// Set the exports to add (--add-exports)
    #[must_use]
    pub fn set_add_exports(mut self, exports: Vec<ModuleExport>) -> Self {
        self.add_exports = exports;
        self
    }

    /// Add an export (--add-exports)
    #[must_use]
    pub fn add_export(mut self, export: ModuleExport) -> Self {
        self.add_exports.push(export);
        self
    }

    /// Set the opens to add (--add-opens)
    #[must_use]
    pub fn set_add_opens(mut self, opens: Vec<ModuleOpens>) -> Self {
        self.add_opens = opens;
        self
    }

    /// Add an opens directive (--add-opens)
    #[must_use]
    pub fn add_opens(mut self, opens: ModuleOpens) -> Self {
        self.add_opens.push(opens);
        self
    }

    /// Set the patch modules (--patch-module)
    #[must_use]
    pub fn set_patch_modules(mut self, patches: Vec<ModulePatch>) -> Self {
        self.patch_modules = patches;
        self
    }

    /// Add a patch module (--patch-module)
    #[must_use]
    pub fn add_patch(mut self, patch: ModulePatch) -> Self {
        self.patch_modules.push(patch);
        self
    }

    /// Registers a synchronous custom intrinsic method for a Java `native` method.
    ///
    /// The `signature` uses JVM internal notation: `"pkg/Class.methodName(Args)Ret"`
    /// (for example, `"dev/example/Example.add(II)I"`). The handler may be a plain function or a
    /// capturing closure.
    ///
    /// # Validation Rules
    ///
    /// - Invalid signatures, `<init>`/`<clinit>`, and duplicate custom registrations fail in
    ///   [`build()`](Self::build) with [`ConfigurationError`].
    /// - Collisions with existing built-in intrinsics for the active Java release fail in
    ///   [`VM::new()`](crate::VM::new) with [`ConfigurationError`].
    /// - Attempting to bind a custom intrinsic to a non-native Java method fails with
    ///   [`JavaError::LinkageError`](crate::JavaError::LinkageError) when the class is linked or
    ///   the method is resolved/invoked.
    #[must_use]
    pub fn add_sync_intrinsic<S, F>(mut self, signature: S, handler: F) -> Self
    where
        S: Into<String>,
        F: Fn(Arc<Thread>, Parameters) -> Result<Option<Value>> + Send + Sync + 'static,
    {
        self.custom_intrinsics
            .push((signature.into(), CustomIntrinsic::sync(handler)));
        self
    }

    /// Registers an asynchronous custom intrinsic method for a Java `native` method.
    ///
    /// The `signature` uses JVM internal notation: `"pkg/Class.methodName(Args)Ret"`. Callers can
    /// pass an `async fn` or async closure directly without manual `Box::pin(...)`.
    ///
    /// See [`add_sync_intrinsic`](Self::add_sync_intrinsic) for validation rules.
    #[cfg(not(target_family = "wasm"))]
    #[must_use]
    pub fn add_async_intrinsic<S, F, Fut>(mut self, signature: S, handler: F) -> Self
    where
        S: Into<String>,
        F: Fn(Arc<Thread>, Parameters) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Option<Value>>> + Send + 'static,
    {
        self.custom_intrinsics
            .push((signature.into(), CustomIntrinsic::from_async(handler)));
        self
    }

    /// Registers an asynchronous custom intrinsic method for a Java `native` method.
    ///
    /// On WebAssembly targets, the returned future does not need to be `Send`.
    ///
    /// See [`add_sync_intrinsic`](Self::add_sync_intrinsic) for validation rules.
    #[cfg(target_family = "wasm")]
    #[must_use]
    pub fn add_async_intrinsic<S, F, Fut>(mut self, signature: S, handler: F) -> Self
    where
        S: Into<String>,
        F: Fn(Arc<Thread>, Parameters) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Option<Value>>> + 'static,
    {
        self.custom_intrinsics
            .push((signature.into(), CustomIntrinsic::from_async(handler)));
        self
    }

    /// Registers multiple custom intrinsic methods from an iterator of `(signature, handler)`
    /// pairs (such as a `Vec`, array, or `HashMap`).
    ///
    /// Duplicate signatures across calls or within the iterator are rejected by
    /// [`build()`](Self::build) with [`ConfigurationError`].
    #[must_use]
    pub fn add_intrinsics<I, S>(mut self, intrinsics: I) -> Self
    where
        I: IntoIterator<Item = (S, CustomIntrinsic)>,
        S: Into<String>,
    {
        for (signature, handler) in intrinsics {
            self.custom_intrinsics.push((signature.into(), handler));
        }
        self
    }

    /// Pre-registers a typed host resource on the VM's [`ResourceManager`](crate::ResourceManager).
    ///
    /// Custom intrinsics and host code can retrieve the resource via
    /// `thread.vm()?.resource_manager().get::<T>()`. Registering another value of the same type
    /// `T` replaces the previous entry.
    #[must_use]
    pub fn add_resource<T: Any + Send + Sync + 'static>(mut self, resource: T) -> Self {
        let entry = ResourceEntry::new(resource);
        self.resources.insert(entry.type_id(), entry);
        self
    }

    /// Set the standard input stream
    #[must_use]
    pub fn stdin(mut self, stdin: Arc<Mutex<dyn Read + Send + Sync>>) -> Self {
        self.stdin = stdin;
        self.stdin_redirected = true;
        self
    }

    /// Set the standard output stream
    #[must_use]
    pub fn stdout(mut self, stdout: Arc<Mutex<dyn Write + Send + Sync>>) -> Self {
        self.stdout = stdout;
        self.stdout_redirected = true;
        self
    }

    /// Set the standard error stream
    #[must_use]
    pub fn stderr(mut self, stderr: Arc<Mutex<dyn Write + Send + Sync>>) -> Self {
        self.stderr = stderr;
        self.stderr_redirected = true;
        self
    }

    /// Attach a display backend for headful AWT/Swing rendering and input.
    #[must_use]
    pub fn display_backend(mut self, display_backend: Arc<dyn DisplayBackend>) -> Self {
        self.display_backend = Some(display_backend);
        self
    }

    /// Configure the VM-level sandbox policy for Applets and JNLP execution.
    #[must_use]
    pub fn sandbox_policy(mut self, sandbox_policy: Arc<SandboxPolicy>) -> Self {
        self.sandbox_policy = Some(sandbox_policy);
        self
    }

    /// Configure the host bridge for WebAssembly dynamic JIT compilation.
    #[cfg(target_family = "wasm")]
    #[must_use]
    pub fn wasm_jit_host(mut self, host: Arc<dyn ristretto_jit::fast::WasmJitHost>) -> Self {
        self.wasm_jit_host = Some(host);
        self
    }

    /// Build the configuration
    ///
    /// # Errors
    ///
    /// An error will be returned if:
    /// - Both Java home and Java version are specified (mutually exclusive)
    /// - Stack or heap size limits are invalid
    /// - Any custom intrinsic has an invalid signature, targets `<init>`/`<clinit>`, or is
    ///   registered more than once
    pub fn build(self) -> Result<Configuration> {
        let max_java_stack_size =
            self.max_java_stack_size / JAVA_STACK_SLOT_SIZE * JAVA_STACK_SLOT_SIZE;
        if max_java_stack_size == 0 {
            return Err(InternalError(format!(
                "Maximum Java stack size must be at least {JAVA_STACK_SLOT_SIZE} bytes"
            )));
        }
        if self.max_heap_size != usize::MAX && self.initial_heap_size > self.max_heap_size {
            return Err(InternalError(format!(
                "Initial heap size ({}) exceeds maximum heap size ({})",
                self.initial_heap_size, self.max_heap_size
            )));
        }
        let class_path = self.class_path.unwrap_or_else(|| ClassPath::from(&["."]));

        let java_home = self.java_home;
        let java_version = if let Some(java_version) = self.java_version {
            if java_home.is_some() {
                return Err(InternalError(
                    "Cannot specify both Java home and version".to_string(),
                ));
            }
            Some(java_version)
        } else if java_home.is_none() {
            Some(DEFAULT_JAVA_VERSION.to_string())
        } else {
            None
        };

        let mut custom_intrinsics = AHashMap::with_capacity(self.custom_intrinsics.len());
        for (signature, handler) in self.custom_intrinsics {
            let _ = validate_custom_intrinsic_signature(&signature)?;
            if custom_intrinsics.contains_key(&signature) {
                return Err(ConfigurationError(format!(
                    "Duplicate custom intrinsic method '{signature}'"
                )));
            }
            custom_intrinsics.insert(signature, handler);
        }
        let resources = self.resources.into_values().collect();

        Ok(Configuration {
            class_path,
            bootstrap_class_path: self
                .bootstrap_class_path
                .unwrap_or_else(|| ClassPath::new(Vec::new())),
            main_class: self.main_class,
            jar: self.jar,
            java_home,
            java_version,
            class_data_archive: self.class_data_archive,
            share_mode: self.share_mode,
            system_properties: {
                #[cfg_attr(not(target_family = "wasm"), expect(unused_mut))]
                let mut system_properties = self.system_properties;
                // On WASM the runtime image (lib/modules) cannot be opened through the unix
                // `FileChannel`/`open0` syscalls, but it can be read via the memory-mapped
                // `NativeImageBuffer.getNativeMap` path. `jdk.image.map.all` forces the JDK's
                // `BasicImageReader` to use that mapping (the default is off for 32-bit data
                // models, which WASM reports), enabling boot-module resource loading on WASM.
                #[cfg(target_family = "wasm")]
                system_properties
                    .entry("jdk.image.map.all".to_string())
                    .or_insert_with(|| "true".to_string());
                system_properties
            },
            runtime_arguments: self.runtime_arguments,
            assertions: self.assertion_configuration,
            java_agents: self.java_agents,
            jdwp: self.jdwp,
            native_agents: self.native_agents,
            interpreted: self.interpreted,
            batch_compilation: self.batch_compilation,
            preview_features: self.preview_features,
            finalization_enabled: self.finalization_enabled,
            allow_native_memory_access: self.allow_native_memory_access,
            check_jni: self.check_jni,
            verify_mode: self.verify_mode,
            max_java_stack_size,
            max_heap_size: self.max_heap_size,
            initial_heap_size: self.initial_heap_size,
            max_metaspace_size: self.max_metaspace_size,
            garbage_collector: self.garbage_collector,
            module_path: self.module_path,
            upgrade_module_path: self.upgrade_module_path,
            main_module: self.main_module,
            add_modules: self.add_modules,
            limit_modules: self.limit_modules,
            add_reads: self.add_reads,
            add_exports: self.add_exports,
            add_opens: self.add_opens,
            patch_modules: self.patch_modules,
            custom_intrinsics,
            resources,
            stdin: self.stdin,
            stdout: self.stdout,
            stderr: self.stderr,
            stdin_redirected: self.stdin_redirected,
            stdout_redirected: self.stdout_redirected,
            stderr_redirected: self.stderr_redirected,
            display_backend: self.display_backend,
            sandbox_policy: self
                .sandbox_policy
                .unwrap_or_else(|| Arc::new(SandboxPolicy::unrestricted())),
            #[cfg(target_family = "wasm")]
            wasm_jit_host: self.wasm_jit_host,
        })
    }
}

#[expect(clippy::missing_fields_in_debug)]
impl Debug for ConfigurationBuilder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConfigurationBuilder")
            .field("class_path", &self.class_path)
            .field("bootstrap_class_path", &self.bootstrap_class_path)
            .field("main_class", &self.main_class)
            .field("jar", &self.jar)
            .field("java_home", &self.java_home)
            .field("java_version", &self.java_version)
            .field("system_properties", &self.system_properties)
            .field("runtime_arguments", &self.runtime_arguments)
            .field("assertion_configuration", &self.assertion_configuration)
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

impl Default for ConfigurationBuilder {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classloader::DEFAULT_JAVA_VERSION;

    #[test]
    fn test_new() {
        let builder = ConfigurationBuilder::new();
        let config = builder.build().unwrap();
        assert_eq!(&ClassPath::from(&["."]), config.class_path());
    }

    #[test]
    fn test_default() {
        let builder = ConfigurationBuilder::default();
        let config = builder.build().unwrap();
        assert_eq!(
            Some(&DEFAULT_JAVA_VERSION.to_string()),
            config.java_version()
        );
    }

    #[test]
    fn test_class_path() {
        let config = ConfigurationBuilder::new()
            .class_path(ClassPath::from(&["/lib", "/classes"]))
            .build()
            .unwrap();
        let cp_str = config.class_path().to_string();
        assert!(cp_str.contains("lib"));
    }

    #[test]
    fn test_main_class() {
        let config = ConfigurationBuilder::new()
            .main_class("com.example.Main")
            .build()
            .unwrap();
        assert_eq!(Some(&"com.example.Main".to_string()), config.main_class());
    }

    #[test]
    fn test_jar() {
        let config = ConfigurationBuilder::new()
            .jar(PathBuf::from("/path/to/app.jar"))
            .build()
            .unwrap();
        assert_eq!(Some(&PathBuf::from("/path/to/app.jar")), config.jar());
    }

    #[test]
    fn test_java_home() {
        let config = ConfigurationBuilder::new()
            .java_home(PathBuf::from("/usr/lib/jvm/java-21"))
            .build()
            .unwrap();
        assert_eq!(
            Some(&PathBuf::from("/usr/lib/jvm/java-21")),
            config.java_home()
        );
        assert!(config.java_version().is_none());
    }

    #[test]
    fn test_java_version() {
        let config = ConfigurationBuilder::new()
            .java_version("21")
            .build()
            .unwrap();
        assert_eq!(Some(&"21".to_string()), config.java_version());
    }

    #[test]
    fn test_java_home_and_version_error() {
        let result = ConfigurationBuilder::new()
            .java_home(PathBuf::from("/jvm"))
            .java_version("21")
            .build();
        assert!(result.is_err());
    }

    #[test]
    fn test_add_system_property() {
        let config = ConfigurationBuilder::new()
            .add_system_property("key", "value")
            .build()
            .unwrap();
        assert_eq!(
            Some(&"value".to_string()),
            config.system_properties().get("key")
        );
    }

    #[test]
    fn test_system_properties() {
        let mut props = AHashMap::default();
        props.insert("k1".to_string(), "v1".to_string());
        props.insert("k2".to_string(), "v2".to_string());

        let config = ConfigurationBuilder::new()
            .system_properties(props)
            .build()
            .unwrap();
        assert_eq!(
            Some(&"v1".to_string()),
            config.system_properties().get("k1")
        );
        assert_eq!(
            Some(&"v2".to_string()),
            config.system_properties().get("k2")
        );
        #[cfg(target_family = "wasm")]
        assert_eq!(
            Some(&"true".to_string()),
            config.system_properties().get("jdk.image.map.all")
        );
        #[cfg(not(target_family = "wasm"))]
        assert_eq!(2, config.system_properties().len());
    }

    #[test]
    fn test_interpreted() {
        let config = ConfigurationBuilder::new()
            .interpreted(true)
            .build()
            .unwrap();
        assert!(config.interpreted());
    }

    #[test]
    fn test_batch_compilation() {
        let config = ConfigurationBuilder::new()
            .batch_compilation(false)
            .build()
            .unwrap();
        assert!(!config.batch_compilation());
    }

    #[test]
    fn test_preview_features() {
        let config = ConfigurationBuilder::new()
            .preview_features()
            .build()
            .unwrap();
        assert!(config.preview_features());
    }

    #[test]
    fn test_verify_mode() {
        let config = ConfigurationBuilder::new()
            .verify_mode(VerifyMode::None)
            .build()
            .unwrap();
        assert_eq!(VerifyMode::None, config.verify_mode());
    }

    #[test]
    fn test_max_java_stack_size() {
        let requested_size = JAVA_STACK_SLOT_SIZE * 1_024 + 3;
        let config = ConfigurationBuilder::new()
            .max_java_stack_size(requested_size)
            .build()
            .unwrap();
        assert_eq!(JAVA_STACK_SLOT_SIZE * 1_024, config.max_java_stack_size());
    }

    #[test]
    fn test_max_java_stack_size_default() {
        let config = ConfigurationBuilder::new().build().unwrap();
        assert_eq!(DEFAULT_MAX_JAVA_STACK_SIZE, config.max_java_stack_size());
    }

    #[test]
    fn test_max_java_stack_size_less_than_one_slot() {
        let result = ConfigurationBuilder::new()
            .max_java_stack_size(JAVA_STACK_SLOT_SIZE - 1)
            .build();
        assert!(result.is_err());
    }

    #[test]
    fn test_module_path() {
        let config = ConfigurationBuilder::new()
            .module_path(vec![PathBuf::from("/mods")])
            .build()
            .unwrap();
        assert_eq!(1, config.module_path().len());
    }

    #[test]
    fn test_add_module_path() {
        let config = ConfigurationBuilder::new()
            .add_module_path("/mods1")
            .add_module_path("/mods2")
            .build()
            .unwrap();
        assert_eq!(2, config.module_path().len());
    }

    #[test]
    fn test_upgrade_module_path() {
        let config = ConfigurationBuilder::new()
            .upgrade_module_path(vec![PathBuf::from("/upgrade")])
            .build()
            .unwrap();
        assert_eq!(1, config.upgrade_module_path().len());
    }

    #[test]
    fn test_add_upgrade_module_path() {
        let config = ConfigurationBuilder::new()
            .add_upgrade_module_path("/upgrade1")
            .add_upgrade_module_path("/upgrade2")
            .build()
            .unwrap();
        assert_eq!(2, config.upgrade_module_path().len());
    }

    #[test]
    fn test_main_module() {
        let config = ConfigurationBuilder::new()
            .main_module(MainModule::new("my.module"))
            .build()
            .unwrap();
        assert!(config.is_module_mode());
        assert_eq!(Some("my.module"), config.main_module_name());
    }

    #[test]
    fn test_set_add_modules() {
        let config = ConfigurationBuilder::new()
            .set_add_modules(vec!["java.sql".to_string(), "java.xml".to_string()])
            .build()
            .unwrap();
        assert_eq!(2, config.add_modules().len());
    }

    #[test]
    fn test_add_module() {
        let config = ConfigurationBuilder::new()
            .add_module("java.sql")
            .add_module("java.xml")
            .build()
            .unwrap();
        assert_eq!(2, config.add_modules().len());
    }

    #[test]
    fn test_set_limit_modules() {
        let mut modules = AHashSet::default();
        modules.insert("java.base".to_string());

        let config = ConfigurationBuilder::new()
            .set_limit_modules(modules)
            .build()
            .unwrap();
        assert_eq!(1, config.limit_modules().len());
    }

    #[test]
    fn test_limit_module() {
        let config = ConfigurationBuilder::new()
            .limit_module("java.base")
            .limit_module("java.logging")
            .build()
            .unwrap();
        assert_eq!(2, config.limit_modules().len());
    }

    #[test]
    fn test_set_add_reads() {
        let config = ConfigurationBuilder::new()
            .set_add_reads(vec![ModuleRead::new("my.module", "java.sql")])
            .build()
            .unwrap();
        assert_eq!(1, config.add_reads().len());
    }

    #[test]
    fn test_add_read() {
        let config = ConfigurationBuilder::new()
            .add_read(ModuleRead::new("my.module", "java.sql"))
            .add_read(ModuleRead::new("my.module", "java.xml"))
            .build()
            .unwrap();
        assert_eq!(2, config.add_reads().len());
    }

    #[test]
    fn test_set_add_exports() {
        let config = ConfigurationBuilder::new()
            .set_add_exports(vec![ModuleExport::new(
                "java.base",
                "java.lang",
                "ALL-UNNAMED",
            )])
            .build()
            .unwrap();
        assert_eq!(1, config.add_exports().len());
    }

    #[test]
    fn test_add_export() {
        let config = ConfigurationBuilder::new()
            .add_export(ModuleExport::new("java.base", "java.lang", "my.module"))
            .build()
            .unwrap();
        assert_eq!(1, config.add_exports().len());
    }

    #[test]
    fn test_set_add_opens() {
        let config = ConfigurationBuilder::new()
            .set_add_opens(vec![ModuleOpens::new(
                "java.base",
                "java.lang.reflect",
                "ALL-UNNAMED",
            )])
            .build()
            .unwrap();
        assert_eq!(1, config.add_opens().len());
    }

    #[test]
    fn test_add_opens() {
        let config = ConfigurationBuilder::new()
            .add_opens(ModuleOpens::new(
                "java.base",
                "java.lang.reflect",
                "my.module",
            ))
            .build()
            .unwrap();
        assert_eq!(1, config.add_opens().len());
    }

    #[test]
    fn test_set_patch_modules() {
        let config = ConfigurationBuilder::new()
            .set_patch_modules(vec![ModulePatch::new("java.base", "/patch")])
            .build()
            .unwrap();
        assert_eq!(1, config.patch_modules().len());
    }

    #[test]
    fn test_add_patch() {
        let config = ConfigurationBuilder::new()
            .add_patch(ModulePatch::new("java.base", "/patch"))
            .build()
            .unwrap();
        assert_eq!(1, config.patch_modules().len());
    }

    #[test]
    fn test_debug() {
        let builder = ConfigurationBuilder::new().main_class("com.example.Main");
        let debug_str = format!("{builder:?}");
        assert!(debug_str.contains("ConfigurationBuilder"));
        assert!(debug_str.contains("com.example.Main"));
    }

    #[test]
    fn test_bootstrap_class_path() {
        let mut config = ConfigurationBuilder::new()
            .bootstrap_class_path(ClassPath::from(&["boot.jar"]))
            .build()
            .unwrap();
        assert_eq!(
            &ClassPath::from(&["boot.jar"]),
            config.bootstrap_class_path()
        );
        config.prepend_bootstrap_class_path("tools.jar");
        assert_eq!(
            &ClassPath::from(&["tools.jar", "boot.jar"]),
            config.bootstrap_class_path()
        );
    }

    #[test]
    fn test_full_configuration() {
        let config = ConfigurationBuilder::new()
            .class_path(ClassPath::from(&["."]))
            .main_class("com.example.Main")
            .java_version("21")
            .add_system_property("user.name", "test")
            .interpreted(false)
            .batch_compilation(true)
            .preview_features()
            .verify_mode(VerifyMode::All)
            .module_path(vec![PathBuf::from("/mods")])
            .main_module(MainModule::with_main_class("my.module", "Main"))
            .add_module("java.sql")
            .limit_module("java.base")
            .add_read(ModuleRead::new("my.module", "java.sql"))
            .add_export(ModuleExport::new("java.base", "java.lang", "ALL-UNNAMED"))
            .add_opens(ModuleOpens::new(
                "java.base",
                "java.lang.reflect",
                "ALL-UNNAMED",
            ))
            .add_patch(ModulePatch::new("java.base", "/patch"))
            .build()
            .unwrap();

        assert!(config.preview_features());
        assert!(config.is_module_mode());
        assert_eq!(1, config.module_path().len());
        assert_eq!(1, config.add_modules().len());
        assert_eq!(1, config.limit_modules().len());
        assert_eq!(1, config.add_reads().len());
        assert_eq!(1, config.add_exports().len());
        assert_eq!(1, config.add_opens().len());
        assert_eq!(1, config.patch_modules().len());
    }

    #[test]
    fn test_heap_and_metaspace_limits_and_validation() {
        let default_cfg = ConfigurationBuilder::new().build().unwrap();
        assert_eq!(default_cfg.max_heap_size(), usize::MAX);
        assert_eq!(default_cfg.initial_heap_size(), 0);
        assert_eq!(default_cfg.max_metaspace_size(), usize::MAX);

        let bounded = ConfigurationBuilder::new()
            .initial_heap_size(8 * 1024 * 1024)
            .max_heap_size(32 * 1024 * 1024)
            .max_metaspace_size(16 * 1024 * 1024)
            .build()
            .unwrap();
        assert_eq!(bounded.initial_heap_size(), 8 * 1024 * 1024);
        assert_eq!(bounded.max_heap_size(), 32 * 1024 * 1024);
        assert_eq!(bounded.max_metaspace_size(), 16 * 1024 * 1024);

        // Zero means unlimited for max_heap_size and max_metaspace_size.
        let unlimited = ConfigurationBuilder::new()
            .initial_heap_size(32 * 1024 * 1024)
            .max_heap_size(0)
            .max_metaspace_size(0)
            .build()
            .unwrap();
        assert_eq!(unlimited.max_heap_size(), usize::MAX);
        assert_eq!(unlimited.max_metaspace_size(), usize::MAX);
        assert_eq!(unlimited.initial_heap_size(), 32 * 1024 * 1024);

        // Xms > Xmx when Xmx is bounded must fail.
        let invalid = ConfigurationBuilder::new()
            .initial_heap_size(64 * 1024 * 1024)
            .max_heap_size(16 * 1024 * 1024)
            .build();
        assert!(invalid.is_err());
    }

    #[test]
    fn test_custom_intrinsics_and_resources() -> Result<()> {
        let bulk = vec![(
            "dev/example/Bulk.compute(I)I",
            CustomIntrinsic::sync(|_, _| Ok(None)),
        )];
        let builder = ConfigurationBuilder::new()
            .add_sync_intrinsic("dev/example/Demo.syncCall(II)I", |_, _| Ok(None))
            .add_async_intrinsic("dev/example/Demo.asyncCall()V", |_, _| async { Ok(None) })
            .add_intrinsics(bulk)
            .add_resource("first".to_string())
            .add_resource("second".to_string())
            .add_resource(42u32);
        let builder_debug = format!("{builder:?}");
        assert!(builder_debug.contains("custom_intrinsics"));
        assert!(builder_debug.contains("resources"));
        let mut config = builder.build()?;

        assert_eq!(config.custom_intrinsics().len(), 3);
        assert!(
            config
                .custom_intrinsics()
                .get("dev/example/Demo.syncCall(II)I")
                .is_some_and(CustomIntrinsic::is_sync)
        );
        assert!(
            config
                .custom_intrinsics()
                .get("dev/example/Demo.asyncCall()V")
                .is_some_and(CustomIntrinsic::is_async)
        );
        assert_eq!(config.take_resources().len(), 2);
        assert!(config.take_resources().is_empty());
        let debug_str = format!("{config:?}");
        assert!(debug_str.contains("custom_intrinsics"));
        assert!(debug_str.contains("dev/example/Demo.syncCall(II)I"));
        Ok(())
    }

    #[test]
    fn test_duplicate_custom_intrinsic_errors() {
        let err = ConfigurationBuilder::new()
            .add_sync_intrinsic("dev/example/Dup.call()V", |_, _| Ok(None))
            .add_async_intrinsic("dev/example/Dup.call()V", |_, _| async { Ok(None) })
            .build()
            .expect_err("duplicate custom intrinsic must error");
        assert!(matches!(err, ConfigurationError(_)));
        assert!(err.to_string().contains("Duplicate custom intrinsic"));

        let err = ConfigurationBuilder::new()
            .add_intrinsics([
                (
                    "dev/example/Dup.bulk()V",
                    CustomIntrinsic::sync(|_, _| Ok(None)),
                ),
                (
                    "dev/example/Dup.bulk()V",
                    CustomIntrinsic::sync(|_, _| Ok(None)),
                ),
            ])
            .build()
            .expect_err("duplicate custom intrinsic in bulk iterator must error");
        assert!(matches!(err, ConfigurationError(_)));
    }

    #[test]
    fn test_invalid_custom_intrinsic_signature_errors() {
        for bad_sig in [
            "dev.example.Bad.call()V",
            "dev/example/Bad.<init>()V",
            "dev/example/Bad.<clinit>()V",
            "dev/example/Bad.call(Q)V",
            "missingDot()V",
        ] {
            let err = ConfigurationBuilder::new()
                .add_sync_intrinsic(bad_sig, |_, _| Ok(None))
                .build()
                .expect_err(&format!("expected '{bad_sig}' to fail build"));
            assert!(matches!(err, ConfigurationError(_)));
        }
    }
}
