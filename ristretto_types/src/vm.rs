use crate::assertions::AssertionConfiguration;
use crate::display::DisplayBackend;
#[cfg(not(target_family = "wasm"))]
use crate::handles::SocketHandle;
use crate::handles::{FileHandleManager, HandleManager, ThreadHandle};
use crate::metrics::VmMetrics;
use crate::module_access::ModuleAccess;
use crate::monitor::MonitorRegistry;
use crate::native_memory::NativeMemory;
use crate::resource_manager::ResourceManager;
use crate::sandbox::SandboxPolicy;
use crate::{Result, StringFactory};
use ahash::AHashMap;
use ristretto_classfile::{JavaStr, VerifyMode, Version};
use ristretto_classloader::{
    BorrowedObject, BorrowedReturn, Class, ClassLoader, ClassPath, GcObject, Value,
};
use ristretto_gc::GarbageCollector;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::{Mutex, RwLock};

/// First descriptor value reserved for VM-managed network handles.
///
/// Native file descriptors occupy a small, process-wide integer range. Keeping
/// synthetic descriptors above the maximum descriptor range used by supported
/// hosts prevents file and socket handle maps from aliasing the same value.
pub const FIRST_NIO_FD: i32 = 1 << 30;

/// Trait representing the virtual machine.
pub trait VM: Send + Sync {
    /// The concrete thread type for this VM.
    type ThreadType: crate::Thread;

    /// The concrete module system type.
    type ModuleSystem: ModuleAccess;

    /// Get the garbage collector.
    fn garbage_collector(&self) -> &Arc<GarbageCollector>;

    /// Get the Java home directory.
    fn java_home(&self) -> &PathBuf;

    /// Get the Java version string.
    fn java_version(&self) -> &str;

    /// Get the Java major version number.
    fn java_major_version(&self) -> u16;

    /// Get the Java class file version.
    fn java_class_file_version(&self) -> &Version;

    /// Get the string constructors selected once when this VM was created.
    fn string_factory(&self) -> &StringFactory;

    /// Get the system properties.
    fn system_properties(&self) -> &AHashMap<String, String>;

    /// Get the raw JVM runtime arguments passed before the main class, JAR, or module target.
    fn runtime_arguments(&self) -> &[String];

    /// Get the VM assertion configuration (`-ea`, `-da`, `-esa`, `-dsa`).
    fn assertion_configuration(&self) -> &AssertionConfiguration;

    /// Get the next thread ID.
    ///
    /// # Errors
    /// Returns an error if the ID cannot be generated.
    fn next_thread_id(&self) -> Result<u64>;

    /// Get the next hidden class suffix.
    ///
    /// # Errors
    /// Returns an error if the suffix cannot be generated.
    fn next_hidden_class_suffix(&self) -> Result<u64>;

    /// Get the next NIO file descriptor.
    fn next_nio_fd(&self) -> i32;

    /// Load a class by name.
    ///
    /// # Errors
    /// Returns an error if the class cannot be loaded.
    fn class<'a>(&'a self, class_name: &'a str) -> crate::BoxFuture<'a, Result<Arc<Class>>>;

    /// Invoke the main method of a class.
    ///
    /// # Errors
    /// Returns an error if the main method cannot be invoked.
    fn invoke_main<'a>(
        &'a self,
        parameters: &'a [&'a str],
    ) -> crate::BoxFuture<'a, Result<Option<Value>>>;

    /// Get the module system.
    fn module_system(&self) -> &Self::ModuleSystem;

    /// Get the class path.
    fn class_path(&self) -> &ClassPath;

    /// Get the verification mode.
    fn verify_mode(&self) -> VerifyMode;

    /// Get whether preview features are enabled.
    fn preview_features(&self) -> bool;

    /// Get whether object finalization is enabled (JEP 421 `--finalization=enabled|disabled`).
    fn finalization_enabled(&self) -> bool;

    /// Get the standard input stream.
    fn stdin(&self) -> Arc<Mutex<dyn Read + Send + Sync>>;

    /// Get the standard output stream.
    fn stdout(&self) -> Arc<Mutex<dyn Write + Send + Sync>>;

    /// Get the standard error stream.
    fn stderr(&self) -> Arc<Mutex<dyn Write + Send + Sync>>;

    /// Returns `true` if standard input was redirected from the default host stream.
    fn is_stdin_redirected(&self) -> bool {
        false
    }

    /// Returns `true` if standard output was redirected from the default host stream.
    fn is_stdout_redirected(&self) -> bool {
        false
    }

    /// Returns `true` if standard error was redirected from the default host stream.
    fn is_stderr_redirected(&self) -> bool {
        false
    }

    /// Get the native memory manager.
    fn native_memory(&self) -> &NativeMemory;

    /// Returns `true` if arbitrary raw host native memory access (outside VM-managed allocations)
    /// is enabled for this VM.
    fn allow_native_memory_access(&self) -> bool {
        self.native_memory().allows_foreign_host_access()
    }

    /// Get the resource manager for type-erased per-VM resource storage.
    fn resource_manager(&self) -> &ResourceManager;

    /// Optional fast cached accessor for this VM's [`crate::ClassRegistry`], bypassing
    /// `ResourceManager` `RwLock` + `TypeId` lookup on hot reflection/mirror paths.
    fn class_registry(&self) -> Option<&Arc<crate::ClassRegistry>> {
        None
    }

    /// Returns the attached headful or virtual display backend, if configured.
    fn display_backend(&self) -> Option<Arc<dyn DisplayBackend>> {
        None
    }

    /// Returns `true` if a display backend is configured (or will be lazily initialized on demand).
    fn has_display_backend(&self) -> bool {
        self.display_backend().is_some()
    }

    /// Returns `true` if a headful display backend is configured (or will be lazily initialized).
    fn has_headful_display(&self) -> bool {
        self.display_backend().is_some_and(|b| b.is_headful())
    }

    /// Returns the VM-level sandbox policy enforced for Applets and JNLP applications.
    fn sandbox_policy(&self) -> Option<&Arc<SandboxPolicy>> {
        None
    }

    /// Get the VM-wide telemetry and management metrics.
    fn metrics(&self) -> &VmMetrics;

    /// Returns the configured maximum metaspace size in bytes (`usize::MAX` if unlimited).
    fn max_metaspace_bytes(&self) -> usize {
        usize::MAX
    }

    /// Returns `true` if JIT compilation is enabled for this VM.
    fn is_jit_enabled(&self) -> bool {
        false
    }

    /// Returns the cached `java.lang.Class` mirror for a primitive array `type_id` (`1..=8`)
    /// as a zero-refcount [`BorrowedReturn`], if already materialized.
    fn cached_primitive_array_mirror_return(&self, _type_id: u32) -> Option<BorrowedReturn> {
        None
    }

    /// Caches the materialized `java.lang.Class` mirror for a primitive array `type_id` (`1..=8`).
    fn cache_primitive_array_mirror(&self, _type_id: u32, _mirror: &GcObject) {}

    /// Returns the cached flat-heap `type_id` for `[Ljava/lang/Object;`, or `0` if not yet cached.
    fn cached_object_array_type_id(&self) -> u32 {
        0
    }

    /// Synchronously interns `candidate` (a live `java.lang.String`) under `key` in the VM string
    /// pool, returning the canonical interned `String` object without async dispatch.
    fn try_intern_string_object_sync(
        &self,
        _key: &JavaStr,
        _candidate: BorrowedObject<'_>,
    ) -> Option<GcObject> {
        None
    }

    /// Get the file handles manager.
    fn file_handles(&self) -> &FileHandleManager;

    /// Get the socket handles manager.
    #[cfg(not(target_family = "wasm"))]
    fn socket_handles(&self) -> &HandleManager<i32, SocketHandle>;

    /// Get the thread handles manager.
    fn thread_handles(&self) -> &HandleManager<u64, ThreadHandle<Self::ThreadType>>;

    /// Releases per-thread VM resources (such as retained JNI environments) when a Java thread exits.
    fn release_thread_resources(&self, _thread_id: u64) {}

    /// Get the monitor registry.
    fn monitor_registry(&self) -> &MonitorRegistry;

    /// Get the class loader.
    fn class_loader(&self) -> Arc<RwLock<Arc<ClassLoader>>>;

    /// Intern a string, returning the associated Java String value.
    ///
    /// # Errors
    /// Returns an error if the string cannot be interned.
    fn intern_string<'a>(
        &'a self,
        thread: &'a Self::ThreadType,
        string: &'a str,
    ) -> crate::BoxFuture<'a, Result<Value>>;

    /// Create a new VM object by invoking a constructor.
    ///
    /// # Errors
    /// Returns an error if the object cannot be created.
    fn object<'a>(
        &'a self,
        class_name: &'a str,
        descriptor: &'a str,
        parameters: &'a [Value],
    ) -> crate::BoxFuture<'a, Result<Value>>;

    /// Create a new thread with the given ID.
    ///
    /// # Errors
    /// Returns an error if the thread cannot be created.
    fn create_thread(&self, id: u64) -> Result<Arc<Self::ThreadType>>;
}

/// Blanket implementation of VM for `Arc<V>` where `V: VM`.
impl<V: VM> VM for Arc<V> {
    type ThreadType = V::ThreadType;
    type ModuleSystem = V::ModuleSystem;

    fn garbage_collector(&self) -> &Arc<GarbageCollector> {
        (**self).garbage_collector()
    }

    fn java_home(&self) -> &PathBuf {
        (**self).java_home()
    }

    fn java_version(&self) -> &str {
        (**self).java_version()
    }

    fn java_major_version(&self) -> u16 {
        (**self).java_major_version()
    }

    fn java_class_file_version(&self) -> &Version {
        (**self).java_class_file_version()
    }

    fn string_factory(&self) -> &StringFactory {
        (**self).string_factory()
    }

    fn system_properties(&self) -> &AHashMap<String, String> {
        (**self).system_properties()
    }

    fn runtime_arguments(&self) -> &[String] {
        (**self).runtime_arguments()
    }

    fn assertion_configuration(&self) -> &AssertionConfiguration {
        (**self).assertion_configuration()
    }

    fn next_thread_id(&self) -> Result<u64> {
        (**self).next_thread_id()
    }

    fn next_hidden_class_suffix(&self) -> Result<u64> {
        (**self).next_hidden_class_suffix()
    }

    fn next_nio_fd(&self) -> i32 {
        (**self).next_nio_fd()
    }

    fn class<'a>(&'a self, class_name: &'a str) -> crate::BoxFuture<'a, Result<Arc<Class>>> {
        (**self).class(class_name)
    }

    fn invoke_main<'a>(
        &'a self,
        parameters: &'a [&'a str],
    ) -> crate::BoxFuture<'a, Result<Option<Value>>> {
        (**self).invoke_main(parameters)
    }

    fn module_system(&self) -> &Self::ModuleSystem {
        (**self).module_system()
    }

    fn class_path(&self) -> &ClassPath {
        (**self).class_path()
    }

    fn verify_mode(&self) -> VerifyMode {
        (**self).verify_mode()
    }

    fn preview_features(&self) -> bool {
        (**self).preview_features()
    }

    fn finalization_enabled(&self) -> bool {
        (**self).finalization_enabled()
    }

    fn stdin(&self) -> Arc<Mutex<dyn Read + Send + Sync>> {
        (**self).stdin()
    }

    fn stdout(&self) -> Arc<Mutex<dyn Write + Send + Sync>> {
        (**self).stdout()
    }

    fn stderr(&self) -> Arc<Mutex<dyn Write + Send + Sync>> {
        (**self).stderr()
    }

    fn is_stdin_redirected(&self) -> bool {
        (**self).is_stdin_redirected()
    }

    fn is_stdout_redirected(&self) -> bool {
        (**self).is_stdout_redirected()
    }

    fn is_stderr_redirected(&self) -> bool {
        (**self).is_stderr_redirected()
    }

    fn native_memory(&self) -> &NativeMemory {
        (**self).native_memory()
    }

    fn allow_native_memory_access(&self) -> bool {
        (**self).allow_native_memory_access()
    }

    fn resource_manager(&self) -> &ResourceManager {
        (**self).resource_manager()
    }

    fn display_backend(&self) -> Option<Arc<dyn DisplayBackend>> {
        (**self).display_backend()
    }

    fn has_display_backend(&self) -> bool {
        (**self).has_display_backend()
    }

    fn has_headful_display(&self) -> bool {
        (**self).has_headful_display()
    }

    fn sandbox_policy(&self) -> Option<&Arc<SandboxPolicy>> {
        (**self).sandbox_policy()
    }

    fn metrics(&self) -> &VmMetrics {
        (**self).metrics()
    }

    fn max_metaspace_bytes(&self) -> usize {
        (**self).max_metaspace_bytes()
    }

    fn is_jit_enabled(&self) -> bool {
        (**self).is_jit_enabled()
    }

    fn cached_primitive_array_mirror_return(&self, type_id: u32) -> Option<BorrowedReturn> {
        (**self).cached_primitive_array_mirror_return(type_id)
    }

    fn cache_primitive_array_mirror(&self, type_id: u32, mirror: &GcObject) {
        (**self).cache_primitive_array_mirror(type_id, mirror);
    }

    fn cached_object_array_type_id(&self) -> u32 {
        (**self).cached_object_array_type_id()
    }

    fn try_intern_string_object_sync(
        &self,
        key: &JavaStr,
        candidate: BorrowedObject<'_>,
    ) -> Option<GcObject> {
        (**self).try_intern_string_object_sync(key, candidate)
    }

    fn thread_handles(&self) -> &HandleManager<u64, ThreadHandle<Self::ThreadType>> {
        (**self).thread_handles()
    }

    fn release_thread_resources(&self, thread_id: u64) {
        (**self).release_thread_resources(thread_id);
    }

    fn file_handles(&self) -> &FileHandleManager {
        (**self).file_handles()
    }

    #[cfg(not(target_family = "wasm"))]
    fn socket_handles(&self) -> &HandleManager<i32, SocketHandle> {
        (**self).socket_handles()
    }

    fn monitor_registry(&self) -> &MonitorRegistry {
        (**self).monitor_registry()
    }

    fn class_loader(&self) -> Arc<RwLock<Arc<ClassLoader>>> {
        (**self).class_loader()
    }

    fn intern_string<'a>(
        &'a self,
        thread: &'a Self::ThreadType,
        string: &'a str,
    ) -> crate::BoxFuture<'a, Result<Value>> {
        (**self).intern_string(thread, string)
    }

    fn object<'a>(
        &'a self,
        class_name: &'a str,
        descriptor: &'a str,
        parameters: &'a [Value],
    ) -> crate::BoxFuture<'a, Result<Value>> {
        (**self).object(class_name, descriptor, parameters)
    }

    fn create_thread(&self, id: u64) -> Result<Arc<Self::ThreadType>> {
        (**self).create_thread(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Thread;
    use crate::test_utils;
    use ristretto_classfile::JAVA_17;

    #[tokio::test]
    async fn test_arc_vm_delegates_to_inner_vm() -> Result<()> {
        let vm: Arc<test_utils::MockVm> = test_utils::MockVm::new(JAVA_17);
        let vm_ref: &dyn VM<ThreadType = test_utils::MockThread, ModuleSystem = test_utils::MockModuleSystem> =
            &vm;
        let thread = test_utils::MockThread::new(vm.clone());

        assert!(Arc::strong_count(vm_ref.garbage_collector()) >= 1);
        assert_eq!(vm_ref.java_home(), &PathBuf::from("/mock/java/home"));
        assert_eq!(vm_ref.java_version(), "mock-java");
        assert_eq!(vm_ref.java_major_version(), JAVA_17.major());
        assert_eq!(vm_ref.java_class_file_version(), &JAVA_17);
        assert!(std::ptr::eq(vm_ref.string_factory(), vm.string_factory()));
        assert!(vm_ref.system_properties().is_empty());
        assert_eq!(vm_ref.runtime_arguments(), &[] as &[String]);
        assert!(!vm_ref.assertion_configuration().user_default());
        assert_eq!(vm_ref.next_thread_id()?, 1);
        assert_eq!(vm_ref.next_hidden_class_suffix()?, 1);
        assert_eq!(vm_ref.next_nio_fd(), FIRST_NIO_FD);
        assert_eq!(
            vm_ref.class("java/lang/Object").await?.name(),
            "java/lang/Object"
        );
        assert_eq!(
            vm_ref.invoke_main(&["arg"]).await?.expect("main result"),
            Value::Int(0)
        );
        assert!(vm_ref.class_path().iter().next().is_none());
        assert_eq!(vm_ref.verify_mode(), VerifyMode::Remote);
        assert!(!vm_ref.preview_features());
        assert!(vm_ref.stdin().try_lock().is_ok());
        assert!(vm_ref.stdout().try_lock().is_ok());
        assert!(vm_ref.stderr().try_lock().is_ok());
        assert!(!vm_ref.native_memory().contains(0));
        assert!(format!("{:?}", vm_ref.resource_manager()).contains("ResourceManager"));
        assert!(vm_ref.file_handles().is_empty().await);
        #[cfg(not(target_family = "wasm"))]
        assert!(vm_ref.socket_handles().read().await.is_empty());
        assert!(vm_ref.thread_handles().read().await.is_empty());
        assert!(Arc::ptr_eq(
            &vm_ref.monitor_registry().monitor(1),
            &vm_ref.monitor_registry().monitor(1)
        ));
        assert_eq!(vm_ref.class_loader().read().await.name(), "bootstrap");
        assert!(vm_ref.intern_string(&thread, "intern").await?.is_object());
        assert!(
            vm_ref
                .object("java/lang/Object", "()V", &[])
                .await?
                .is_object()
        );
        assert_eq!(vm_ref.create_thread(42)?.id(), 42);
        Ok(())
    }

    #[test]
    fn test_arc_vm_forwards_lazy_display_predicates_without_initializing_backend() {
        let vm: Arc<test_utils::MockVm> = test_utils::MockVm::new(JAVA_17);
        vm.set_display_flags(true, true);
        let vm_ref: &dyn VM<ThreadType = test_utils::MockThread, ModuleSystem = test_utils::MockModuleSystem> =
            &vm;

        assert!(vm_ref.has_display_backend());
        assert!(vm_ref.has_headful_display());
        assert_eq!(
            vm.display_backend_calls(),
            0,
            "Arc<V> must forward display predicates without eagerly calling display_backend()"
        );

        vm.set_display_flags(true, false);
        assert!(vm_ref.has_display_backend());
        assert!(!vm_ref.has_headful_display());
        assert_eq!(vm.display_backend_calls(), 0);

        vm.set_display_flags(false, false);
        assert!(!vm_ref.has_display_backend());
        assert!(!vm_ref.has_headful_display());
        assert_eq!(vm.display_backend_calls(), 0);
    }

    struct DefaultDisplayVm(Arc<test_utils::MockVm>);

    impl VM for DefaultDisplayVm {
        type ThreadType = test_utils::MockThread;
        type ModuleSystem = test_utils::MockModuleSystem;
        fn garbage_collector(&self) -> &Arc<GarbageCollector> {
            self.0.garbage_collector()
        }
        fn java_home(&self) -> &PathBuf {
            self.0.java_home()
        }
        fn java_version(&self) -> &str {
            self.0.java_version()
        }
        fn java_major_version(&self) -> u16 {
            self.0.java_major_version()
        }
        fn java_class_file_version(&self) -> &Version {
            self.0.java_class_file_version()
        }
        fn string_factory(&self) -> &StringFactory {
            self.0.string_factory()
        }
        fn system_properties(&self) -> &AHashMap<String, String> {
            self.0.system_properties()
        }
        fn runtime_arguments(&self) -> &[String] {
            self.0.runtime_arguments()
        }
        fn assertion_configuration(&self) -> &AssertionConfiguration {
            self.0.assertion_configuration()
        }
        fn next_thread_id(&self) -> Result<u64> {
            self.0.next_thread_id()
        }
        fn next_hidden_class_suffix(&self) -> Result<u64> {
            self.0.next_hidden_class_suffix()
        }
        fn next_nio_fd(&self) -> i32 {
            self.0.next_nio_fd()
        }
        fn class<'a>(&'a self, class_name: &'a str) -> crate::BoxFuture<'a, Result<Arc<Class>>> {
            self.0.class(class_name)
        }
        fn invoke_main<'a>(
            &'a self,
            parameters: &'a [&'a str],
        ) -> crate::BoxFuture<'a, Result<Option<Value>>> {
            self.0.invoke_main(parameters)
        }
        fn module_system(&self) -> &Self::ModuleSystem {
            self.0.module_system()
        }
        fn class_path(&self) -> &ClassPath {
            self.0.class_path()
        }
        fn verify_mode(&self) -> VerifyMode {
            self.0.verify_mode()
        }
        fn preview_features(&self) -> bool {
            self.0.preview_features()
        }
        fn finalization_enabled(&self) -> bool {
            self.0.finalization_enabled()
        }
        fn stdin(&self) -> Arc<Mutex<dyn Read + Send + Sync>> {
            self.0.stdin()
        }
        fn stdout(&self) -> Arc<Mutex<dyn Write + Send + Sync>> {
            self.0.stdout()
        }
        fn stderr(&self) -> Arc<Mutex<dyn Write + Send + Sync>> {
            self.0.stderr()
        }
        fn native_memory(&self) -> &NativeMemory {
            self.0.native_memory()
        }
        fn resource_manager(&self) -> &ResourceManager {
            self.0.resource_manager()
        }
        fn metrics(&self) -> &VmMetrics {
            self.0.metrics()
        }
        fn file_handles(&self) -> &FileHandleManager {
            self.0.file_handles()
        }
        #[cfg(not(target_family = "wasm"))]
        fn socket_handles(&self) -> &HandleManager<i32, SocketHandle> {
            self.0.socket_handles()
        }
        fn thread_handles(&self) -> &HandleManager<u64, ThreadHandle<Self::ThreadType>> {
            self.0.thread_handles()
        }
        fn monitor_registry(&self) -> &MonitorRegistry {
            self.0.monitor_registry()
        }
        fn class_loader(&self) -> Arc<RwLock<Arc<ClassLoader>>> {
            self.0.class_loader()
        }
        fn intern_string<'a>(
            &'a self,
            thread: &'a Self::ThreadType,
            string: &'a str,
        ) -> crate::BoxFuture<'a, Result<Value>> {
            self.0.intern_string(thread, string)
        }
        fn object<'a>(
            &'a self,
            class_name: &'a str,
            descriptor: &'a str,
            parameters: &'a [Value],
        ) -> crate::BoxFuture<'a, Result<Value>> {
            self.0.object(class_name, descriptor, parameters)
        }
        fn create_thread(&self, id: u64) -> Result<Arc<Self::ThreadType>> {
            self.0.create_thread(id)
        }
    }

    #[expect(clippy::too_many_lines)]
    #[tokio::test]
    async fn test_vm_default_trait_methods_and_arc_forwarding() -> Result<()> {
        let vm: Arc<test_utils::MockVm> = test_utils::MockVm::new(JAVA_17);
        let vm_ref: &dyn VM<ThreadType = test_utils::MockThread, ModuleSystem = test_utils::MockModuleSystem> =
            &vm;

        assert!(vm_ref.finalization_enabled());
        assert!(!vm_ref.is_stdin_redirected());
        assert!(!vm_ref.is_stdout_redirected());
        assert!(!vm_ref.is_stderr_redirected());
        assert!(!vm_ref.allow_native_memory_access());
        assert!(vm_ref.class_registry().is_none());
        assert!(vm_ref.display_backend().is_none());
        assert!(vm_ref.sandbox_policy().is_none());
        assert_eq!(vm_ref.max_metaspace_bytes(), usize::MAX);
        assert!(!vm_ref.is_jit_enabled());
        assert!(vm_ref.cached_primitive_array_mirror_return(1).is_none());
        let cls = test_utils::class("java/lang/Object", &[])?;
        let gc = vm_ref.garbage_collector();
        let mirror = GcObject::try_new_instance(gc, &cls)?;
        vm_ref.cache_primitive_array_mirror(1, &mirror);
        vm_ref.release_thread_resources(1);
        assert_eq!(
            vm_ref
                .metrics()
                .total_loaded_classes
                .load(std::sync::atomic::Ordering::Relaxed),
            0
        );

        assert_eq!(
            vm.module_system().all_defined_packages(),
            Vec::<String>::new()
        );
        assert_eq!(
            vm_ref
                .class("java/lang/module/ModuleDescriptor")
                .await?
                .name(),
            "java/lang/module/ModuleDescriptor"
        );

        let default_vm = DefaultDisplayVm(vm.clone());
        assert!(default_vm.display_backend().is_none());
        assert!(!default_vm.has_display_backend());
        assert!(!default_vm.has_headful_display());
        assert!(Arc::ptr_eq(
            default_vm.garbage_collector(),
            test_utils::MockVm::garbage_collector(&vm)
        ));
        assert_eq!(default_vm.java_home(), vm.java_home());
        assert_eq!(default_vm.java_version(), vm.java_version());
        assert_eq!(default_vm.java_major_version(), vm.java_major_version());
        assert_eq!(
            default_vm.java_class_file_version(),
            vm.java_class_file_version()
        );
        assert!(std::ptr::eq(
            default_vm.string_factory(),
            vm.string_factory()
        ));
        assert!(default_vm.system_properties().is_empty());
        assert_eq!(default_vm.runtime_arguments().len(), 0);
        assert!(!default_vm.assertion_configuration().user_default());
        assert!(default_vm.next_thread_id()? > 0);
        assert!(default_vm.next_hidden_class_suffix()? > 0);
        assert!(default_vm.next_nio_fd() >= FIRST_NIO_FD);
        assert_eq!(
            default_vm.class("java/lang/Object").await?.name(),
            "java/lang/Object"
        );
        assert_eq!(
            default_vm.invoke_main(&[]).await?.expect("main"),
            Value::Int(0)
        );
        assert_eq!(default_vm.module_system().all_defined_packages().len(), 0);
        assert!(default_vm.class_path().iter().next().is_none());
        assert_eq!(default_vm.verify_mode(), VerifyMode::Remote);
        assert!(!default_vm.preview_features());
        assert!(default_vm.finalization_enabled());
        assert!(default_vm.stdin().try_lock().is_ok());
        assert!(default_vm.stdout().try_lock().is_ok());
        assert!(default_vm.stderr().try_lock().is_ok());
        assert!(!default_vm.native_memory().contains(0));
        assert!(format!("{:?}", default_vm.resource_manager()).contains("ResourceManager"));
        assert_eq!(
            default_vm
                .metrics()
                .total_loaded_classes
                .load(std::sync::atomic::Ordering::Relaxed),
            0
        );
        assert!(default_vm.file_handles().is_empty().await);
        #[cfg(not(target_family = "wasm"))]
        assert!(default_vm.socket_handles().read().await.is_empty());
        assert!(default_vm.thread_handles().read().await.is_empty());
        assert!(Arc::ptr_eq(
            &default_vm.monitor_registry().monitor(1),
            &vm.monitor_registry().monitor(1)
        ));
        assert_eq!(default_vm.class_loader().read().await.name(), "bootstrap");
        let thread = default_vm.create_thread(99)?;
        assert_eq!(thread.id(), 99);
        assert!(
            default_vm
                .intern_string(&thread, "default")
                .await?
                .is_object()
        );
        assert!(
            default_vm
                .object("java/lang/Object", "()V", &[])
                .await?
                .is_object()
        );
        Ok(())
    }
}
