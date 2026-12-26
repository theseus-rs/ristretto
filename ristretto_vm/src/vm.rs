mod bootstrap;
mod lifecycle;
mod source;
#[cfg(test)]
mod tests;

use crate::Error::InternalError;
use crate::call_site_cache::CallSiteCache;
use crate::field_ref_cache::FieldRefCache;
use crate::flat_fast::AllocRefCache;
use crate::intrinsic_methods::MethodRegistry;
use crate::jit::Compiler;
use crate::method_ref_cache::MethodRefCache;
use crate::module_system::ModuleSystem;
use crate::monitor::MonitorRegistry;
use crate::reference_cache::ReferenceCache;
use crate::string_pool::StringPool;
use crate::thread::Thread;
use crate::{Configuration, ConfigurationBuilder, Result};
use ahash::{AHashMap, AHashSet};
use portable_atomic::AtomicU64;
use ristretto_classfile::Version;
use ristretto_classloader::{
    BorrowedReturn, Class, ClassHeapValue, ClassLoader, ClassPath, GcObject, PinnedGcObject, Value,
};
use ristretto_gc::{ClassUnloadingHook, GarbageCollector, ObjectHeader, Statistics};
#[cfg(not(target_family = "wasm"))]
use ristretto_types::handles::SocketHandle;
use ristretto_types::handles::{FileHandleManager, HandleManager, MemberHandle, ThreadHandle};
use ristretto_types::{
    DisplayBackend, NativeMemory, ResourceManager, SandboxPolicy, StringFactory,
};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, OnceLock, Weak};
use tokio::sync::{Mutex, RwLock};
use tracing::warn;

/// The offset to add to the major version to get the class file version.  Java 1.0 has a class
/// file major version of 45, so the class file major version is the Java version (1) + the
/// class file offset version (44) = the Java 1 class file version (45).
pub(crate) const CLASS_FILE_MAJOR_VERSION_OFFSET: u16 =
    ristretto_classfile::CLASS_FILE_MAJOR_VERSION_OFFSET;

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
    method_registry: Arc<MethodRegistry>,
    /// The JIT compiler (per-VM instance with its own cache and background compilation)
    compiler: Option<Arc<Compiler>>,
    #[cfg(feature = "execution-profile")]
    pub(crate) execution_recorder: Arc<crate::execution_profile::Recorder>,
    emergency_oom: OnceLock<Value>,
    /// Counter for generating unique hidden class name suffixes
    hidden_class_counter: AtomicU64,
    /// Per-VM native memory manager.
    native_memory: NativeMemory,
    /// Per-VM type-erased resource storage for intrinsic subsystems.
    resource_manager: ResourceManager,
    /// Optional headful or virtual display backend for AWT/Swing.
    display_backend: Option<Arc<dyn DisplayBackend>>,
    /// VM-level sandbox policy for Applets and JNLP applications.
    sandbox_policy: Arc<SandboxPolicy>,
    /// Per-VM telemetry and management metrics.
    metrics: Arc<ristretto_types::VmMetrics>,
    /// The next thread ID
    next_thread_id: AtomicU64,
    /// The next NIO file descriptor
    next_nio_fd: AtomicI32,
    /// The VM thread handles
    thread_handles: HandleManager<u64, ThreadHandle<Thread>>,
    /// The VM file handles
    file_handles: FileHandleManager,
    /// Socket handles for TCP/UDP sockets.
    #[cfg(not(target_family = "wasm"))]
    socket_handles: HandleManager<i32, SocketHandle>,
    /// The VM member handles used for dynamic invocation
    member_handles: HandleManager<String, MemberHandle>,
    /// The string pool for interned strings
    string_pool: Arc<StringPool>,
    /// Call site cache for caching resolved call sites.
    call_site_cache: CallSiteCache,
    pub(crate) resolved_constants: ReferenceCache<OnceLock<Result<ClassHeapValue, ClassHeapValue>>>,
    /// Method reference cache for caching resolved method references with access checks.
    method_ref_cache: MethodRefCache,
    /// Field reference cache for caching resolved field references.
    field_ref_cache: FieldRefCache,
    /// Allocation target cache for `new` and `anewarray` fast paths.
    alloc_ref_cache: AllocRefCache,
    /// Lazy Register-VM lowered bytecode cache shared by all threads in this VM.
    reg_vm_cache: Arc<crate::reg_vm::RegVmCache>,
    /// Cached Immix `type_id` for `[Ljava/lang/Object;` (0 until first resolved).
    object_array_type_id: std::sync::atomic::AtomicU32,
    /// Cached `java.lang.Class` mirrors for primitive array type IDs `1..=8`.
    primitive_array_mirrors: [OnceLock<PinnedGcObject>; 9],
    /// HotSpot-style `-XX:+OmitStackTraceInFastThrow` stackless exception singletons for hot
    /// built-in JIT exceptions (`0` = NPE, `1` = AIOOBE, `2` = `ArithmeticException`).
    fast_throw_exceptions: [OnceLock<(PinnedGcObject, usize)>; 3],
    /// Per-kind JIT fast-throw counters gating promotion to stackless fast-throw singletons.
    fast_throw_counts: [std::sync::atomic::AtomicU32; 3],
    /// Lazily populated 128-bit Vector API `type_id` and field-offset table for fast JIT SIMD.
    #[cfg(any(
        target_family = "wasm",
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    ))]
    vector_type_ids: Box<ristretto_jit::fast::FastVectorTypeIds>,
    /// Monotonic counter incremented after any `jdk/incubator/vector/` or
    /// `jdk/internal/vm/vector/` class is registered in its class loader.
    vector_type_ids_gen: std::sync::atomic::AtomicU64,
    /// Last `vector_type_ids_gen` fully published into `vector_type_ids`.
    vector_type_ids_synced_gen: std::sync::atomic::AtomicU64,
    /// Cached `VmExitState` handle avoiding per-slow-path `ResourceManager` `RwLock` lookups.
    exit_state: OnceLock<Arc<ristretto_types::VmExitState>>,
    /// Cached `ClassRegistry` handle avoiding per-lookup `ResourceManager` `RwLock` + `TypeId` hashing.
    class_registry: OnceLock<Arc<ristretto_types::ClassRegistry>>,
    /// The monitor registry for object monitors.
    monitor_registry: Arc<MonitorRegistry>,
    /// Per-VM JVMTI / JDWP debugging manager (zero overhead when inactive).
    jvmti: Arc<crate::jvmti::JvmtiManager>,
    /// Per-VM JNI runtime, `JavaVM*`, reference tables, and native method bindings.
    #[cfg(not(target_family = "wasm"))]
    jni: Arc<crate::jni::JniRuntime>,
    /// The garbage collector for the VM. Declared last so it drops after all other VM resources
    /// when the default drop order applies. The explicit `Drop` impl below also calls `stop()`
    /// before any fields are dropped, making this ordering defense-in-depth rather than the
    /// sole correctness mechanism.
    garbage_collector: Arc<GarbageCollector>,
}

impl Drop for VM {
    fn drop(&mut self) {
        if let Some(compiler) = &self.compiler {
            compiler.shutdown();
        }
        self.jvmti.shutdown();
        if let Some(hooks) = ristretto_types::JvmtiHookRegistry::try_for_vm(self) {
            hooks.set_notifier(None);
        }
        // Unload dynamic JNI libraries (invoking `JNI_OnUnload`) and release JNI GC roots
        // before stopping threads and the garbage collector.
        if let Some(libs) = self
            .resource_manager
            .get::<ristretto_intrinsics::native_library::NativeLibraries>()
        {
            libs.unload_all();
        }
        #[cfg(not(target_family = "wasm"))]
        self.jni.shutdown();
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
        for slot in &mut self.primitive_array_mirrors {
            let _ = slot.take();
        }
        for slot in &mut self.fast_throw_exceptions {
            let _ = slot.take();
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

    /// Charges estimated class metadata and constant-pool bytes for `class` against the VM's
    /// metaspace budget (`-XX:MaxMetaspaceSize`), at most once per `Class` definition.
    ///
    /// # Errors
    /// Returns `OutOfMemoryError("Metaspace")` if the configured metaspace limit is exceeded.
    pub(crate) async fn charge_metaspace_for_class(
        &self,
        class: &Class,
        elapsed_ns: u64,
    ) -> Result<()> {
        if class.is_metaspace_charged() {
            return Ok(());
        }
        let method_bytes: u64 = class
            .methods()
            .iter()
            .map(|m| m.code().len() as u64 + 64)
            .sum();
        let total_bytes = 256u64
            .saturating_add((class.class_file().constant_pool.len() as u64).saturating_mul(24))
            .saturating_add((class.class_file().fields.len() as u64).saturating_mul(48))
            .saturating_add(method_bytes);
        if !class.try_claim_metaspace_charge() {
            return Ok(());
        }
        let is_bootstrap = class.is_primitive()
            || class.class_loader().ok().flatten().is_some_and(|loader| {
                loader.loader_type() == Some(ristretto_classloader::ClassLoaderType::Bootstrap)
            });
        let max_metaspace = self.configuration.max_metaspace_size();
        let limit = (max_metaspace != usize::MAX).then(|| {
            let cap = max_metaspace as u64;
            if is_bootstrap {
                cap
            } else {
                // Reserve a small slice of the configured metaspace cap for the bootstrap
                // loader so exhausting metaspace in a user class loader still allows lazy
                // JDK core classes (e.g. PrintStream encoders, Shutdown, stack traces) to
                // load while recovering from OutOfMemoryError.
                let bootstrap_reserve = (cap / 8).min(512 * 1024);
                cap.saturating_sub(bootstrap_reserve)
            }
        });
        if !self
            .metrics
            .try_reserve_class_loaded(total_bytes, method_bytes, elapsed_ns, limit)
        {
            if limit.is_some() {
                let _ = self.garbage_collector.collect_full_async().await;
                if self.metrics.try_reserve_class_loaded(
                    total_bytes,
                    method_bytes,
                    elapsed_ns,
                    limit,
                ) {
                    return Ok(());
                }
            }
            class.clear_metaspace_charge();
            return Err(crate::JavaError::OutOfMemoryError("Metaspace".to_string()).into());
        }
        Ok(())
    }

    /// Registers the VM's [`ClassUnloadingHook`] with its garbage collector using a weak VM
    /// back-reference so the collector never keeps the VM alive past drop.
    pub(crate) fn register_class_unloading_hook(self: &Arc<Self>) {
        if let Ok(reg) = self
            .resource_manager
            .get_or_init(ristretto_types::ClassRegistry::default)
        {
            let _ = self.class_registry.set(reg);
        }
        self.garbage_collector
            .register_class_unloading_hook(Arc::new(VmClassUnloadingHook(Arc::downgrade(self))));
    }

    fn trace_caches_for_young(&self, visit: &mut dyn FnMut(*mut ObjectHeader)) {
        self.resolved_constants
            .for_each_unloadable_table(|_, table| {
                for entry in table.entries() {
                    if let Some(outcome) = entry.get() {
                        let hdr = match outcome {
                            Ok(val) | Err(val) => val.raw_header(),
                        };
                        if !hdr.is_null() {
                            visit(hdr);
                        }
                    }
                }
            });
        self.call_site_cache.trace_all_for_young(visit);
        self.method_ref_cache.for_each_unloadable_table(|_, table| {
            for entry in table.entries() {
                entry.visit_heap_refs(visit);
            }
        });
    }

    fn trace_caches_for_class(&self, class_ptr: usize, visit: &mut dyn FnMut(*mut ObjectHeader)) {
        self.resolved_constants
            .for_class_tables(class_ptr, |table| {
                for entry in table.entries() {
                    if let Some(outcome) = entry.get() {
                        let hdr = match outcome {
                            Ok(val) | Err(val) => val.raw_header(),
                        };
                        if !hdr.is_null() {
                            visit(hdr);
                        }
                    }
                }
            });
        self.call_site_cache.trace_for_class(class_ptr, visit);
        self.method_ref_cache.for_class_tables(class_ptr, |table| {
            for entry in table.entries() {
                entry.visit_heap_refs(visit);
            }
        });
    }

    fn on_full_sweep_complete(&self, collector: &GarbageCollector) {
        // Reclaim cleared weak interned strings on every Full GC.
        self.string_pool.prune_cleared();

        let Ok(registry) = ristretto_types::ClassRegistry::for_vm(self) else {
            return;
        };
        let pending = registry.take_and_prune_pending_unload();
        if pending.dead_classes.is_empty() && pending.dead_loaders.is_empty() {
            return;
        }

        let mut unloaded_class_ptrs = AHashSet::with_capacity(pending.dead_classes.len());
        let mut unloaded_type_ids = AHashSet::new();
        for (_, class) in &pending.dead_classes {
            unloaded_class_ptrs.insert(Arc::as_ptr(class) as usize);
            if let Some(tid) = class.registered_type_id(collector) {
                unloaded_type_ids.insert(tid);
            }
        }

        // Prune VM and JIT caches BEFORE unregistering and recycling `TypeTable` IDs so no
        // surviving cache or inline-cache slot can ever alias a recycled `type_id`.
        self.resolved_constants
            .retain_with_invalidation(|class_ptr, _| !unloaded_class_ptrs.contains(&class_ptr));
        self.call_site_cache
            .prune_unloaded_classes(&unloaded_class_ptrs);
        self.method_ref_cache
            .retain_with_invalidation(|class_ptr, table| {
                !unloaded_class_ptrs.contains(&class_ptr)
                    && !table
                        .entries()
                        .iter()
                        .any(|entry| entry.references_unloaded_classes(&unloaded_class_ptrs))
            });
        self.field_ref_cache
            .retain_with_invalidation(|class_ptr, table| {
                !unloaded_class_ptrs.contains(&class_ptr)
                    && !table.entries().iter().any(|entry| {
                        entry
                            .get()
                            .is_some_and(|r| r.references_unloaded_classes(&unloaded_class_ptrs))
                    })
            });
        self.alloc_ref_cache
            .retain_with_invalidation(|class_ptr, table| {
                !unloaded_class_ptrs.contains(&class_ptr)
                    && !table.entries().iter().any(|entry| {
                        entry.references_unloaded(&unloaded_class_ptrs, &unloaded_type_ids)
                    })
            });
        if let Some(compiler) = &self.compiler {
            compiler.on_classes_unloaded(&unloaded_class_ptrs, &unloaded_type_ids);
        }

        // Prune weak-hidden array caches and loading constraints on built-in loaders.
        if let Ok(root_loader) = self.class_loader.try_read() {
            root_loader.prune_weak_classes_chain();
        }

        // Release remaining roots, recycle `TypeTable` IDs, and credit metaspace metrics.
        for (_, class) in &pending.dead_classes {
            ristretto_gc::HeapOwner::release_heap_roots(&**class);
            if let Some(tid) = class.registered_type_id(collector) {
                collector.unregister_type(tid);
                class.clear_registered_type_id(collector);
            }
            if class.is_metaspace_charged() {
                self.metrics
                    .record_class_unloaded(class.estimated_metaspace_bytes());
            }
        }
        for (_, loader) in &pending.dead_loaders {
            loader.clear_for_unload();
        }
    }

    pub(crate) fn out_of_memory_error(&self) -> Option<Value> {
        self.emergency_oom.get().cloned()
    }

    /// Get VM statistics
    pub fn statistics(&self) -> Statistics {
        self.garbage_collector.statistics().unwrap_or_default()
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

    /// Get the method registry
    pub fn method_registry(&self) -> &MethodRegistry {
        &self.method_registry
    }

    /// Get the per-VM typed resource manager.
    ///
    /// Resources pre-registered via [`ConfigurationBuilder::add_resource`] or lazily created with
    /// [`ResourceManager::get_or_init`] are accessible here and from custom intrinsic handlers.
    #[must_use]
    pub fn resource_manager(&self) -> &ResourceManager {
        &self.resource_manager
    }

    /// Get a shared handle to the method registry (used by background JIT workers without
    /// retaining an `Arc<VM>`).
    #[cfg(any(
        target_family = "wasm",
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    ))]
    pub(crate) fn method_registry_arc(&self) -> &Arc<MethodRegistry> {
        &self.method_registry
    }

    /// Get the JIT Compiler
    pub(crate) fn compiler(&self) -> Option<&Compiler> {
        self.compiler.as_deref()
    }

    /// Get a shared handle to the JIT Compiler (used by background JIT workers without
    /// retaining an `Arc<VM>`).
    #[cfg(any(
        target_family = "wasm",
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    ))]
    pub(crate) fn compiler_arc(&self) -> Option<&Arc<Compiler>> {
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
    #[cfg(all(feature = "execution-measurement", target_has_atomic = "64"))]
    pub fn arm_execution_measurement(
        &self,
        limits: crate::execution_measurement::Limits,
    ) -> Result<()> {
        self.execution_recorder.arm_measurement(limits)
    }

    /// Takes the terminal or incomplete measurement packet once, without invoking Java.
    #[cfg(all(feature = "execution-measurement", target_has_atomic = "64"))]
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
    pub(crate) fn file_handles(&self) -> &FileHandleManager {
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

    #[cfg(any(
        target_family = "wasm",
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    ))]
    #[inline]
    pub(crate) fn cached_object_array_type_id(&self) -> u32 {
        self.object_array_type_id.load(Ordering::Acquire)
    }

    #[cfg(any(
        target_family = "wasm",
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    ))]
    #[inline]
    pub(crate) fn set_cached_object_array_type_id(&self, tid: u32) {
        self.object_array_type_id.store(tid, Ordering::Release);
    }

    /// Returns the cached `java.lang.Class` mirror for a primitive array `type_id` (`1..=8`)
    /// as a zero-refcount [`BorrowedReturn`].
    #[inline]
    pub(crate) fn cached_primitive_array_mirror_return(&self, tid: u32) -> Option<BorrowedReturn> {
        self.primitive_array_mirrors
            .get(tid as usize)
            .and_then(OnceLock::get)
            .map(PinnedGcObject::as_borrowed_return)
    }

    /// Caches the materialized `java.lang.Class` mirror for a primitive array `type_id` (`1..=8`).
    #[inline]
    pub(crate) fn cache_primitive_array_mirror(&self, tid: u32, mirror: &GcObject) {
        if let Some(slot) = self.primitive_array_mirrors.get(tid as usize) {
            let _ = slot.set(PinnedGcObject::new(mirror.clone()));
        }
    }

    /// Returns the pinned raw header address of the cached stackless fast-throw singleton for
    /// `kind` (`0` = NPE, `1` = AIOOBE, `2` = `ArithmeticException`), if promoted.
    #[inline]
    pub(crate) fn fast_throw_exception_ptr(&self, kind: usize) -> Option<usize> {
        self.fast_throw_exceptions
            .get(kind)
            .and_then(OnceLock::get)
            .map(|(_, ptr)| *ptr)
    }

    /// Increments and returns the prior JIT fast-throw count for `kind`.
    #[inline]
    pub(crate) fn increment_fast_throw_count(&self, kind: usize) -> u32 {
        self.fast_throw_counts
            .get(kind)
            .map_or(0, |c| c.fetch_add(1, Ordering::Relaxed))
    }

    /// Caches a VM-pinned stackless fast-throw exception singleton for `kind` and returns its
    /// stable raw header pointer.
    #[inline]
    pub(crate) fn cache_fast_throw_exception(&self, kind: usize, exc: GcObject) -> usize {
        let ptr = exc.header_ptr() as usize;
        if let Some(slot) = self.fast_throw_exceptions.get(kind) {
            let _ = slot.set((PinnedGcObject::new(exc), ptr));
            if let Some((_, cached_ptr)) = slot.get() {
                return *cached_ptr;
            }
        }
        ptr
    }

    #[cfg(any(
        target_family = "wasm",
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    ))]
    #[inline]
    pub(crate) fn vector_type_ids(&self) -> &ristretto_jit::fast::FastVectorTypeIds {
        &self.vector_type_ids
    }

    #[inline]
    pub(crate) fn vector_type_ids_gen(&self) -> u64 {
        self.vector_type_ids_gen.load(Ordering::Acquire)
    }

    #[inline]
    pub(crate) fn vector_type_ids_synced_gen(&self) -> u64 {
        self.vector_type_ids_synced_gen.load(Ordering::Acquire)
    }

    #[inline]
    pub(crate) fn mark_vector_type_ids_dirty(&self) {
        self.vector_type_ids_gen.fetch_add(1, Ordering::Release);
    }

    #[inline]
    pub(crate) fn mark_vector_type_ids_synced(&self, generation: u64) {
        self.vector_type_ids_synced_gen
            .fetch_max(generation, Ordering::Release);
    }

    #[inline]
    pub(crate) fn cached_exit_state(&self) -> Option<&Arc<ristretto_types::VmExitState>> {
        if let Some(state) = self.exit_state.get() {
            return Some(state);
        }
        let state = ristretto_types::VmExitState::for_vm(self).ok()?;
        let _ = self.exit_state.set(state);
        self.exit_state.get()
    }

    /// Get the method reference cache for caching resolved method refs.
    /// JPMS access checks are performed at resolution time and cached.
    pub(crate) fn method_ref_cache(&self) -> &MethodRefCache {
        &self.method_ref_cache
    }

    /// Get the per-VM lazy Register-VM bytecode program cache.
    #[inline]
    pub(crate) fn reg_vm_cache(&self) -> &crate::reg_vm::RegVmCache {
        &self.reg_vm_cache
    }

    /// Get a shared handle to the per-VM Register-VM bytecode program cache (used by background
    /// JIT workers without retaining an `Arc<VM>`).
    #[cfg(any(
        target_family = "wasm",
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    ))]
    pub(crate) fn reg_vm_cache_arc(&self) -> &Arc<crate::reg_vm::RegVmCache> {
        &self.reg_vm_cache
    }

    /// Invalidate cached method resolutions and JIT-compiled code (called after class
    /// redefinition, class retransformation, or native-method prefix updates).
    pub(crate) fn invalidate_method_caches(&self) {
        self.method_ref_cache.clear();
        self.reg_vm_cache.invalidate_all();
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
        if self.is_debug_active() {
            let thread = self.primordial_thread().await?;
            thread.service_debug_suspend_simple().await?;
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

    /// Returns the raw C-ABI `JavaVM*` pointer for this VM.
    ///
    /// This pointer remains valid for the entire lifetime of the [`VM`] and can be passed
    /// directly to C JNI code or wrapped in Rust via `jni::JavaVM::from_raw(vm.java_vm_ptr().cast())`.
    #[cfg(not(target_family = "wasm"))]
    #[must_use]
    pub fn java_vm_ptr(&self) -> *mut crate::jni::JavaVM {
        self.jni.java_vm_ptr()
    }

    /// Returns the per-VM JNI runtime coordinator.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn jni_runtime(&self) -> &Arc<crate::jni::JniRuntime> {
        &self.jni
    }

    /// Best-effort synchronous lookup of the primordial thread (used during shutdown / `JNI_OnUnload`).
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn try_primordial_thread_sync(&self) -> Option<Arc<Thread>> {
        let handles = self.thread_handles.try_read_sync()?;
        handles.get(&1).map(|h| h.thread.clone())
    }

    /// Best-effort synchronous lookup of a thread by ID (used by JVMTI native callbacks).
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn try_thread_sync(&self, thread_id: u64) -> Option<Arc<Thread>> {
        let handles = self.thread_handles.try_read_sync()?;
        handles.get(&thread_id).map(|h| h.thread.clone())
    }

    /// Async lookup of a thread by ID (used when synchronous `try_read_sync` hits contention).
    #[cfg(not(target_family = "wasm"))]
    pub(crate) async fn thread(&self, thread_id: u64) -> Option<Arc<Thread>> {
        self.thread_handles
            .get(&thread_id)
            .await
            .map(|h| h.thread.clone())
    }

    #[cfg(not(target_family = "wasm"))]
    async fn resolve_native_thread_group(
        &self,
        thread: &Arc<Thread>,
        group: Option<Value>,
        java_version: &Version,
    ) -> Result<Value> {
        use ristretto_classfile::JAVA_17;

        if let Some(group) = group
            && !group.is_null()
        {
            return Ok(group);
        }
        // Default to the primordial thread's main ThreadGroup when available.
        let mut found_group = None;
        if let Ok(primordial) = self.primordial_thread().await {
            let primordial_obj = primordial.java_object().await;
            if let Ok(obj) = primordial_obj.as_object_ref() {
                if java_version <= &JAVA_17 {
                    found_group = obj.value("group").ok();
                } else if let Ok(holder) = obj.value("holder")
                    && let Ok(holder_obj) = holder.as_object_ref()
                {
                    found_group = holder_obj.value("group").ok();
                }
            }
        }
        match found_group {
            Some(g) if !g.is_null() => Ok(g),
            _ => {
                thread
                    .object("java.lang.ThreadGroup", "", &[] as &[Value])
                    .await
            }
        }
    }

    /// Attaches a foreign native OS thread (e.g. from `JavaVM::AttachCurrentThread`) as a live
    /// Java `Thread` registered in this VM.
    ///
    /// # Errors
    /// Returns an error if the Java `Thread` object cannot be constructed or registered.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) async fn attach_native_thread(
        &self,
        name: Option<String>,
        group: Option<Value>,
        daemon: bool,
    ) -> Result<Arc<Thread>> {
        use ristretto_classfile::JAVA_17;
        use ristretto_classloader::Object;
        use ristretto_types::JavaObject as _;

        let thread_id = self.next_thread_id()?;
        let thread = Thread::new(&self.vm, thread_id);
        let thread_id_i64 = i64::try_from(thread_id)?;
        let thread_name = name.unwrap_or_else(|| format!("Thread-{thread_id}"));
        thread.set_name(&thread_name).await;

        let java_version = self.java_class_file_version();
        let thread_group = self
            .resolve_native_thread_group(&thread, group, java_version)
            .await?;

        // Match HotSpot (`JavaThread::allocate_threadObj`): attached native OS threads have no
        // parent Java thread and start with `contextClassLoader == null` unless explicitly set.
        let thread_class = thread.class("java.lang.Thread").await?;
        let mut new_thread = Object::new_in_async(&self.garbage_collector, thread_class).await?;
        new_thread.set_value("eetop", Value::Long(thread_id_i64))?;
        new_thread.set_value("tid", Value::Long(thread_id_i64))?;
        let name_val: Value = thread_name.to_object(&*thread).await?;
        new_thread.set_value("name", name_val)?;

        if java_version <= &JAVA_17 {
            new_thread.set_value("daemon", Value::Int(i32::from(daemon)))?;
            new_thread.set_value("group", thread_group.clone())?;
            new_thread.set_value("priority", Value::Int(5))?;
            new_thread.set_value("stackSize", Value::Long(0))?;
            new_thread.set_value("threadStatus", Value::Int(4))?; // Runnable
        } else {
            let field_holder_class = thread.class("java.lang.Thread$FieldHolder").await?;
            let mut field_holder =
                Object::new_in_async(&self.garbage_collector, field_holder_class).await?;
            field_holder.set_value("daemon", Value::Int(i32::from(daemon)))?;
            field_holder.set_value("group", thread_group.clone())?;
            field_holder.set_value("priority", Value::Int(5))?;
            field_holder.set_value("stackSize", Value::Long(0))?;
            field_holder.set_value("threadStatus", Value::Int(4))?; // Runnable
            let field_holder =
                Value::try_from_object_async(&self.garbage_collector, field_holder).await?;
            new_thread.set_value("holder", field_holder)?;
            new_thread.set_value("interrupted", Value::Int(0))?;
        }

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

        let java_thread_obj =
            Value::try_from_object_async(&self.garbage_collector, new_thread).await?;
        thread.set_java_object(java_thread_obj.clone()).await;
        let mut handle = ThreadHandle::from(thread.clone());
        handle.daemon = daemon;
        self.thread_handles.insert(thread_id, handle).await?;

        // Register the thread with its ThreadGroup on JDK 8-17 (`addUnstarted()` before `add(Thread)`
        // so `ThreadGroup.nUnstartedThreads` does not underflow). JDK 19+ removed `ThreadGroup.add(Thread)`.
        if java_version <= &JAVA_17 && !thread_group.is_null() {
            let _ = thread
                .invoke(
                    "java.lang.ThreadGroup",
                    "addUnstarted()V",
                    std::slice::from_ref(&thread_group),
                )
                .await;
            let _ = thread
                .invoke(
                    "java.lang.ThreadGroup",
                    "add(Ljava/lang/Thread;)V",
                    &[thread_group, java_thread_obj.clone()],
                )
                .await;
        }

        // Notify JVMTI `ThreadStart` listeners.
        if let Some(hooks) = ristretto_types::JvmtiHookRegistry::try_for_vm(self)
            && hooks.is_active()
        {
            hooks.notify_thread_start(thread_id, java_thread_obj);
        }

        Ok(thread)
    }

    /// Detaches a foreign native OS thread previously attached by [`Self::attach_native_thread`],
    /// releasing any Java monitors held by the thread, marking it `TERMINATED`, notifying
    /// `Thread.join()` waiters, and emitting JVMTI `ThreadEnd`.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) async fn detach_native_thread(&self, thread_id: u64) {
        use ristretto_intrinsics::java::lang::thread::{ThreadState, set_thread_status};

        let Some(handle) = self.thread_handles.get(&thread_id).await else {
            return;
        };
        let thread = handle.thread.clone();
        drop(handle);

        // Per JNI spec, all Java monitors held by the thread are released on detach.
        thread.release_all_explicit_monitors();

        let thread_object = thread.java_object().await;

        let vm_dead = self.jvmti.phase() == crate::jvmti::JvmtiPhase::Dead;

        // Notify JVMTI `ThreadEnd` listeners before marking terminated (never after `VmDeath`).
        if !vm_dead
            && let Some(hooks) = ristretto_types::JvmtiHookRegistry::try_for_vm(self)
            && hooks.is_active()
        {
            hooks.notify_thread_end(thread_id, thread_object.clone());
        }

        // Mark `TERMINATED` and clear `eetop = 0` so `Thread.isAlive()` returns `false`.
        let _ = set_thread_status(&thread_object, ThreadState::TERMINATED);
        if let Ok(mut thread_obj) = thread_object.as_object_mut() {
            let _ = thread_obj.set_value("eetop", Value::Long(0));
        }

        // Notify ThreadGroup on JDK 8-17 so `ThreadGroup.activeCount()` decrements cleanly
        // (skip when the VM has already entered `Dead` phase during `DestroyJavaVM`).
        if !vm_dead && self.java_class_file_version() <= &ristretto_classfile::JAVA_17 {
            let group = thread_object
                .as_object_ref()
                .ok()
                .and_then(|obj| obj.value("group").ok())
                .filter(|group| !group.is_null());
            if let Some(group) = group {
                let _ = thread
                    .invoke(
                        "java.lang.ThreadGroup",
                        "threadTerminated(Ljava/lang/Thread;)V",
                        &[group, thread_object.clone()],
                    )
                    .await;
            }
        }

        // Notify any threads waiting in `Thread.join()` on the `Thread` object's monitor.
        if let Value::Object(Some(reference)) = &thread_object
            && let Some(monitor_id) = ristretto_intrinsics::get_monitor_id(reference)
        {
            reference.inflate_monitor_async().await;
            let monitor = self.monitor_registry.monitor(monitor_id);
            if monitor.acquire(thread_id).await.is_ok() {
                let _ = monitor.notify_all(thread_id);
                let _ = monitor.release(thread_id);
            }
        }

        if thread_id == 1 {
            // Keep primordial thread handle #1 in `thread_handles` (marked daemon) so subsequent
            // `DestroyJavaVM` / shutdown hooks / `AttachCurrentThread` can still resolve it.
            if let Some(mut handle) = self.thread_handles.get_mut(&1).await {
                handle.daemon = true;
            }
        } else {
            let _ = self.thread_handles.remove(&thread_id).await;
        }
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

    /// The string pool is used to store and intern strings for the VM.
    pub(crate) fn string_pool(&self) -> &StringPool {
        &self.string_pool
    }

    pub(crate) fn string_pool_arc(&self) -> &Arc<StringPool> {
        &self.string_pool
    }

    /// Get the call site cache for invokedynamic recursion prevention
    pub(crate) fn call_site_cache(&self) -> &CallSiteCache {
        &self.call_site_cache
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

    fn file_handles(&self) -> &FileHandleManager {
        Self::file_handles(self)
    }

    fn thread_handles(&self) -> &HandleManager<u64, ThreadHandle<Thread>> {
        Self::thread_handles(self)
    }

    fn release_thread_resources(&self, thread_id: u64) {
        #[cfg(not(target_family = "wasm"))]
        self.jni.release_thread_env(thread_id);
        #[cfg(target_family = "wasm")]
        let _ = thread_id;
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

    fn class_registry(&self) -> Option<&Arc<ristretto_types::ClassRegistry>> {
        self.class_registry.get()
    }

    fn display_backend(&self) -> Option<Arc<dyn DisplayBackend>> {
        self.display_backend.clone()
    }

    fn sandbox_policy(&self) -> Option<&Arc<SandboxPolicy>> {
        Some(&self.sandbox_policy)
    }

    fn metrics(&self) -> &ristretto_types::VmMetrics {
        &self.metrics
    }

    fn max_metaspace_bytes(&self) -> usize {
        self.configuration.max_metaspace_size()
    }

    fn is_jit_enabled(&self) -> bool {
        self.compiler
            .as_ref()
            .is_some_and(|compiler| !compiler.is_interpreted())
    }

    fn cached_primitive_array_mirror_return(&self, type_id: u32) -> Option<BorrowedReturn> {
        Self::cached_primitive_array_mirror_return(self, type_id)
    }

    fn cache_primitive_array_mirror(&self, type_id: u32, mirror: &GcObject) {
        Self::cache_primitive_array_mirror(self, type_id, mirror);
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

/// Bridges `ristretto_gc` class-unloading callbacks to a [`VM`] via a weak back-reference so the
/// collector never keeps a dropped VM alive.
struct VmClassUnloadingHook(Weak<VM>);

impl ClassUnloadingHook for VmClassUnloadingHook {
    fn trace_all_for_young(&self, visit: &mut dyn FnMut(*mut ObjectHeader)) {
        let Some(vm) = self.0.upgrade() else {
            return;
        };
        if let Ok(registry) = ristretto_types::ClassRegistry::for_vm(&*vm) {
            registry.trace_all_for_young(visit);
        }
        vm.trace_caches_for_young(visit);
        vm.module_system.visit_young_roots(visit);
    }

    fn trace_marked_full(
        &self,
        cycle_id: u64,
        is_live: &dyn Fn(*mut ObjectHeader) -> bool,
        visit: &mut dyn FnMut(*mut ObjectHeader),
    ) -> bool {
        let Some(vm) = self.0.upgrade() else {
            return false;
        };
        let mut marked_any = vm.module_system.trace_full_conditional(is_live, visit);
        let Ok(registry) = ristretto_types::ClassRegistry::for_vm(&*vm) else {
            return marked_any;
        };
        marked_any |= registry.trace_marked_full(
            cycle_id,
            is_live,
            &mut |hdr| {
                if is_live(hdr) {
                    false
                } else {
                    visit(hdr);
                    true
                }
            },
            &mut |class_ptr, visitor| {
                vm.trace_caches_for_class(class_ptr, visitor);
            },
        );
        marked_any
    }

    fn on_full_mark_complete(&self, cycle_id: u64, is_live: &dyn Fn(*mut ObjectHeader) -> bool) {
        let Some(vm) = self.0.upgrade() else {
            return;
        };
        vm.module_system.prune_unloaded(is_live);
        if let Ok(registry) = ristretto_types::ClassRegistry::for_vm(&*vm) {
            registry.on_full_mark_complete(cycle_id, is_live);
        }
    }

    fn on_full_sweep_complete(&self, collector: &GarbageCollector) {
        let Some(vm) = self.0.upgrade() else {
            return;
        };
        vm.on_full_sweep_complete(collector);
    }
}
