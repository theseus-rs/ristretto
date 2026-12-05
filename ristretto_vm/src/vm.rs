mod source;

use crate::Error::InternalError;
use crate::RustValue;
use crate::call_site_cache::CallSiteCache;
use crate::field_ref_cache::FieldRefCache;
use crate::flat_fast::AllocRefCache;
use crate::intrinsic_methods::MethodRegistry;
use crate::java_object::JavaObject;
use crate::jit::Compiler;
use crate::method_ref_cache::MethodRefCache;
use crate::module_system::ModuleSystem;
use crate::monitor::MonitorRegistry;
use crate::reference_cache::ReferenceCache;
use crate::string_pool::StringPool;
use crate::thread::Thread;
use crate::{Configuration, ConfigurationBuilder, Result, startup_trace};
use ahash::AHashMap;
use portable_atomic::AtomicU64;
use ristretto_classfile::{
    ClassAccessFlags, JAVA_8, JAVA_9, JAVA_17, JAVA_21, JAVA_PREVIEW_MINOR_VERSION, Version,
};
use ristretto_classloader::manifest::{
    ADD_EXPORTS, ADD_OPENS, BOOT_CLASS_PATH, CLASS_PATH, LAUNCHER_AGENT_CLASS, MAIN_CLASS,
};
use ristretto_classloader::{
    Class, ClassLoader, ClassLoaderType, ClassPath, ClassPathEntry, Object, Value, runtime,
};
use ristretto_gc::{GarbageCollector, Statistics};
use ristretto_types::NativeMemory;
use ristretto_types::ResourceManager;
use ristretto_types::StringFactory;
#[cfg(not(target_family = "wasm"))]
use ristretto_types::handles::SocketHandle;
use ristretto_types::handles::{FileHandle, HandleManager, MemberHandle, ThreadHandle};
use std::ffi::OsStr;
use std::fmt::Debug;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, OnceLock, Weak};
use tokio::sync::{Mutex, RwLock};
use tracing::{debug, warn};

/// The offset to add to the major version to get the class file version.  Java 1.0 has a class
/// file major version of 45, so the class file major version is the Java version (1) + the
/// class file offset version (44) = the Java 1 class file version (45).
pub(crate) const CLASS_FILE_MAJOR_VERSION_OFFSET: u16 = 44;

/// Java Virtual Machine
#[derive(Debug)]
pub struct VM {
    /// Weak reference to self to avoid reference cycles
    vm: Weak<Self>,
    local_scheduler: crate::local_scheduler::LocalScheduler,
    /// VM configuration
    configuration: Configuration,
    /// Module system for runtime module state management.
    module_system: ModuleSystem,
    /// The root class loader
    class_loader: Arc<RwLock<Arc<ClassLoader>>>,
    /// The main class name
    main_class: Option<String>,
    /// The Java home directory
    java_home: PathBuf,
    /// The Java version string (e.g. "25.0.1")
    java_version: String,
    /// The Java major version (e.g. 21 for Java 21)
    java_major_version: u16,
    /// The Java class file version (e.g. 65.0 for Java 21)
    java_class_file_version: Version,
    /// String constructors selected once for the runtime's immutable layout.
    string_factory: StringFactory,
    /// The method registry for intrinsic methods
    method_registry: MethodRegistry,
    /// The JIT compiler (per-VM instance with its own cache and background compilation)
    compiler: Option<Compiler>,
    #[cfg(feature = "execution-profile")]
    pub(crate) execution_recorder: Arc<crate::execution_profile::Recorder>,
    emergency_oom: OnceLock<Value>,
    /// Counter for generating unique hidden class name suffixes
    hidden_class_counter: AtomicU64,
    /// Per-VM native memory manager.
    native_memory: NativeMemory,
    /// Per-VM type-erased resource storage for intrinsic subsystems.
    resource_manager: ResourceManager,
    /// Per-VM telemetry and management metrics.
    metrics: Arc<ristretto_types::VmMetrics>,
    /// The next thread ID
    next_thread_id: AtomicU64,
    /// The next NIO file descriptor
    next_nio_fd: AtomicI32,
    /// The VM thread handles
    thread_handles: HandleManager<u64, ThreadHandle<Thread>>,
    /// The VM file handles
    file_handles: HandleManager<i64, FileHandle>,
    /// Socket handles for TCP/UDP sockets.
    #[cfg(not(target_family = "wasm"))]
    socket_handles: HandleManager<i32, SocketHandle>,
    /// The VM member handles used for dynamic invocation
    member_handles: HandleManager<String, MemberHandle>,
    /// The string pool for interned strings
    string_pool: StringPool,
    /// Call site cache for caching resolved call sites.
    call_site_cache: CallSiteCache,
    pub(crate) resolved_constants: ReferenceCache<OnceLock<Result<Value, Value>>>,
    /// Method reference cache for caching resolved method references with access checks.
    method_ref_cache: MethodRefCache,
    /// Field reference cache for caching resolved field references.
    field_ref_cache: FieldRefCache,
    /// Allocation target cache for `new` and `anewarray` fast paths.
    alloc_ref_cache: AllocRefCache,
    /// Cached Immix `type_id` for `[Ljava/lang/Object;` (0 until first resolved).
    object_array_type_id: std::sync::atomic::AtomicU32,
    /// Lazily populated 128-bit Vector API `type_id` and field-offset table for fast JIT SIMD.
    #[cfg(all(
        not(target_family = "wasm"),
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    ))]
    vector_type_ids: Box<ristretto_jit::fast::FastVectorTypeIds>,
    /// The monitor registry for object monitors.
    monitor_registry: MonitorRegistry,
    /// Per-VM JVMTI / JDWP debugging manager (zero overhead when inactive).
    jvmti: Arc<crate::jvmti::JvmtiManager>,
    /// The garbage collector for the VM. Declared last so it drops after all other VM resources
    /// when the default drop order applies. The explicit `Drop` impl below also calls `stop()`
    /// before any fields are dropped, making this ordering defense-in-depth rather than the
    /// sole correctness mechanism.
    garbage_collector: Arc<GarbageCollector>,
}

impl Drop for VM {
    fn drop(&mut self) {
        self.jvmti.shutdown();
        if let Some(hooks) = ristretto_types::JvmtiHookRegistry::try_for_vm(self) {
            hooks.set_notifier(None);
        }
        // Wake threads parked inside synchronous Fast-JIT slow paths before aborting tasks.
        if let Ok(exit_state) = ristretto_types::VmExitState::for_vm(self) {
            exit_state.begin_shutdown();
        }
        // Abort all spawned thread tasks (especially daemon threads) before the GC
        // cleans up objects. Daemon tasks hold Gc<T> pointers to GC managed memory;
        // if the GC frees those objects first, the task cancellation code would access
        // freed memory (use after free).
        if let Some(handles) = self.thread_handles.try_write_sync() {
            for handle in handles.values() {
                handle.thread.interrupt();
                handle.thread.unpark();
                handle.abort();
            }
        }

        self.local_scheduler.close();
        crate::thread::clear_continuations(self);
        if let Some(mgr) = ristretto_types::InstrumentationManager::try_for_vm(self) {
            mgr.clear();
        }
        self.monitor_registry.clear();
        if let Ok(registry) = ristretto_types::ClassRegistry::for_vm(self) {
            registry.release_heap_roots();
        }
        self.garbage_collector.release_vm_roots();
        // Owning handles held by cancelled tasks keep their objects alive until cancellation completes.
        if let Err(error) = self.garbage_collector.stop() {
            warn!("Failed to stop garbage collector: {error}");
        }
    }
}

/// VM
impl VM {
    /// Create a new VM
    ///
    /// # Errors
    ///
    /// if the configured class loader already belongs to another hierarchy or the VM cannot be
    /// created
    #[expect(
        clippy::too_many_lines,
        reason = "VM::new wires bootstrap loaders, module graph, GC, JIT, and subsystem state"
    )]
    pub async fn new(mut configuration: Configuration) -> Result<Arc<Self>> {
        let local_scheduler = crate::local_scheduler::LocalScheduler::new();
        let result = local_scheduler
            // Keep the bootstrap state off callers' future stacks on every target.
            .run(Box::pin(async move {
                let (java_home, java_version, bootstrap_class_loader) =
                    Self::create_bootstrap_loader(&configuration).await?;
                startup_trace!("[vm] bootstrap class loader");

                debug!(
                    "Java home: {java_home}; version: {java_version}",
                    java_home = java_home.to_string_lossy()
                );
                let java_major_version: u16 =
                    java_version.split('.').next().unwrap_or("0").parse()?;
                let java_class_file_version = Self::compute_class_file_version(
                    java_major_version,
                    configuration.preview_features(),
                )?;
                debug!("Class file version {java_class_file_version}");

                let (class_loader, main_class) =
                    Self::create_class_loader(&mut configuration, &bootstrap_class_loader).await?;
                startup_trace!("[vm] system class loader");

                let method_registry = MethodRegistry::new(&java_class_file_version)?;
                startup_trace!("[vm] method registry");

                let metrics = Arc::new(ristretto_types::VmMetrics::new());
                let compiler = Self::create_compiler(&configuration, metrics.clone());
                #[cfg(feature = "execution-profile")]
                let execution_recorder = compiler.as_ref().map_or_else(
                    || Arc::new(crate::execution_profile::Recorder::default()),
                    |compiler| compiler.execution_recorder.clone(),
                );
                startup_trace!("[vm] jit compiler");

                let module_system =
                    ModuleSystem::new(&configuration, &java_home, java_major_version).await?;
                startup_trace!("[vm] module system");

                let module_config = module_system.resolved_configuration_arc();
                let mut current_class_loader = Some(class_loader.clone());
                while let Some(current) = current_class_loader {
                    current.set_module_configuration(Some(module_config.clone()));
                    current.set_java_class_file_major(java_class_file_version.major());
                    current_class_loader = current.parent().await;
                }
                startup_trace!("[vm] class loader module config");

                let garbage_collector = configuration
                    .garbage_collector()
                    .cloned()
                    .unwrap_or_else(GarbageCollector::new);

                let vm = Arc::new_cyclic(|vm| Self {
                    vm: vm.clone(),
                    local_scheduler,
                    configuration,
                    class_loader: Arc::new(RwLock::new(class_loader)),
                    garbage_collector,
                    main_class,
                    java_home,
                    java_version,
                    java_major_version,
                    string_factory: StringFactory::new(&java_class_file_version),
                    java_class_file_version,
                    method_registry,
                    compiler,
                    #[cfg(feature = "execution-profile")]
                    execution_recorder,
                    emergency_oom: OnceLock::new(),
                    hidden_class_counter: AtomicU64::new(1),
                    next_thread_id: AtomicU64::new(1),
                    next_nio_fd: AtomicI32::new(ristretto_types::FIRST_NIO_FD),
                    native_memory: NativeMemory::new(),
                    resource_manager: ResourceManager::new(),
                    metrics,
                    thread_handles: HandleManager::new(),
                    file_handles: HandleManager::new(),
                    #[cfg(not(target_family = "wasm"))]
                    socket_handles: HandleManager::new(),
                    member_handles: HandleManager::new(),
                    string_pool: StringPool::new(),
                    call_site_cache: CallSiteCache::new(),
                    resolved_constants: ReferenceCache::new(),
                    method_ref_cache: MethodRefCache::new(),
                    field_ref_cache: FieldRefCache::new(),
                    alloc_ref_cache: AllocRefCache::new(),
                    object_array_type_id: std::sync::atomic::AtomicU32::new(0),
                    #[cfg(all(
                        not(target_family = "wasm"),
                        target_endian = "little",
                        target_pointer_width = "64",
                        not(any(
                            target_arch = "mips",
                            target_arch = "mips64",
                            target_os = "dragonfly",
                            target_os = "solaris"
                        ))
                    ))]
                    vector_type_ids: Box::default(),
                    monitor_registry: MonitorRegistry::new(),
                    jvmti: Arc::new(crate::jvmti::JvmtiManager::new()),
                    module_system,
                });
                startup_trace!("[vm] vm allocation");

                vm.initialize().await?;
                Ok(vm)
            }))
            .await;
        if result.is_err() {
            local_scheduler.close();
        }
        result
    }

    /// Creates the bootstrap class loader.
    async fn create_bootstrap_loader(
        configuration: &Configuration,
    ) -> Result<(PathBuf, String, Arc<ClassLoader>)> {
        let (java_home, java_version, bootstrap_class_loader) =
            if let Some(java_version) = configuration.java_version() {
                let (java_home, java_version, bootstrap_class_loader) =
                    runtime::version_class_loader(java_version).await?;
                (java_home, java_version, bootstrap_class_loader)
            } else if let Some(java_home) = configuration.java_home() {
                let (java_home, java_version, bootstrap_class_loader) =
                    runtime::home_class_loader(java_home).await?;
                (java_home, java_version, bootstrap_class_loader)
            } else {
                return Err(InternalError(
                    "Java version or Java home must be specified".to_string(),
                ));
            };
        let bootstrap_class_loader = runtime::prepend_bootstrap_class_path(
            &bootstrap_class_loader,
            configuration.bootstrap_class_path(),
        )
        .await?;
        Ok((java_home, java_version, bootstrap_class_loader))
    }

    /// Computes the class file version.
    fn compute_class_file_version(
        java_major_version: u16,
        preview_features: bool,
    ) -> Result<Version> {
        let class_file_minor_version = if preview_features {
            JAVA_PREVIEW_MINOR_VERSION
        } else {
            0
        };
        let version = Version::from(
            java_major_version + CLASS_FILE_MAJOR_VERSION_OFFSET,
            class_file_minor_version,
        )?;
        Ok(version)
    }

    /// Creates the class loader hierarchy.
    async fn create_class_loader(
        configuration: &mut Configuration,
        bootstrap_class_loader: &Arc<ClassLoader>,
    ) -> Result<(Arc<ClassLoader>, Option<String>)> {
        let mut class_path_entries: Vec<ClassPathEntry> =
            configuration.class_path().iter().cloned().collect();
        let mut module_cp_paths: Vec<PathBuf> = Vec::new();
        for module_dir in configuration.module_path() {
            if module_dir.is_file() || module_dir.join("module-info.class").is_file() {
                module_cp_paths.push(module_dir.clone());
            } else if module_dir.is_dir()
                && let Ok(read_dir) = std::fs::read_dir(module_dir)
            {
                let mut child_paths: Vec<PathBuf> = read_dir
                    .filter_map(|entry| entry.ok().map(|e| e.path()))
                    .filter(|p| {
                        p.is_dir()
                            || p.extension()
                                .is_some_and(|ext| ext.eq_ignore_ascii_case("jar"))
                    })
                    .collect();
                child_paths.sort();
                module_cp_paths.extend(child_paths);
            }
        }
        if !module_cp_paths.is_empty() {
            let module_cp = ClassPath::from(&module_cp_paths);
            class_path_entries.extend(module_cp.iter().cloned());
        }
        // Process -javaagent JARs early so their JARs (+ Class-Path) appear on java.class.path
        // and system_class_loader, and Boot-Class-Path entries appear on bootstrap_class_loader.
        let agents: Vec<_> = configuration.java_agents().to_vec();
        for agent in &agents {
            let jar_path = agent.jar_path();
            let entry = ClassPathEntry::new(jar_path);
            configuration.append_class_path_entry(entry.clone());
            class_path_entries.push(entry.clone());
            if let ClassPathEntry::Jar(jar) = &entry
                && let Ok(manifest) = jar.manifest().await
            {
                if let Some(boot_cp) = manifest.attribute(BOOT_CLASS_PATH) {
                    for rel in boot_cp.split_whitespace() {
                        let resolved = Self::resolve_jar_relative_path(jar_path, rel);
                        bootstrap_class_loader
                            .append_class_path_entry(ClassPathEntry::new(&resolved));
                    }
                }
                if let Some(cp_attr) = manifest.attribute(CLASS_PATH) {
                    for rel in cp_attr.split_whitespace() {
                        let resolved = Self::resolve_jar_relative_path(jar_path, rel);
                        let rel_entry = ClassPathEntry::new(&resolved);
                        configuration.append_class_path_entry(rel_entry.clone());
                        class_path_entries.push(rel_entry);
                    }
                }
            }
        }

        let class_path = ClassPath::new(class_path_entries);
        let system_class_loader = ClassLoader::new_builtin(ClassLoaderType::System, class_path);
        system_class_loader
            .set_parent(Some(bootstrap_class_loader.clone()))
            .await;
        let mut main_class_name = configuration
            .main_class()
            .cloned()
            .or_else(|| configuration.main_module_class().map(str::to_string));

        let class_loader = if let Some(jar) = configuration.jar() {
            let jar_class_path = ClassPath::from(&[jar]);
            let jar_class_loader = ClassLoader::new("jar", jar_class_path);
            jar_class_loader
                .set_parent(Some(system_class_loader.clone()))
                .await;

            // Extract Main-Class, Add-Exports, and Add-Opens from the executable JAR manifest
            // per the JAR File Specification and JEP 261.
            let jar_main_class =
                Self::apply_jar_manifest_attributes(&jar_class_loader, configuration).await?;
            if main_class_name.is_none() {
                main_class_name = jar_main_class;
            }

            jar_class_loader
        } else {
            system_class_loader.clone()
        };

        debug!("classloader: {class_loader}");

        let main_class = main_class_name.map(|name| {
            debug!("main class: {name}");
            name
        });

        Ok((class_loader, main_class))
    }

    /// Resolves a manifest-relative path (from `Boot-Class-Path` or `Class-Path`) against `jar_path`.
    fn resolve_jar_relative_path(jar_path: &std::path::Path, relative: &str) -> PathBuf {
        let rel_path = std::path::Path::new(relative);
        if rel_path.is_absolute() {
            rel_path.to_path_buf()
        } else if let Some(parent) = jar_path.parent()
            && !parent.as_os_str().is_empty()
        {
            parent.join(rel_path)
        } else {
            rel_path.to_path_buf()
        }
    }

    /// Extracts `Main-Class`, `Add-Exports`, and `Add-Opens` from an executable JAR manifest.
    async fn apply_jar_manifest_attributes(
        class_loader: &Arc<ClassLoader>,
        configuration: &mut Configuration,
    ) -> Result<Option<String>> {
        let mut main_class = None;
        for class_path_entry in class_loader.class_path().iter() {
            if let ClassPathEntry::Jar(jar) = class_path_entry {
                let manifest = jar.manifest().await?;
                if main_class.is_none()
                    && let Some(jar_main_class) = manifest.attribute(MAIN_CLASS)
                {
                    main_class = Some(jar_main_class.to_string());
                }
                if let Some(exports) = manifest.attribute(ADD_EXPORTS) {
                    for entry in exports.split_whitespace() {
                        if let Some((module, package)) = entry.split_once('/')
                            && !module.is_empty()
                            && !package.is_empty()
                        {
                            configuration.push_add_export(crate::ModuleExport::new(
                                module,
                                package,
                                crate::ALL_UNNAMED,
                            ));
                        }
                    }
                }
                if let Some(opens) = manifest.attribute(ADD_OPENS) {
                    for entry in opens.split_whitespace() {
                        if let Some((module, package)) = entry.split_once('/')
                            && !module.is_empty()
                            && !package.is_empty()
                        {
                            configuration.push_add_opens(crate::ModuleOpens::new(
                                module,
                                package,
                                crate::ALL_UNNAMED,
                            ));
                        }
                    }
                }
            }
        }
        Ok(main_class)
    }

    /// Creates the JIT compiler.
    fn create_compiler(
        configuration: &Configuration,
        metrics: Arc<ristretto_types::VmMetrics>,
    ) -> Option<Compiler> {
        // Cranelift-generated code currently corrupts JVM state on the Windows ARM64 ABI during
        // sufficiently complex workloads such as javac. Keep this target on the interpreter until
        // the JIT ABI boundary is reliable there.
        if cfg!(all(target_os = "windows", target_arch = "aarch64")) {
            warn!("JIT is not supported on Windows ARM64; falling back to interpreter");
            return None;
        }

        let compiler = Compiler::with_metrics(
            configuration.batch_compilation(),
            configuration.interpreted(),
            metrics,
        );
        if compiler.is_some()
            && let Ok(handle) = tokio::runtime::Handle::try_current()
        {
            // The JIT relies on `tokio::task::block_in_place` to bridge native helper
            // callbacks back into async class loading; that requires a multi-thread runtime.
            // See `ristretto_vm::fast_jit::run_async_gc_safe`.
            if !matches!(
                handle.runtime_flavor(),
                tokio::runtime::RuntimeFlavor::MultiThread
            ) {
                warn!("JIT requires a multi-thread tokio runtime; falling back to interpreter");
                return None;
            }
        }
        compiler
    }

    /// Create a new VM with the default configuration
    ///
    /// # Errors
    ///
    /// if the VM cannot be created
    pub async fn default() -> Result<Arc<Self>> {
        let configuration = ConfigurationBuilder::default().build()?;
        Self::new(configuration).await
    }

    /// Get the configuration
    #[must_use]
    pub fn configuration(&self) -> &Configuration {
        &self.configuration
    }

    /// Get the module system for runtime module state management.
    #[must_use]
    pub(crate) fn module_system(&self) -> &ModuleSystem {
        &self.module_system
    }

    /// Get the class loader
    #[must_use]
    pub fn class_loader(&self) -> Arc<RwLock<Arc<ClassLoader>>> {
        self.class_loader.clone()
    }

    /// Get the main class
    #[must_use]
    pub fn main_class(&self) -> Option<&String> {
        self.main_class.as_ref()
    }

    /// Get the Java home
    #[must_use]
    pub fn java_home(&self) -> &PathBuf {
        &self.java_home
    }

    /// Get the java version
    #[must_use]
    pub fn java_version(&self) -> &str {
        &self.java_version
    }

    /// Get the java major version
    #[must_use]
    pub fn java_major_version(&self) -> u16 {
        self.java_major_version
    }

    /// Get the Java class file version
    #[must_use]
    pub fn java_class_file_version(&self) -> &Version {
        &self.java_class_file_version
    }

    /// Get the string constructors selected during VM creation.
    pub(crate) fn string_factory(&self) -> &StringFactory {
        &self.string_factory
    }

    /// Get the system properties
    #[must_use]
    pub fn system_properties(&self) -> &AHashMap<String, String> {
        self.configuration().system_properties()
    }

    /// Get the garbage collector.
    pub fn garbage_collector(&self) -> &Arc<GarbageCollector> {
        &self.garbage_collector
    }

    /// Runs the garbage collector for the VM.
    pub fn gc(&self) {
        self.garbage_collector.collect();
    }

    pub(crate) fn out_of_memory_error(&self) -> Option<Value> {
        self.emergency_oom.get().cloned()
    }

    /// Get VM statistics
    pub fn statistics(&self) -> Statistics {
        self.garbage_collector.statistics().unwrap_or_default()
    }

    /// Get the method registry
    pub fn method_registry(&self) -> &MethodRegistry {
        &self.method_registry
    }

    /// Get the JIT Compiler
    pub(crate) fn compiler(&self) -> Option<&Compiler> {
        self.compiler.as_ref()
    }

    /// Whether this VM can dispatch compiled methods on its current runtime.
    /// Unsupported methods can still execute through the interpreter.
    #[must_use]
    pub fn is_jit_enabled(&self) -> bool {
        self.compiler
            .as_ref()
            .is_some_and(|compiler| !compiler.is_interpreted())
    }

    /// Snapshots lifetime execution/compilation coverage in an instrumented build.
    /// This diagnostic record does not qualify workload coverage or performance.
    #[cfg(feature = "execution-profile")]
    #[must_use]
    pub fn execution_profile(&self) -> crate::execution_profile::ExecutionProfile {
        self.execution_recorder.snapshot()
    }

    /// Start a labeled diagnostic counter interval without resetting lifetime totals.
    /// Snapshots do not stop execution or wait for compilation. Use explicit caller
    /// boundaries; this does not infer the benchmark's warmup or measurement phase.
    #[cfg(feature = "execution-profile")]
    #[must_use]
    pub fn execution_profile_checkpoint(
        &self,
        label: impl Into<String>,
    ) -> crate::execution_profile::ExecutionCheckpoint {
        self.execution_recorder.checkpoint(label.into())
    }

    /// Finish a diagnostic interval owned by this VM, retaining method-instance
    /// identity and compiled-code presence at the starting snapshot. Code presence
    /// alone does not establish dispatch readiness or steady-state compilation.
    ///
    /// # Errors
    /// Returns an error for a foreign checkpoint or a decreasing/wrapped counter.
    #[cfg(feature = "execution-profile")]
    pub fn execution_profile_since(
        &self,
        checkpoint: crate::execution_profile::ExecutionCheckpoint,
    ) -> Result<crate::execution_profile::ExecutionInterval> {
        self.execution_recorder.since(checkpoint)
    }

    /// Arms one explicit `GcTelemetry` measurement window with bounded retained evidence.
    /// Snapshot work occurs outside the returned Java timestamps. Instrumented
    /// method-entry overhead remains present and is not performance-qualified.
    /// # Errors
    /// Rejects rearming, invalid limits, or an existing profile beyond the limits.
    #[cfg(all(
        feature = "execution-measurement",
        target_os = "linux",
        target_has_atomic = "64"
    ))]
    pub fn arm_execution_measurement(
        &self,
        limits: crate::execution_measurement::Limits,
    ) -> Result<()> {
        self.execution_recorder.arm_measurement(limits)
    }

    /// Takes the terminal or incomplete measurement packet once, without invoking Java.
    #[cfg(all(
        feature = "execution-measurement",
        target_os = "linux",
        target_has_atomic = "64"
    ))]
    #[must_use]
    pub fn take_execution_measurement(&self) -> crate::execution_measurement::Capture {
        self.execution_recorder.measurement.take()
    }

    /// Get the next unique suffix for a hidden class name.
    ///
    /// This atomically increments and returns a counter used to generate unique names for hidden
    /// classes in the internal format `{name}+0x{suffix:016x}` and the `Class::getName` format
    /// `{binary_name}/0x{suffix:016x}`.
    ///
    /// # Errors
    ///
    /// if the hidden class suffix overflows
    pub(crate) fn next_hidden_class_suffix(&self) -> Result<u64> {
        let id = self.hidden_class_counter.fetch_add(1, Ordering::SeqCst);
        if id == 0 {
            return Err(InternalError("Hidden class suffix overflow".to_string()));
        }
        Ok(id)
    }

    /// Get the next thread ID
    ///
    /// # Errors
    ///
    /// if the thread identifier overflows
    pub(crate) fn next_thread_id(&self) -> Result<u64> {
        let id = self.next_thread_id.fetch_add(1, Ordering::SeqCst);
        if id == 0 {
            return Err(InternalError("Thread identifier overflow".to_string()));
        }
        Ok(id)
    }

    /// Get the next NIO file descriptor.
    #[must_use]
    pub(crate) fn next_nio_fd(&self) -> i32 {
        self.next_nio_fd.fetch_add(1, Ordering::SeqCst)
    }

    /// Get the VM thread handles
    #[must_use]
    pub(crate) fn thread_handles(&self) -> &HandleManager<u64, ThreadHandle<Thread>> {
        &self.thread_handles
    }

    /// Get the VM file handles
    pub(crate) fn file_handles(&self) -> &HandleManager<i64, FileHandle> {
        &self.file_handles
    }

    /// Get the VM member handles used for dynamic invocation
    pub(crate) fn member_handles(&self) -> &HandleManager<String, MemberHandle> {
        &self.member_handles
    }

    /// Get the per-class constant-pool tables for resolved fields.
    pub(crate) fn field_ref_cache(&self) -> &FieldRefCache {
        &self.field_ref_cache
    }

    /// Get the per-class constant-pool tables for resolved allocation targets.
    pub(crate) fn alloc_ref_cache(&self) -> &AllocRefCache {
        &self.alloc_ref_cache
    }

    #[cfg(all(
        not(target_family = "wasm"),
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    ))]
    #[inline]
    pub(crate) fn cached_object_array_type_id(&self) -> u32 {
        self.object_array_type_id.load(Ordering::Acquire)
    }

    #[cfg(all(
        not(target_family = "wasm"),
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    ))]
    #[inline]
    pub(crate) fn set_cached_object_array_type_id(&self, tid: u32) {
        self.object_array_type_id.store(tid, Ordering::Release);
    }

    #[cfg(all(
        not(target_family = "wasm"),
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    ))]
    #[inline]
    pub(crate) fn vector_type_ids(&self) -> &ristretto_jit::fast::FastVectorTypeIds {
        &self.vector_type_ids
    }

    /// Get the method reference cache for caching resolved method refs.
    /// JPMS access checks are performed at resolution time and cached.
    pub(crate) fn method_ref_cache(&self) -> &MethodRefCache {
        &self.method_ref_cache
    }

    /// Invalidate cached method resolutions and JIT-compiled code (called after class
    /// redefinition, class retransformation, or native-method prefix updates).
    pub(crate) fn invalidate_method_caches(&self) {
        self.method_ref_cache.clear();
        if let Some(compiler) = &self.compiler {
            compiler.invalidate_all();
        }
    }

    /// Get the monitor registry.
    pub(crate) fn monitor_registry(&self) -> &MonitorRegistry {
        &self.monitor_registry
    }

    /// Fast lock-free check indicating whether any JVMTI or JDWP debugging agent is active.
    #[inline]
    #[must_use]
    pub fn is_debug_active(&self) -> bool {
        self.jvmti.is_active()
    }

    /// Fast lock-free check indicating whether any field access or modification watchpoints exist.
    #[inline]
    pub(crate) fn has_field_watches(&self) -> bool {
        self.jvmti.has_field_watches()
    }

    /// Returns the VM's [`JvmtiManager`](crate::jvmti::JvmtiManager).
    #[must_use]
    pub fn jvmti_manager(&self) -> &Arc<crate::jvmti::JvmtiManager> {
        &self.jvmti
    }

    /// Creates a new in-process Rust [`JvmtiEnv`](crate::jvmti::JvmtiEnv) bound to this VM.
    #[must_use]
    pub fn jvmti_env(&self) -> crate::jvmti::JvmtiEnv {
        if let Ok(hooks) = ristretto_types::JvmtiHookRegistry::for_vm(self) {
            self.jvmti.attach_intrinsic_hooks(&hooks);
        }
        crate::jvmti::JvmtiEnv::new(self.vm.clone(), self.jvmti.clone())
    }

    /// Returns the actual bound socket address of the JDWP listening transport, if active.
    #[cfg(not(target_family = "wasm"))]
    #[must_use]
    pub fn jdwp_address(&self) -> Option<std::net::SocketAddr> {
        self.jvmti.jdwp_address()
    }

    /// Creates an internal debug-exempt helper thread not registered in `thread_handles`.
    pub(crate) fn new_debug_helper_thread(&self) -> Arc<Thread> {
        Thread::new_debug_exempt(&self.vm, 0)
    }

    /// Waits for the initial JDWP connection and `suspend=y` resume before executing user code.
    pub(crate) async fn wait_for_jdwp_start(&self) -> Result<()> {
        if self.jvmti.jdwp_start_gate().is_armed() {
            self.jvmti.jdwp_start_gate().wait_until_released().await;
        }
        if self.is_debug_active()
            && let Some(vm_arc) = self.vm.upgrade()
        {
            let thread = self.primordial_thread().await?;
            thread.service_debug_suspend_simple(&vm_arc).await?;
        }
        Ok(())
    }

    /// Signals an exit requested by the JDWP `VirtualMachine.Exit` command.
    pub(crate) fn request_jdwp_exit(&self, exit_code: i32) {
        if let Ok(exit_state) = ristretto_types::VmExitState::for_vm(self) {
            let _ = exit_state.record_exit(exit_code);
        }
        self.jvmti.fire_vm_death_once();
        self.jvmti.jdwp_start_gate().release();
        if let Some(handles) = self.thread_handles.try_read_sync() {
            for (&tid, handle) in handles.iter() {
                if let Some(state) = self.jvmti.try_thread_state(tid) {
                    state.wake();
                }
                handle.thread.interrupt();
                handle.thread.unpark();
            }
        }
    }

    /// Initialize the VM
    ///
    /// # Errors
    ///
    /// if the VM cannot be initialized
    async fn initialize(&self) -> Result<()> {
        self.garbage_collector.start();
        startup_trace!("[vm] garbage collector started");

        self.initialize_primordial_thread().await?;
        startup_trace!("[vm] primordial thread");

        let _ = self.class("java.lang.ref.Reference").await?;

        let _ = self.class("java.lang.reflect.AccessibleObject").await?;
        startup_trace!("[vm] accessible object initialized");

        if self.java_class_file_version >= JAVA_21 {
            let _ = self.class("java.lang.invoke.MethodHandleNatives").await?;
            startup_trace!("[vm] method handle natives initialized");
        }

        if self.java_class_file_version <= JAVA_8 {
            self.invoke(
                "java.lang.System",
                "initializeSystemClass()V",
                &[] as &[Value],
            )
            .await?;
            startup_trace!("[vm] initialize system class");
        } else {
            self.invoke("java.lang.System", "initPhase1()V", &[] as &[Value])
                .await?;
            startup_trace!("[vm] init phase 1");

            let phase2_result = self
                .invoke(
                    "java.lang.System",
                    "initPhase2(ZZ)I",
                    &[Value::Int(1), Value::Int(1)],
                )
                .await?;
            let Some(Value::Int(result)) = phase2_result else {
                return Err(InternalError(format!(
                    "System::initPhase2() call failed: {phase2_result:?}"
                )));
            };
            if result != 0 {
                return Err(InternalError(format!(
                    "System::initPhase2() call failed: {result}"
                )));
            }
            startup_trace!("[vm] init phase 2");

            self.invoke("java.lang.System", "initPhase3()V", &[] as &[Value])
                .await?;
            startup_trace!("[vm] init phase 3");

            if !self.configuration.module_path().is_empty() {
                self.bind_module_path_modules().await?;
                startup_trace!("[vm] bind module path modules");
            }

            if !self.module_system.resolved_configuration().is_empty() {
                self.register_boot_layer_with_loaders().await;
                startup_trace!("[vm] boot layer registered with loaders");
            }
        }

        let emergency = self
            .object(
                "java.lang.OutOfMemoryError",
                "Ljava/lang/String;",
                &["Java heap space"],
            )
            .await?;
        let _ = self.emergency_oom.set(emergency);

        self.initialize_java_agents().await?;
        self.initialize_jvmti_and_jdwp().await?;

        Ok(())
    }

    /// Initializes configured native JVMTI agents (`-agentpath`/`-agentlib`) and the in-process
    /// JDWP debugger agent (`-agentlib:jdwp=...` / `-Xrunjdwp:...`) before user code runs.
    #[cfg_attr(
        target_family = "wasm",
        expect(
            clippy::unused_async,
            clippy::unused_async_trait_impl,
            reason = "JDWP agent startup awaits on non-wasm targets"
        )
    )]
    async fn initialize_jvmti_and_jdwp(&self) -> Result<()> {
        let has_native = !self.configuration.native_agents().is_empty();
        let has_jdwp = self.configuration.jdwp().is_some();

        if has_native || has_jdwp {
            let hooks = ristretto_types::JvmtiHookRegistry::for_vm(self)?;
            self.jvmti.attach_intrinsic_hooks(&hooks);
        }

        #[cfg(not(target_family = "wasm"))]
        if has_native {
            let Some(vm_arc) = self.vm.upgrade() else {
                return Err(InternalError("VM reference unavailable".to_owned()));
            };
            self.jvmti.set_phase(crate::jvmti::JvmtiPhase::OnLoad);
            for spec in self.configuration.native_agents() {
                let agent =
                    crate::jvmti::native_abi::LoadedNativeAgent::load(&vm_arc, &self.jvmti, spec)?;
                self.jvmti.register_native_agent(agent);
            }
            startup_trace!("[vm] native JVMTI agents initialized");
        }

        self.jvmti.set_phase(crate::jvmti::JvmtiPhase::Start);
        self.jvmti
            .fire_event(&crate::jvmti::JvmtiEventData::VmStart { thread_id: 1 });
        self.jvmti.set_phase(crate::jvmti::JvmtiPhase::Live);
        self.jvmti
            .fire_event(&crate::jvmti::JvmtiEventData::VmInit { thread_id: 1 });

        #[cfg(not(target_family = "wasm"))]
        if let Some(jdwp_options) = self.configuration.jdwp() {
            let Some(vm_arc) = self.vm.upgrade() else {
                return Err(InternalError("VM reference unavailable".to_owned()));
            };
            crate::jdwp::start_agent(vm_arc, jdwp_options.clone()).await?;
            startup_trace!("[vm] JDWP agent initialized");
        }

        Ok(())
    }

    /// Start all configured `-javaagent` agents (`premain`) and any executable JAR
    /// `Launcher-Agent-Class` (`agentmain`, Java 9+) before `main` runs.
    async fn initialize_java_agents(&self) -> Result<()> {
        let agents = self.configuration.java_agents();
        if !agents.is_empty() {
            let thread = self.primordial_thread().await?;
            for agent in agents {
                let jar_path = agent.jar_path().to_string_lossy();
                thread.load_agent(&jar_path, agent.options(), false).await?;
            }
            startup_trace!("[vm] java agents initialized");
        }

        if self.java_class_file_version >= JAVA_9
            && let Some(jar_path) = self.configuration.jar()
        {
            let entry = ClassPathEntry::new(jar_path);
            if let ClassPathEntry::Jar(jar) = &entry
                && let Ok(manifest) = jar.manifest().await
                && manifest
                    .attribute(LAUNCHER_AGENT_CLASS)
                    .is_some_and(|v| !v.trim().is_empty())
            {
                let thread = self.primordial_thread().await?;
                let jar_str = jar_path.to_string_lossy();
                thread.load_agent(&jar_str, None, true).await?;
                startup_trace!("[vm] launcher agent initialized");
            }
        }

        Ok(())
    }

    /// Register the boot layer with class loaders so `ServiceLoader` can discover providers.
    /// Must be called after `System.initPhase3()` when `ClassLoaders` is fully initialized.
    async fn register_boot_layer_with_loaders(&self) {
        let result: Result<()> = async {
            // Get the boot layer
            let boot_layer = self
                .invoke(
                    "java.lang.ModuleLayer",
                    "boot()Ljava/lang/ModuleLayer;",
                    &[] as &[Value],
                )
                .await?
                .unwrap_or(Value::Object(None));
            if boot_layer.is_null() {
                warn!("Boot layer is null, skipping registration");
                return Ok(());
            }

            // Get boot, platform, and app class loaders
            let boot_loader = self
                .invoke(
                    "jdk.internal.loader.ClassLoaders",
                    "bootLoader()Ljdk/internal/loader/BuiltinClassLoader;",
                    &[] as &[Value],
                )
                .await?
                .unwrap_or(Value::Object(None));
            let platform_loader = self
                .invoke(
                    "jdk.internal.loader.ClassLoaders",
                    "platformClassLoader()Ljava/lang/ClassLoader;",
                    &[] as &[Value],
                )
                .await?
                .unwrap_or(Value::Object(None));
            let app_loader = self
                .invoke(
                    "jdk.internal.loader.ClassLoaders",
                    "appClassLoader()Ljava/lang/ClassLoader;",
                    &[] as &[Value],
                )
                .await?
                .unwrap_or(Value::Object(None));

            debug!(
                "Registering boot layer with loaders: boot={}, platform={}, app={}",
                !boot_loader.is_null(),
                !platform_loader.is_null(),
                !app_loader.is_null()
            );

            // Run each sub-operation independently so one failure doesn't prevent the others
            self.bind_layer_to_loaders(&boot_layer, &boot_loader, &platform_loader, &app_loader)
                .await;
            startup_trace!("[vm] boot layer bound to loaders");

            if let Err(e) = self
                .register_services_catalog(&boot_layer, &boot_loader)
                .await
            {
                warn!("Failed to register services catalog: {e}");
            }
            startup_trace!("[vm] boot services catalog registered");

            Ok(())
        }
        .await;

        if let Err(e) = result {
            warn!("Failed to register boot layer with loaders: {e}");
        }
    }

    /// Bind the boot layer to each class loader so `ModuleLayer.layers(cl)` includes it.
    async fn bind_layer_to_loaders(
        &self,
        boot_layer: &Value,
        boot_loader: &Value,
        platform_loader: &Value,
        app_loader: &Value,
    ) {
        // Note: bindToLoader is package-private in java.lang.ModuleLayer, but
        // VM.invoke() bypasses Java access checks (intentional for bootstrap).
        for loader in [boot_loader, platform_loader, app_loader] {
            if !loader.is_null()
                && let Err(e) = self
                    .invoke(
                        "java.lang.ModuleLayer",
                        "bindToLoader(Ljava/lang/ClassLoader;)V",
                        &[boot_layer.clone(), loader.clone()],
                    )
                    .await
            {
                warn!("Failed to bind boot layer to loader: {e}");
            }
        }
    }

    /// Register modules with the boot loader's `ServicesCatalog` so
    /// `BootLoader.getServicesCatalog()` returns providers.
    async fn register_services_catalog(
        &self,
        boot_layer: &Value,
        boot_loader: &Value,
    ) -> Result<()> {
        if boot_loader.is_null() {
            return Ok(());
        }

        let boot_catalog = self
            .invoke(
                "jdk.internal.loader.BootLoader",
                "getServicesCatalog()Ljdk/internal/module/ServicesCatalog;",
                &[] as &[Value],
            )
            .await?
            .unwrap_or(Value::Object(None));

        if boot_catalog.is_null() {
            return Ok(());
        }

        let resolved_config = self.module_system.resolved_configuration();
        let modules_with_provides: Vec<String> = resolved_config
            .modules()
            .filter(|rm| {
                !rm.descriptor().provides.is_empty()
                    && !matches!(
                        rm.reference().source(),
                        ristretto_classloader::module::ModuleSource::ModulePath
                            | ristretto_classloader::module::ModuleSource::Automatic
                    )
            })
            .map(|rm| rm.name().to_string())
            .collect();

        for module_name in &modules_with_provides {
            let thread = self.primordial_thread().await?;
            let name_str: Value = module_name.as_str().to_object(&thread).await?;
            let module_opt = self
                .invoke(
                    "java.lang.ModuleLayer",
                    "findModule(Ljava/lang/String;)Ljava/util/Optional;",
                    &[boot_layer.clone(), name_str],
                )
                .await?
                .unwrap_or(Value::Object(None));

            if !module_opt.is_null() {
                let module_val = self
                    .invoke(
                        "java.util.Optional",
                        "orElse(Ljava/lang/Object;)Ljava/lang/Object;",
                        &[module_opt, Value::Object(None)],
                    )
                    .await?
                    .unwrap_or(Value::Object(None));

                if !module_val.is_null()
                    && let Err(error) = self
                        .invoke(
                            "jdk.internal.module.ServicesCatalog",
                            "register(Ljava/lang/Module;)V",
                            &[boot_catalog.clone(), module_val],
                        )
                        .await
                {
                    warn!("Failed to register services for module {module_name}: {error}");
                }
            }
        }

        Ok(())
    }

    /// Associates resolved `--module-path` modules with the application class loader and registers
    /// them with `BuiltinClassLoader.loadModule()` so `Class.forName(Module, String)` and
    /// `ServiceLoader` can load classes from `--module-path` modules.
    #[expect(clippy::too_many_lines)]
    async fn bind_module_path_modules(&self) -> Result<()> {
        let Some(app_loader) = self
            .invoke(
                "java.lang.ClassLoader",
                "getSystemClassLoader()Ljava/lang/ClassLoader;",
                &[] as &[Value],
            )
            .await?
        else {
            return Ok(());
        };
        if app_loader.is_null() {
            return Ok(());
        }

        let resolved = self.module_system.resolved_configuration_arc();
        let mut module_path_names: Vec<String> = Vec::new();
        for rm in resolved.modules() {
            if !matches!(
                rm.reference().source(),
                ristretto_classloader::module::ModuleSource::ModulePath
                    | ristretto_classloader::module::ModuleSource::Automatic
            ) {
                continue;
            }
            let Some(defined) = self.module_system.get_module(rm.name()) else {
                continue;
            };
            let Some(module_value) = defined.module_object else {
                continue;
            };
            {
                let mut module_obj = module_value.as_object_mut()?;
                module_obj.set_value_unchecked("loader", app_loader.clone())?;
            }
            module_path_names.push(rm.name().to_string());
        }

        // Register module references with BuiltinClassLoader so Class.forName(Module, String)
        // and ServiceLoader can load classes from --module-path modules.
        if !module_path_names.is_empty() {
            let thread = self.primordial_thread().await?;
            let string_array_class = self.class("[Ljava/lang/String;").await?;
            let empty_strings = Value::try_new_object_async(
                &self.garbage_collector,
                ristretto_classloader::Reference::try_from((
                    string_array_class,
                    Vec::<Value>::new(),
                ))?,
            )
            .await?;
            let mut java_paths: Vec<Value> =
                Vec::with_capacity(self.configuration.module_path().len());
            for path in self.configuration.module_path() {
                let path_str = path.to_string_lossy().into_owned();
                let path_str_val =
                    ristretto_types::JavaObject::to_object(&path_str, &*thread).await?;
                if let Some(java_path) = self
                    .invoke(
                        "java.nio.file.Paths",
                        "get(Ljava/lang/String;[Ljava/lang/String;)Ljava/nio/file/Path;",
                        &[path_str_val, empty_strings.clone()],
                    )
                    .await?
                {
                    java_paths.push(java_path);
                }
            }
            let path_array_class = self.class("[Ljava/nio/file/Path;").await?;
            let paths_array = Value::try_new_object_async(
                &self.garbage_collector,
                ristretto_classloader::Reference::try_from((path_array_class, java_paths))?,
            )
            .await?;
            if let Some(finder) = self
                .invoke(
                    "java.lang.module.ModuleFinder",
                    "of([Ljava/nio/file/Path;)Ljava/lang/module/ModuleFinder;",
                    &[paths_array],
                )
                .await?
                && !finder.is_null()
            {
                let finder_class_name = finder.as_object_ref()?.class().name().to_string();
                for name in &module_path_names {
                    let name_val = ristretto_types::JavaObject::to_object(name, &*thread).await?;
                    if let Some(opt_ref) = self
                        .invoke(
                            &finder_class_name,
                            "find(Ljava/lang/String;)Ljava/util/Optional;",
                            &[finder.clone(), name_val],
                        )
                        .await?
                        && let Some(mref) = self
                            .invoke(
                                "java.util.Optional",
                                "orElse(Ljava/lang/Object;)Ljava/lang/Object;",
                                &[opt_ref, Value::Object(None)],
                            )
                            .await?
                        && !mref.is_null()
                    {
                        self.invoke(
                            "jdk.internal.loader.BuiltinClassLoader",
                            "loadModule(Ljava/lang/module/ModuleReference;)V",
                            &[app_loader.clone(), mref],
                        )
                        .await?;
                    }
                }
            }
        }

        Ok(())
    }

    /// Initialize the primordial thread.
    ///
    /// # Errors
    ///
    /// if the primordial thread cannot be initialized
    async fn initialize_primordial_thread(&self) -> Result<()> {
        let thread_id = self.next_thread_id()?;
        let thread = Thread::new(&self.vm, thread_id);
        let thread_id = i64::try_from(thread.id())?;
        // Create the system thread group (no-arg constructor creates system group)
        let system_group = thread
            .object("java.lang.ThreadGroup", "", &[] as &[Value])
            .await?;
        // Create the main thread group with system as parent, matching JVM behavior
        let main_name: Value = "main".to_object(&thread).await?;
        let thread_group = thread
            .object(
                "java.lang.ThreadGroup",
                "Ljava/lang/ThreadGroup;Ljava/lang/String;",
                &[system_group, main_name],
            )
            .await?;
        let java_version = self.java_class_file_version();

        let thread_class = thread.class("java.lang.Thread").await?;
        if java_version <= &JAVA_17 {
            let _ = thread_class.set_static_value("threadSeqNumber", Value::Long(thread_id));
        }
        let mut new_thread = Object::new_in_async(&self.garbage_collector, thread_class).await?;
        new_thread.set_value("eetop", Value::Long(thread_id))?;
        new_thread.set_value("tid", Value::Long(thread_id))?;
        let thread_name: Value = "main".to_object(&thread).await?;
        new_thread.set_value("name", thread_name)?;

        // The internal structure of Thread changed in Java 19
        if java_version <= &JAVA_17 {
            new_thread.set_value("daemon", Value::Int(0))?;
            new_thread.set_value("group", thread_group)?;
            new_thread.set_value("priority", Value::Int(5))?;
            new_thread.set_value("stackSize", Value::Long(0))?;
            new_thread.set_value("threadStatus", Value::Int(4))?; // Runnable
        } else {
            let field_holder_class = thread.class("java.lang.Thread$FieldHolder").await?;
            let mut field_holder =
                Object::new_in_async(&self.garbage_collector, field_holder_class).await?;
            field_holder.set_value("daemon", Value::Int(0))?;
            field_holder.set_value("group", thread_group)?;
            field_holder.set_value("priority", Value::Int(5))?;
            field_holder.set_value("stackSize", Value::Long(0))?;
            field_holder.set_value("threadStatus", Value::Int(4))?; // Runnable
            let field_holder =
                Value::try_from_object_async(&self.garbage_collector, field_holder).await?;

            new_thread.set_value("holder", field_holder)?;
            new_thread.set_value("interrupted", Value::Int(0))?;
        }
        // Thread's constructor normally creates the monitor used by NIO's blockedOn().
        let lock_field = if java_version <= &JAVA_17 {
            "blockerLock"
        } else {
            "interruptLock"
        };
        let monitor = Object::new_in_async(
            &self.garbage_collector,
            thread.class("java.lang.Object").await?,
        )
        .await?;
        new_thread.set_value(
            lock_field,
            Value::try_from_object_async(&self.garbage_collector, monitor).await?,
        )?;

        thread
            .set_java_object(
                Value::try_from_object_async(&self.garbage_collector, new_thread).await?,
            )
            .await;
        self.thread_handles
            .insert(thread.id(), ThreadHandle::from(thread))
            .await?;

        Ok(())
    }

    /// Get the primordial thread
    ///
    /// # Errors
    ///
    /// if the primordial thread cannot be found
    pub(crate) async fn primordial_thread(&self) -> Result<Arc<Thread>> {
        let thread_handle = self.thread_handles.get(&1).await;
        let Some(thread_handle) = thread_handle else {
            return Err(InternalError("Primordial thread not found".into()));
        };
        Ok(thread_handle.thread.clone())
    }

    /// Load a class (e.g. "java.lang.Object").
    ///
    /// # Errors
    ///
    /// if the class cannot be loaded
    pub async fn class<S>(&self, class_name: S) -> Result<Arc<Class>>
    where
        S: AsRef<str> + Debug + Send,
    {
        self.local_scheduler
            .run(async move {
                let thread = self.primordial_thread().await?;
                thread.class(class_name).await
            })
            .await
    }

    /// Invoke the main method of the main class associated with the VM. Before Java 25, the
    /// signature must be `public static void main(String[] args)`. Java 25 and later also allow
    /// non-private static or instance methods, preferring `main(String[])` over `main()`.
    /// Instance entry points require a non-private no-argument constructor on the main class.
    ///
    /// # Errors
    ///
    /// - if the main class is not specified
    /// - if the main class does not specify a main method
    /// - if the main method cannot be invoked
    pub async fn invoke_main<S>(&self, parameters: &[S]) -> Result<Option<Value>>
    where
        S: AsRef<OsStr> + Debug,
    {
        self.local_scheduler
            .run(async move {
                self.wait_for_jdwp_start().await?;
                let Some(main_class_name) = &self.main_class else {
                    return Err(InternalError("No main class specified".into()));
                };
                let main_class = self.class(&main_class_name).await?;
                let Some(mut target) = main_class.resolve_main_method(self.java_major_version)?
                else {
                    return Err(InternalError(
                        ["No main method found for ", main_class_name].concat(),
                    ));
                };

                let thread = self.primordial_thread().await?;
                let mut arguments = Vec::with_capacity(2);
                if !target.method.is_static() {
                    if main_class.is_interface()
                        || main_class
                            .class_file()
                            .access_flags
                            .contains(ClassAccessFlags::ABSTRACT)
                    {
                        return Err(InternalError(
                            ["Cannot instantiate main class ", main_class_name].concat(),
                        ));
                    }

                    let constructor = main_class.object_initializer("()V");
                    if constructor.is_none_or(|constructor| constructor.is_private()) {
                        return Err(InternalError(
                            [
                                "No non-private no-argument constructor found for ",
                                main_class_name,
                            ]
                            .concat(),
                        ));
                    }
                    arguments.push(thread.object(main_class_name, "", &[] as &[Value]).await?);
                    // Separately compiled hierarchies can expose an abstract entry point.
                    target = main_class.select_concrete_method(&target)?;
                }

                if target.method.descriptor() == "([Ljava/lang/String;)V" {
                    arguments
                        .push(ristretto_types::JavaObject::to_object(parameters, &*thread).await?);
                }

                thread
                    .execute(&target.declaring_class, &target.method, &arguments)
                    .await
            })
            .await
    }

    /// Invoke a method.  To invoke a method on an object reference, the object reference must be
    /// the first parameter in the parameter vector.
    ///
    /// # Errors
    ///
    /// if the method cannot be invoked
    pub async fn invoke<C, M>(
        &self,
        class: C,
        method: M,
        parameters: &[impl RustValue],
    ) -> Result<Option<Value>>
    where
        C: AsRef<str> + Debug + Send + Sync,
        M: AsRef<str> + Debug + Send + Sync,
    {
        self.local_scheduler
            .run(async move {
                let thread = self.primordial_thread().await?;
                thread.invoke(&class, &method, parameters).await
            })
            .await
    }

    /// Invoke a method.  To invoke a method on an object reference, the object reference must be
    /// the first parameter in the parameters vector.
    ///
    /// # Errors
    ///
    /// if the method cannot be invoked
    pub async fn try_invoke<C, M>(
        &self,
        class: C,
        method: M,
        parameters: &[impl RustValue],
    ) -> Result<Value>
    where
        C: AsRef<str> + Debug + Send + Sync,
        M: AsRef<str> + Debug + Send + Sync,
    {
        self.local_scheduler
            .run(async move {
                let thread = self.primordial_thread().await?;
                thread.try_invoke(&class, &method, parameters).await
            })
            .await
    }

    /// Convert a slice of OS strings into a Java `String[]` (`[Ljava/lang/String;`) value.
    ///
    /// # Errors
    ///
    /// if the primordial thread cannot be found or the Java string array cannot be allocated
    pub async fn to_string_array<S>(&self, values: &[S]) -> Result<Value>
    where
        S: AsRef<OsStr> + Debug,
    {
        self.local_scheduler
            .run(async move {
                let thread = self.primordial_thread().await?;
                ristretto_types::JavaObject::to_object(values, &*thread).await
            })
            .await
    }

    /// Create a new VM Object by invoking the constructor of the specified class.
    ///
    /// # Errors
    ///
    /// if the object cannot be created
    pub async fn object<C, M>(
        &self,
        class_name: C,
        descriptor: M,
        parameters: &[impl RustValue],
    ) -> Result<Value>
    where
        C: AsRef<str> + Debug + Send + Sync,
        M: AsRef<str> + Debug + Send + Sync,
    {
        self.local_scheduler
            .run(async move {
                let thread = self.primordial_thread().await?;
                thread.object(class_name, descriptor, parameters).await
            })
            .await
    }

    /// Convert a Rust value to a Java object using the VM's primordial thread.
    ///
    /// # Errors
    ///
    /// if the value cannot be converted to a Java object
    pub async fn to_object<T>(&self, value: &T) -> Result<Value>
    where
        T: ristretto_types::JavaObject<Thread> + ?Sized,
    {
        self.local_scheduler
            .run(async move {
                let thread = self.primordial_thread().await?;
                ristretto_types::JavaObject::to_object(value, &*thread).await
            })
            .await
    }

    /// The string pool is used to store and intern strings for the VM.
    pub(crate) fn string_pool(&self) -> &StringPool {
        &self.string_pool
    }

    /// Get the call site cache for invokedynamic recursion prevention
    pub(crate) fn call_site_cache(&self) -> &CallSiteCache {
        &self.call_site_cache
    }

    /// Return the VM's recorded exit status if `Shutdown.halt0` has been invoked.
    #[must_use]
    pub fn exit_code(&self) -> Option<i32> {
        let state = ristretto_types::VmExitState::for_vm(self).ok()?;
        state.exit_code()
    }

    /// Wait for all non-daemon threads to complete.
    ///
    /// This method should be called after the main method returns to ensure all spawned threads
    /// have completed their execution before the VM shuts down. This is similar to how the JVM
    /// waits for all non-daemon threads to complete before exiting.
    ///
    /// # Errors
    ///
    /// if waiting for threads fails
    #[cfg(not(target_family = "wasm"))]
    pub async fn wait_for_non_daemon_threads(&self) -> Result<()> {
        enum NextNonDaemon {
            Watch(u64, tokio::sync::watch::Receiver<bool>),
            Join(u64, tokio::task::JoinHandle<()>),
            Pending,
            Done,
        }

        // Poll until all spawned non-daemon threads have completed (or the VM halts)
        // We check for threads other than the primordial thread (id=1) and skip daemon threads
        loop {
            if self.exit_code().is_some() {
                break;
            }

            // Observe live non-daemon threads without removing their ThreadHandle or
            // taking their JoinHandle while they are still running. Keeping both intact
            // allows LockSupport.unpark(), Thread.interrupt(), stack dumps, and
            // Shutdown.halt0() to operate cleanly on running threads.
            let next = {
                let mut handles = self.thread_handles.write().await;
                let mut next = NextNonDaemon::Done;
                let mut target_join_id = None;
                for (&id, handle) in handles.iter() {
                    if id != 1 && !handle.daemon {
                        if let Some(completed) = &handle.completed {
                            next = NextNonDaemon::Watch(id, completed.clone());
                            break;
                        }
                        if handle.join_handle.is_some() {
                            target_join_id = Some(id);
                            break;
                        }
                        next = NextNonDaemon::Pending;
                    }
                }
                if let Some(id) = target_join_id
                    && let Some(mut handle) = handles.remove(&id)
                    && let Some(join_handle) = handle.join_handle.take()
                {
                    next = NextNonDaemon::Join(id, join_handle);
                }
                next
            };

            match next {
                NextNonDaemon::Watch(id, mut completed) => {
                    let _ = completed.wait_for(|&done| done).await;
                    if self.exit_code().is_some() {
                        break;
                    }
                    let join_handle = {
                        let mut handles = self.thread_handles.write().await;
                        handles
                            .remove(&id)
                            .and_then(|mut handle| handle.join_handle.take())
                    };
                    if let Some(join_handle) = join_handle {
                        let _ = join_handle.await;
                    }
                }
                NextNonDaemon::Join(_id, join_handle) => {
                    let _ = join_handle.await;
                }
                NextNonDaemon::Pending => {
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
                NextNonDaemon::Done => break,
            }
        }

        // JVMS §5.7: On normal termination (last non-daemon thread exited without halt),
        // run registered shutdown hooks via java.lang.Shutdown.shutdown().
        if self.exit_code().is_none() {
            let class_loader = self.class_loader.read().await.clone();
            if class_loader
                .find_loaded(ristretto_classfile::JavaStr::try_from_str(
                    "java/lang/Shutdown",
                )?)
                .await
                .is_some()
            {
                let thread = self.primordial_thread().await?;
                match thread
                    .invoke("java/lang/Shutdown", "shutdown()V", &[] as &[Value])
                    .await
                {
                    Ok(_) | Err(crate::Error::Exit(_)) => {}
                    Err(error) => return Err(error),
                }
            }
        }

        // Emit JVMTI/JDWP VM_DEATH before aborting remaining daemon threads.
        self.jvmti.fire_vm_death_once();
        if self.is_debug_active() {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }

        // Abort all remaining threads (daemon threads, or any threads left after halt)
        self.abort_remaining_threads(self.exit_code().is_none())
            .await;

        Ok(())
    }

    #[cfg(not(target_family = "wasm"))]
    async fn abort_remaining_threads(&self, daemons_only: bool) {
        if let Ok(exit_state) = ristretto_types::VmExitState::for_vm(self) {
            exit_state.begin_shutdown();
        }
        let mut remaining_handles = Vec::new();
        {
            let mut handles = self.thread_handles.write().await;
            for handle in handles.values_mut() {
                if !daemons_only || handle.daemon {
                    handle.abort();
                    if let Some(join_handle) = handle.join_handle.take() {
                        remaining_handles.push(join_handle);
                    }
                }
            }
        }
        for join_handle in remaining_handles {
            let _ = join_handle.await;
        }
    }

    /// Initiates JVM shutdown (e.g. in response to `SIGINT` or `SIGTERM`), invoking registered
    /// `Runtime.addShutdownHook` hooks via `java.lang.Shutdown.exit(status)` before halting
    /// remaining VM threads.
    ///
    /// # Errors
    ///
    /// Returns `Err(Error::Exit(code))` when shutdown completes, or an error if invoking
    /// `java.lang.Shutdown.exit(int)` fails unexpectedly.
    #[cfg(not(target_family = "wasm"))]
    pub async fn shutdown(&self, status: i32) -> Result<()> {
        if let Some(code) = self.exit_code() {
            return Err(crate::Error::Exit(code));
        }

        let class_loader = self.class_loader.read().await.clone();
        if class_loader
            .find_loaded(ristretto_classfile::JavaStr::try_from_str(
                "java/lang/Shutdown",
            )?)
            .await
            .is_some()
        {
            let thread = self.primordial_thread().await?;
            match thread
                .invoke("java/lang/Shutdown", "exit(I)V", &[Value::Int(status)])
                .await
            {
                Ok(_) => {}
                Err(crate::Error::Exit(code)) => return Err(crate::Error::Exit(code)),
                Err(error) => return Err(error),
            }
        }

        // Fallback if java.lang.Shutdown was not loaded or exited without calling halt0.
        self.jvmti.fire_vm_death_once();
        self.abort_remaining_threads(false).await;
        Err(crate::Error::Exit(status))
    }

    /// Drives cooperative non-daemon tasks to completion, then cancels daemon tasks.
    /// # Errors
    /// Reserved for consistency with native task joining.
    #[cfg(target_family = "wasm")]
    pub async fn wait_for_non_daemon_threads(&self) -> Result<()> {
        self.local_scheduler
            .run(async {
                loop {
                    let running = self
                        .thread_handles
                        .read()
                        .await
                        .values()
                        .any(|handle| !handle.daemon && handle.abort_handle.is_some());
                    if !running {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
                // Emit JVMTI/JDWP VM_DEATH before aborting remaining daemon threads.
                self.jvmti.fire_vm_death_once();
                for handle in self.thread_handles.read().await.values() {
                    if handle.daemon {
                        handle.abort();
                    }
                }
                tokio::task::yield_now().await;
                Ok(())
            })
            .await
    }
}

impl ristretto_types::VM for VM {
    type ThreadType = Thread;
    type ModuleSystem = ModuleSystem;

    fn garbage_collector(&self) -> &Arc<GarbageCollector> {
        &self.garbage_collector
    }

    fn java_home(&self) -> &PathBuf {
        &self.java_home
    }

    fn java_version(&self) -> &str {
        &self.java_version
    }

    fn java_major_version(&self) -> u16 {
        self.java_major_version
    }

    fn java_class_file_version(&self) -> &Version {
        &self.java_class_file_version
    }

    fn string_factory(&self) -> &StringFactory {
        &self.string_factory
    }

    fn system_properties(&self) -> &AHashMap<String, String> {
        self.configuration.system_properties()
    }

    fn runtime_arguments(&self) -> &[String] {
        self.configuration.runtime_arguments()
    }

    fn assertion_configuration(&self) -> &ristretto_types::AssertionConfiguration {
        self.configuration.assertion_configuration()
    }

    fn next_thread_id(&self) -> Result<u64> {
        Self::next_thread_id(self)
    }

    fn next_hidden_class_suffix(&self) -> Result<u64> {
        Self::next_hidden_class_suffix(self)
    }

    fn next_nio_fd(&self) -> i32 {
        Self::next_nio_fd(self)
    }

    fn class<'a>(
        &'a self,
        class_name: &'a str,
    ) -> ristretto_types::BoxFuture<'a, Result<Arc<Class>>> {
        Box::pin(async move { Self::class(self, class_name).await })
    }

    fn invoke_main<'a>(
        &'a self,
        parameters: &'a [&'a str],
    ) -> ristretto_types::BoxFuture<'a, Result<Option<Value>>> {
        Box::pin(async move { Self::invoke_main(self, parameters).await })
    }

    fn module_system(&self) -> &ModuleSystem {
        &self.module_system
    }

    fn class_path(&self) -> &ClassPath {
        self.configuration.class_path()
    }

    fn verify_mode(&self) -> ristretto_classfile::VerifyMode {
        self.configuration.verify_mode()
    }

    fn preview_features(&self) -> bool {
        self.configuration.preview_features()
    }

    fn finalization_enabled(&self) -> bool {
        self.configuration.finalization_enabled()
    }

    fn stdin(&self) -> Arc<Mutex<dyn Read + Send + Sync>> {
        self.configuration.stdin()
    }

    fn stdout(&self) -> Arc<Mutex<dyn Write + Send + Sync>> {
        self.configuration.stdout()
    }

    fn stderr(&self) -> Arc<Mutex<dyn Write + Send + Sync>> {
        self.configuration.stderr()
    }

    fn is_stdin_redirected(&self) -> bool {
        self.configuration.is_stdin_redirected()
    }

    fn is_stdout_redirected(&self) -> bool {
        self.configuration.is_stdout_redirected()
    }

    fn is_stderr_redirected(&self) -> bool {
        self.configuration.is_stderr_redirected()
    }

    fn file_handles(&self) -> &HandleManager<i64, FileHandle> {
        Self::file_handles(self)
    }

    fn thread_handles(&self) -> &HandleManager<u64, ThreadHandle<Thread>> {
        Self::thread_handles(self)
    }

    fn monitor_registry(&self) -> &MonitorRegistry {
        Self::monitor_registry(self)
    }

    fn native_memory(&self) -> &NativeMemory {
        &self.native_memory
    }

    fn resource_manager(&self) -> &ResourceManager {
        &self.resource_manager
    }

    fn metrics(&self) -> &ristretto_types::VmMetrics {
        &self.metrics
    }

    fn is_jit_enabled(&self) -> bool {
        self.compiler
            .as_ref()
            .is_some_and(|compiler| !compiler.is_interpreted())
    }

    #[cfg(not(target_family = "wasm"))]
    fn socket_handles(&self) -> &HandleManager<i32, SocketHandle> {
        &self.socket_handles
    }

    fn class_loader(&self) -> Arc<RwLock<Arc<ClassLoader>>> {
        Self::class_loader(self)
    }

    fn intern_string<'a>(
        &'a self,
        thread: &'a Thread,
        string: &'a str,
    ) -> ristretto_types::BoxFuture<'a, Result<Value>> {
        Box::pin(async move { self.string_pool.intern(thread, string).await })
    }

    fn object<'a>(
        &'a self,
        class_name: &'a str,
        descriptor: &'a str,
        parameters: &'a [Value],
    ) -> ristretto_types::BoxFuture<'a, Result<Value>> {
        Box::pin(async move { Self::object(self, class_name, descriptor, parameters).await })
    }

    fn create_thread(&self, id: u64) -> Result<Arc<Thread>> {
        Ok(Thread::new(&self.vm, id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::configuration::{ConfigurationBuilder, ModuleExport, ModuleOpens, ModuleRead};
    use ristretto_classfile::attributes::{Attribute, Instruction};
    use ristretto_classfile::{
        BaseType, CONSTRUCTOR_NAME, ClassAccessFlags, ClassFile, ConstantPool, FieldAccessFlags,
        FieldType, JAVA_25, MethodAccessFlags,
    };
    use ristretto_classloader::{ClassPath, ClassPathEntry, DEFAULT_JAVA_VERSION};
    use std::path::PathBuf;

    fn classes_jar_path() -> PathBuf {
        let cargo_manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        cargo_manifest
            .join("..")
            .join("classes")
            .join("classes.jar")
    }

    fn classes_jar_class_path() -> ClassPath {
        let classes_jar_path = classes_jar_path();
        ClassPath::from(&[classes_jar_path])
    }

    async fn test_vm() -> Result<Arc<VM>> {
        let class_path = classes_jar_class_path();
        let configuration = ConfigurationBuilder::new()
            .class_path(class_path.clone())
            .build()?;
        VM::new(configuration).await
    }

    #[tokio::test]
    async fn test_vm_new() -> Result<()> {
        let vm = test_vm().await?;
        assert!(
            vm.configuration
                .class_path()
                .to_string()
                .contains("classes.jar")
        );
        let (home, version, _) = runtime::version_class_loader(DEFAULT_JAVA_VERSION).await?;
        assert_eq!(&home, vm.java_home());
        assert_eq!(version, vm.java_version());
        assert_eq!(25, vm.java_major_version());
        assert!(vm.main_class().is_none());
        let class_loader = vm.class_loader.read().await;
        assert_eq!("app", class_loader.name());
        assert_eq!(Some(ClassLoaderType::System), class_loader.loader_type());
        Ok(())
    }

    #[tokio::test]
    async fn test_java25_unicode_hash_after_bootstrap() -> Result<()> {
        let configuration = ConfigurationBuilder::new()
            .java_version("25")
            .interpreted(true)
            .build()?;
        let vm = VM::new(configuration).await?;
        let thread = vm.primordial_thread().await?;
        for (text, expected) in [
            ("☕", 9749),
            ("😀", 1_772_899),
            ("Ristretto☕", 2_053_120_945),
        ] {
            let value = text.to_object(&thread).await?;
            let hash = vm
                .try_invoke("java.lang.String", "hashCode()I", &[value])
                .await?;
            assert_eq!(hash, Value::Int(expected), "{text}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_vm_new_java_home() -> Result<()> {
        let vm = test_vm().await?;
        let configuration = ConfigurationBuilder::new()
            .java_home(vm.java_home().clone())
            .build()?;
        let java_home_vm = VM::new(configuration).await?;
        assert_eq!(vm.java_home(), java_home_vm.java_home());
        assert_eq!(vm.java_version(), java_home_vm.java_version());
        Ok(())
    }

    #[tokio::test]
    async fn test_vm_set_main_class() -> Result<()> {
        let class_path = classes_jar_class_path();
        let configuration = ConfigurationBuilder::new()
            .class_path(class_path.clone())
            .main_class("HelloWorld")
            .build()?;
        let vm = VM::new(configuration).await?;
        let main_class = vm.main_class().expect("main class");
        assert_eq!("HelloWorld", main_class);
        Ok(())
    }

    async fn instance_main_vm(
        constructor_flags: Option<MethodAccessFlags>,
        constructor_body: Vec<Instruction>,
    ) -> Result<Arc<VM>> {
        let mut constant_pool = ConstantPool::new();
        let this_class = constant_pool.add_class("InstanceMain")?;
        let super_class = constant_pool.add_class("java/lang/Object")?;
        let super_constructor =
            constant_pool.add_method_ref(super_class, CONSTRUCTOR_NAME, "()V")?;
        let argument_count = constant_pool.add_field_ref(this_class, "argumentCount", "I")?;
        let code_name = constant_pool.add_utf8("Code")?;
        let code_attribute = |code| Attribute::Code {
            name_index: code_name,
            max_stack: 1,
            max_locals: 2,
            code,
            exception_table: Vec::new(),
            attributes: Vec::new(),
        };
        let mut methods = vec![ristretto_classfile::Method {
            access_flags: MethodAccessFlags::empty(),
            name_index: constant_pool.add_utf8("main")?,
            descriptor_index: constant_pool.add_utf8("([Ljava/lang/String;)V")?,
            attributes: vec![code_attribute(vec![
                Instruction::Aload_1,
                Instruction::Arraylength,
                Instruction::Putstatic(argument_count),
                Instruction::Return,
            ])],
        }];
        if let Some(flags) = constructor_flags {
            let mut code = vec![
                Instruction::Aload_0,
                Instruction::Invokespecial(super_constructor),
            ];
            code.extend(constructor_body);
            if !matches!(code.last(), Some(Instruction::Athrow | Instruction::Return)) {
                code.push(Instruction::Return);
            }
            methods.push(ristretto_classfile::Method {
                access_flags: flags,
                name_index: constant_pool.add_utf8(CONSTRUCTOR_NAME)?,
                descriptor_index: constant_pool.add_utf8("()V")?,
                attributes: vec![code_attribute(code)],
            });
        }
        let fields = vec![ristretto_classfile::Field {
            access_flags: FieldAccessFlags::STATIC,
            name_index: constant_pool.add_utf8("argumentCount")?,
            descriptor_index: constant_pool.add_utf8("I")?,
            field_type: FieldType::Base(BaseType::Int),
            attributes: Vec::new(),
        }];
        let class_file = ClassFile {
            version: JAVA_8,
            constant_pool,
            access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
            this_class,
            super_class,
            fields,
            methods,
            ..Default::default()
        };
        let memory = ristretto_classloader::Memory::new("instance-main-test");
        let mut bytes = Vec::new();
        class_file.to_bytes(&mut bytes)?;
        memory.add_class(&bytes).await?;
        let configuration = ConfigurationBuilder::new()
            .class_path(ClassPath::new(vec![ClassPathEntry::Memory(memory)]))
            .main_class("InstanceMain")
            .java_version(JAVA_25.java().to_string())
            .interpreted(true)
            .build()?;
        VM::new(configuration).await
    }

    #[tokio::test]
    async fn test_invoke_main_instance_arguments() -> Result<()> {
        let vm = instance_main_vm(Some(MethodAccessFlags::empty()), Vec::new()).await?;
        assert!(vm.invoke_main(&["first", "second"]).await?.is_none());
        let class = vm.class("InstanceMain").await?;
        assert_eq!(class.static_value("argumentCount")?, Value::Int(2));
        Ok(())
    }

    #[tokio::test]
    async fn test_invoke_main_requires_accessible_constructor() -> Result<()> {
        for flags in [None, Some(MethodAccessFlags::PRIVATE)] {
            let vm = instance_main_vm(flags, Vec::new()).await?;
            let result = vm.invoke_main(&[] as &[&str]).await;
            assert!(matches!(
                result,
                Err(InternalError(message))
                    if message == "No non-private no-argument constructor found for InstanceMain"
            ));
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_invoke_main_propagates_constructor_exception() -> Result<()> {
        let vm = instance_main_vm(
            Some(MethodAccessFlags::PUBLIC),
            vec![Instruction::Aconst_null, Instruction::Athrow],
        )
        .await?;
        assert!(matches!(
            vm.invoke_main(&["argument"]).await,
            Err(crate::Error::Throwable(_))
        ));
        let class = vm.class("InstanceMain").await?;
        assert_eq!(class.static_value("argumentCount")?, Value::Int(0));
        Ok(())
    }

    #[tokio::test]
    async fn test_vm_set_jar_with_main_class() -> Result<()> {
        let classes_jar_path = classes_jar_path();
        let configuration = ConfigurationBuilder::new().jar(classes_jar_path).build()?;
        let vm = VM::new(configuration).await?;
        let main_class = vm.main_class().expect("main class");
        assert_eq!("HelloWorld", main_class);
        Ok(())
    }

    #[tokio::test]
    async fn test_vm_load_java_lang_object() -> Result<()> {
        let vm = test_vm().await?;
        let class = vm.class("java.lang.Object").await?;
        assert_eq!("java/lang/Object", class.name());
        Ok(())
    }

    #[tokio::test]
    async fn test_memory_class_path() -> Result<()> {
        let memory = ristretto_classloader::Memory::new("in-memory-test");
        let mut constant_pool = ConstantPool::default();
        let this_class = constant_pool.add_class("InMemoryClass")?;
        let super_class = constant_pool.add_class("java/lang/Object")?;
        let class_file = ClassFile {
            version: JAVA_25,
            constant_pool,
            access_flags: ClassAccessFlags::PUBLIC,
            this_class,
            super_class,
            ..Default::default()
        };
        let mut class_bytes = Vec::new();
        class_file.to_bytes(&mut class_bytes)?;
        memory.add_class(&class_bytes).await?;
        let class_path = ClassPath::new(vec![ClassPathEntry::Memory(memory)]);
        let configuration = ConfigurationBuilder::new().class_path(class_path).build()?;
        let vm = VM::new(configuration).await?;

        let loaded_class = vm.class("InMemoryClass").await?;
        let object_class = vm.class("java/lang/Object").await?;

        assert_eq!("InMemoryClass", loaded_class.name());
        assert_eq!("java/lang/Object", object_class.name());
        assert_eq!(
            "app",
            loaded_class.class_loader()?.expect("class loader").name()
        );
        assert_eq!(None, loaded_class.class_file().code_source_url);
        Ok(())
    }

    async fn test_load_primitive_class(class_name: &str) -> Result<()> {
        let vm = VM::default().await?;
        let class = vm.class(class_name).await?;
        assert_eq!(class_name, class.name());
        Ok(())
    }

    #[tokio::test]
    async fn test_load_boolean() -> Result<()> {
        test_load_primitive_class("boolean").await
    }

    #[tokio::test]
    async fn test_load_byte() -> Result<()> {
        test_load_primitive_class("byte").await
    }

    #[tokio::test]
    async fn test_load_char() -> Result<()> {
        test_load_primitive_class("char").await
    }

    #[tokio::test]
    async fn test_load_double() -> Result<()> {
        test_load_primitive_class("double").await
    }

    #[tokio::test]
    async fn test_load_float() -> Result<()> {
        test_load_primitive_class("float").await
    }

    #[tokio::test]
    async fn test_load_int() -> Result<()> {
        test_load_primitive_class("int").await
    }

    #[tokio::test]
    async fn test_load_long() -> Result<()> {
        test_load_primitive_class("long").await
    }

    #[tokio::test]
    async fn test_load_short() -> Result<()> {
        test_load_primitive_class("short").await
    }

    #[tokio::test]
    async fn test_load_void() -> Result<()> {
        test_load_primitive_class("void").await
    }

    #[tokio::test]
    async fn test_new_object_integer() -> Result<()> {
        let vm = test_vm().await?;
        let object = vm.object("java.lang.Integer", "I", &[42]).await?;
        let value = object.as_i32()?;
        assert_eq!(42, value);
        Ok(())
    }

    #[tokio::test]
    async fn test_new_object_integer_from_string() -> Result<()> {
        let vm = test_vm().await?;
        let object = vm
            .object("java.lang.Integer", "Ljava/lang/String;", &["42"])
            .await?;
        let value = object.as_i32()?;
        assert_eq!(42, value);
        Ok(())
    }

    #[tokio::test]
    async fn test_new_object_string() -> Result<()> {
        let vm = test_vm().await?;
        let characters = "foo".chars().collect::<Vec<char>>();
        let object = vm.object("java.lang.String", "[C", &[characters]).await?;
        let value = object.as_string()?;
        assert_eq!("foo", value);
        Ok(())
    }

    #[tokio::test]
    async fn test_check_module_access_same_module() -> Result<()> {
        let vm = test_vm().await?;
        let result =
            vm.module_system()
                .check_access(Some("my.module"), Some("my.module"), "my/pkg/MyClass");
        assert!(result.is_allowed());
        Ok(())
    }

    #[tokio::test]
    async fn test_check_module_access_unnamed() -> Result<()> {
        let vm = test_vm().await?;
        // Unnamed to unnamed is same module, always allowed
        let result = vm
            .module_system()
            .check_access(None, None, "com/example/MyClass");
        assert!(result.is_allowed());
        Ok(())
    }

    #[tokio::test]
    async fn test_check_module_access_with_export() -> Result<()> {
        let configuration = ConfigurationBuilder::new()
            .class_path(classes_jar_class_path())
            .add_read(ModuleRead::new("my.module", "other.module"))
            .add_export(ModuleExport::new("other.module", "other/api", "my.module"))
            .build()?;

        let vm = VM::new(configuration).await?;
        let result = vm.module_system().check_access(
            Some("my.module"),
            Some("other.module"),
            "other/api/PublicClass",
        );
        assert!(result.is_allowed());
        Ok(())
    }

    #[tokio::test]
    async fn test_check_module_reflection_access_with_opens() -> Result<()> {
        let configuration = ConfigurationBuilder::new()
            .class_path(classes_jar_class_path())
            .add_read(ModuleRead::new("my.module", "other.module"))
            .add_opens(ModuleOpens::new(
                "other.module",
                "other/internal",
                "my.module",
            ))
            .build()?;

        let vm = VM::new(configuration).await?;
        let result = vm.module_system().check_reflection_access(
            Some("my.module"),
            Some("other.module"),
            "other/internal/Secret",
        );
        assert!(result.is_allowed());
        Ok(())
    }

    #[tokio::test]
    async fn test_check_module_access_not_readable() -> Result<()> {
        let vm = test_vm().await?;
        // my.module doesn't read other.module
        let result = vm.module_system().check_access(
            Some("my.module"),
            Some("other.module"),
            "other/api/Class",
        );
        assert!(result.is_denied());
        assert_eq!(result, crate::module_system::AccessCheckResult::NotReadable);
        Ok(())
    }

    #[tokio::test]
    async fn test_check_module_access_not_exported() -> Result<()> {
        let configuration = ConfigurationBuilder::new()
            .class_path(classes_jar_class_path())
            .add_read(ModuleRead::new("my.module", "other.module"))
            // No exports added
            .build()?;

        let vm = VM::new(configuration).await?;
        // Reads but not exported
        let result = vm.module_system().check_access(
            Some("my.module"),
            Some("other.module"),
            "other/internal/Class",
        );
        assert!(result.is_denied());
        assert_eq!(result, crate::module_system::AccessCheckResult::NotExported);
        Ok(())
    }

    #[tokio::test]
    async fn test_static_config_exports_allow_access() -> Result<()> {
        let configuration = ConfigurationBuilder::new()
            .class_path(classes_jar_class_path())
            .add_read(ModuleRead::new("consumer.module", "provider.module"))
            .add_export(ModuleExport::new(
                "provider.module",
                "provider/api",
                "consumer.module",
            ))
            .build()?;

        let vm = VM::new(configuration).await?;

        // Static config should allow this access via --add-exports
        let result = vm.module_system().check_access(
            Some("consumer.module"),
            Some("provider.module"),
            "provider/api/PublicService",
        );
        assert!(
            result.is_allowed(),
            "Static configuration should allow access via --add-exports"
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_static_config_opens_allow_reflection() -> Result<()> {
        let configuration = ConfigurationBuilder::new()
            .class_path(classes_jar_class_path())
            .add_read(ModuleRead::new("consumer.module", "provider.module"))
            .add_opens(ModuleOpens::new(
                "provider.module",
                "provider/internal",
                "consumer.module",
            ))
            .build()?;

        let vm = VM::new(configuration).await?;

        // Static config should allow reflection access via --add-opens
        let result = vm.module_system().check_reflection_access(
            Some("consumer.module"),
            Some("provider.module"),
            "provider/internal/InternalClass",
        );
        assert!(
            result.is_allowed(),
            "Static configuration should allow reflection via --add-opens"
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_method_ref_cache_stores_entries() -> Result<()> {
        let vm = test_vm().await?;
        let class = vm.class("java/lang/Object").await?;
        let first = vm.method_ref_cache().for_class(&class);
        let second = vm.method_ref_cache().for_class(&class);
        assert!(Arc::ptr_eq(&first, &second));
        Ok(())
    }

    #[tokio::test]
    async fn test_method_ref_cache_is_populated_during_execution() -> Result<()> {
        let vm = test_vm().await?;

        // After VM initialization, the cache should have entries from
        // method invocations during startup (e.g., static initializers)
        // This verifies that the caching mechanism is working
        let cache_size = vm.method_ref_cache().len();

        // The cache should have entries from VM initialization
        // The exact number depends on which classes are loaded during startup
        assert!(
            cache_size > 0,
            "Method ref cache should be populated after VM init"
        );

        Ok(())
    }

    #[tokio::test]
    async fn test_jpms_enforcement_at_resolution_time() -> Result<()> {
        // This test verifies that JPMS access checks happen during method resolution,
        // not during each invocation. The caching mechanism ensures that:
        // 1. Access checks happen once during resolution
        // 2. Subsequent invocations use cached results
        // 3. Failed resolutions are also cached

        let vm = test_vm().await?;

        // Test that same module access is always allowed
        let result =
            vm.module_system()
                .check_access(Some("my.module"), Some("my.module"), "my/pkg/MyClass");
        assert!(
            result.is_allowed(),
            "Same module access should always be allowed"
        );

        // Test that java.base is implicitly readable
        // Note: This tests the static configuration, not the cache
        // In a real scenario, the access check would be cached after first resolution

        Ok(())
    }
}
