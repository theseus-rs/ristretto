use super::Thread;
use crate::Error::{InternalError, UnsupportedClassFileVersion};
use crate::JavaError::UnsupportedClassVersionError;
use crate::Result;
use crate::java_object::JavaObject;
use ristretto_classfile::attributes::Attribute;
use ristretto_classfile::{FieldAccessFlags, FieldType, JAVA_PREVIEW_MINOR_VERSION, JavaStr};
use ristretto_classloader::{Class, Value};
use ristretto_macros::async_method;
use ristretto_types::{Assignable, VM as _};
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tracing::debug;

/// A cancelled initializer cannot leave other logical threads waiting forever,
/// or allow its partial side effects to replay on a later initialization attempt.
struct ClassInitializationGuard<'a> {
    class: &'a Class,
    thread_id: u64,
}

impl Drop for ClassInitializationGuard<'_> {
    fn drop(&mut self) {
        if matches!(self.class.initialization_state(),
            Ok(ristretto_classloader::InitializationState::BeingInitialized { thread_id })
                if thread_id == self.thread_id)
        {
            let _ = self
                .class
                .fail_initialization("Class initialization cancelled".to_owned());
        }
    }
}

/// Remove an in-progress Java class lookup even when loading fails or panics.
struct ClassLoadingGuard<'a> {
    loading: &'a Mutex<HashSet<(ristretto_gc::ObjectId, String)>>,
    name: Option<(ristretto_gc::ObjectId, String)>,
}

impl Drop for ClassLoadingGuard<'_> {
    fn drop(&mut self) {
        if let Some(name) = self.name.take()
            && let Ok(mut set) = self.loading.lock()
        {
            set.remove(&name);
        }
    }
}

impl Thread {
    /// Get a class and ensure it is initialized.
    ///
    /// This implements the class initialization procedure as specified in
    /// [JLS §12.4.2](https://docs.oracle.com/javase/specs/jls/se25/html/jls-12.html#jls-12.4.2):
    ///
    /// 1. If the class is already initialized, return immediately
    /// 2. If the class is in an erroneous state, throw `NoClassDefFoundError`
    /// 3. If the class is being initialized by the current thread, return (recursive initialization)
    /// 4. If the class is being initialized by another thread, wait and recheck
    /// 5. Mark the class as being initialized by the current thread
    /// 6. Initialize the direct superclass first (recursive)
    /// 7. Execute `<clinit>` for this class
    /// 8. If `<clinit>` throws, mark as Erroneous and throw `ExceptionInInitializerError`
    /// 9. Mark the class as Initialized
    ///
    /// Note: This implementation does NOT initialize interfaces as part of class initialization
    /// unless explicitly triggered per
    /// [JLS §12.4.1](https://docs.oracle.com/javase/specs/jls/se25/html/jls-12.html#jls-12.4.1).
    ///
    /// # References
    ///
    /// - [JVMS §5.5](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-5.html#jvms-5.5)
    /// - [JLS §12.4.2](https://docs.oracle.com/javase/specs/jls/se25/html/jls-12.html#jls-12.4.2)
    ///
    /// # Errors
    ///
    /// if the class cannot be loaded or initialized
    #[async_method]
    pub async fn class<S: AsRef<str> + Send>(&self, class_name: S) -> Result<Arc<Class>> {
        let class_name = class_name.as_ref();
        let java_str = JavaStr::cow_from_str(class_name);
        self.class_java_str(&java_str).await
    }

    /// Load, link, and initialize a class from a `JavaStr` reference.
    ///
    /// This is the primary class loading entry point. It accepts `&JavaStr` directly
    /// (e.g., from the constant pool) and pushes it through the entire loading chain,
    /// avoiding unnecessary string conversions.
    ///
    /// # Errors
    ///
    /// if the class cannot be loaded or initialized
    #[async_method]
    pub async fn class_java_str(&self, class_name: &JavaStr) -> Result<Arc<Class>> {
        // Load the class; the class tracks its own initialization state
        let class = self.load_and_link_class(class_name).await?;

        // Perform lazy, recursive initialization
        self.initialize_class(&class).await?;

        Ok(class)
    }

    /// Load and link a class without initializing it.
    ///
    /// This loads the class and resolves its superclass and interfaces (linking), but does not
    /// trigger initialization.
    ///
    /// # Errors
    ///
    /// if the class cannot be loaded or linked
    #[async_method]
    pub(crate) async fn load_and_link_class(&self, class_name: &JavaStr) -> Result<Arc<Class>> {
        let vm = self.vm()?;
        let class = {
            let class_loader_lock = vm.class_loader();
            let class_loader = class_loader_lock.read().await.clone();
            match self
                .load_class_with_instrumentation(&class_loader, class_name)
                .await
            {
                Ok(class) => class,
                Err(crate::Error::ClassLoaderError(
                    ristretto_classloader::Error::ClassNotFound(_),
                )) => {
                    // Per JVM spec §5.3, when a class D references class C, the JVM must
                    // use D's defining classloader to load C.  If D was loaded by a
                    // user-defined (Java) classloader, the JVM invokes loadClass() on it.
                    match self.load_class_via_java_classloader(None, class_name).await {
                        Ok(c) => c,
                        Err(e) => return Err(e),
                    }
                }
                Err(e) => return Err(e),
            }
        };

        self.link_class(class).await
    }

    /// Load a symbolic reference through the referring class's defining loader.
    #[async_method]
    pub(crate) async fn load_referenced_class(
        &self,
        caller: &Arc<Class>,
        name: &JavaStr,
    ) -> Result<Arc<Class>> {
        if caller.java_name() == name {
            return self.link_class(caller.clone()).await;
        }
        // Primitive mirrors are VM-defined and never go through Java loadClass.
        if matches!(
            name.as_bytes(),
            b"boolean"
                | b"byte"
                | b"char"
                | b"double"
                | b"float"
                | b"int"
                | b"long"
                | b"short"
                | b"void"
        ) {
            return self.load_and_link_class(name).await;
        }
        if let Some(loader) = caller.class_loader()? {
            // A custom loader may delegate outside its parent chain or reject a
            // parent definition. Honor its initiating cache and Java policy first.
            if loader.loader_type().is_none()
                && let Some(java_loader) = loader.object().await
            {
                let class = self
                    .load_class_via_java_classloader(Some(java_loader), name)
                    .await?;
                return self.link_class(class).await;
            }
            let class = match self.load_class_with_instrumentation(&loader, name).await {
                Ok(class) => class,
                Err(crate::Error::ClassLoaderError(
                    ristretto_classloader::Error::ClassNotFound(_),
                )) => {
                    // Java-defined loaders register definitions through the existing native
                    // defineClass bridge. Preserve that fallback after the defining loader.
                    self.load_class_via_java_classloader(loader.object().await, name)
                        .await?
                }
                Err(error) => return Err(error),
            };
            return self.link_class(class).await;
        }
        self.load_and_link_class(name).await
    }

    /// Synthesize and link an array from its resolved component without initialization.
    pub(crate) async fn array_class(
        &self,
        component: &Arc<Class>,
        dimensions: usize,
    ) -> Result<Arc<Class>> {
        let vm = self.vm()?;
        let loader = vm.class_loader().read().await.clone();
        let class = loader.array_class(component, dimensions).await?;
        self.link_class(class).await
    }

    /// Resolve and link an array's component without losing its defining loader.
    pub(crate) async fn array_component_class(&self, array: &Arc<Class>) -> Result<Arc<Class>> {
        let vm = self.vm()?;
        let loader = vm.class_loader().read().await.clone();
        let component = loader
            .array_component_class(array)
            .await?
            .ok_or_else(|| InternalError([array.name(), " is not an array"].concat()))?;
        self.link_class(component).await
    }

    #[expect(clippy::too_many_lines)]
    #[async_method]
    pub(super) async fn link_class(&self, class: Arc<Class>) -> Result<Arc<Class>> {
        let vm = self.vm()?;
        let class_name = class.name();
        // Check class version and preview compatibility
        let cf_major = class.class_file().version.major();
        let cf_minor = class.class_file().version.minor();
        let vm_major = vm.java_class_file_version().major();
        if cf_major > vm_major {
            return Err(UnsupportedClassFileVersion(cf_major));
        }
        if cf_minor == JAVA_PREVIEW_MINOR_VERSION
            && (!vm.preview_features() || cf_major != vm_major)
        {
            return Err(UnsupportedClassVersionError(format!(
                "preview class file version {cf_major}.{cf_minor} is not supported"
            ))
            .into());
        }

        if class.is_linked() {
            self.verify_class_if_needed(&vm, &class).await?;
            return Ok(class);
        }
        let link_start = ristretto_types::metrics::monotonic_now();

        let derivation_guard = if class.is_array() || class.is_primitive() {
            None
        } else {
            let loader_id = class
                .class_loader()?
                .as_ref()
                .map_or(0, |loader| Arc::as_ptr(loader) as usize);
            let registry = ristretto_types::ClassRegistry::for_vm(&*vm)?;
            Some(registry.begin_derivation(self.logical_thread_id(), loader_id, class_name)?)
        };

        if class.is_array() {
            // The VM synthesizes array hierarchies. Their supertypes always come from the
            // bootstrap loader, regardless of the component's defining loader or its policy.
            let loader = vm.class_loader().read().await.clone();
            let bootstrap = loader.bootstrap().await?;
            let parent = bootstrap
                .load(JavaStr::try_from_str("java/lang/Object")?)
                .await?;
            let mut interfaces = Vec::with_capacity(2);
            for name in ["java/lang/Cloneable", "java/io/Serializable"] {
                interfaces.push(bootstrap.load(JavaStr::try_from_str(name)?).await?);
            }
            class.set_parent(Some(parent))?;
            class.set_interfaces(interfaces)?;
        }

        // Link: resolve interfaces and recursively link them
        if !class.class_file().interfaces.is_empty() && class.interfaces()?.is_empty() {
            let interface_indices: Vec<u16> = class.class_file().interfaces.clone();
            let mut interfaces = Vec::with_capacity(interface_indices.len());
            for interface_index in interface_indices {
                let interface_name = class.constant_pool().try_get_class(interface_index)?;
                if interface_name == class.java_name() {
                    return Err(
                        crate::JavaError::ClassCircularityError(class_name.to_owned()).into(),
                    );
                }
                let interface_class = self.load_referenced_class(&class, interface_name).await?;
                interfaces.push(interface_class);
            }
            class.set_interfaces(interfaces)?;
        }

        // Link: resolve superclass and recursively link the entire superclass chain
        if class.parent()?.is_none() && class.name() != "java/lang/Object" {
            let super_class_index = class.class_file().super_class;
            let super_class_name = if super_class_index == 0 {
                JavaStr::try_from_str("java/lang/Object")?
            } else {
                class.constant_pool().try_get_class(super_class_index)?
            };
            if super_class_name == class.java_name() {
                return Err(crate::JavaError::ClassCircularityError(class_name.to_owned()).into());
            }
            let super_class = self.load_referenced_class(&class, super_class_name).await?;
            class.set_parent(Some(super_class))?;
        }

        // Native definition paths can install links before the interpreter sees the class.
        if let Some(parent) = class.parent()?
            && !parent.is_linked()
        {
            self.link_class(parent).await?;
        }
        for interface in class.interfaces()? {
            if !interface.is_linked() {
                self.link_class(interface).await?;
            }
        }

        class.validate_hierarchy()?;
        drop(derivation_guard);
        self.verify_class_if_needed(&vm, &class).await?;
        class.finalize_field_layout()?;
        let method_bytes: u64 = class
            .methods()
            .iter()
            .map(|m| m.code().len() as u64 + 64)
            .sum();
        let total_bytes = 256u64
            .saturating_add((class.class_file().constant_pool.len() as u64).saturating_mul(24))
            .saturating_add((class.class_file().fields.len() as u64).saturating_mul(48))
            .saturating_add(method_bytes);
        let elapsed_ns = link_start.map_or(0, |s| {
            u64::try_from(s.elapsed().as_nanos()).unwrap_or(u64::MAX)
        });
        ristretto_types::VM::metrics(&*vm).record_class_loaded(
            total_bytes,
            method_bytes,
            elapsed_ns,
        );
        if !self.debug_exempt
            && vm.jvmti_manager().has_class_events()
            && !class.is_array()
            && !class.is_primitive()
        {
            vm.jvmti_manager()
                .fire_event(&crate::jvmti::JvmtiEventData::ClassLoad {
                    thread_id: self.id,
                    class: class.clone(),
                });
            vm.jvmti_manager()
                .fire_event(&crate::jvmti::JvmtiEventData::ClassPrepare {
                    thread_id: self.id,
                    class: class.clone(),
                });
            drop(vm);
            self.service_debug_suspend_simple().await?;
        }
        Ok(class)
    }

    /// Attempt to load a class by invoking `ClassLoader.loadClass()` on the Java classloader
    /// associated with a class on the current call stack.
    ///
    /// Per [JVMS §5.3](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-5.html#jvms-5.3),
    /// when class D references class C, the JVM uses D's defining classloader to load C.  If D
    /// was loaded by a user-defined classloader, the JVM must invoke that classloader's
    /// `loadClass()` method so the classloader can locate, define, and register the class.
    ///
    /// Uses the given loader, or searches the call stack for a Java loader when no referring
    /// class was supplied. The returned mirror identifies the definition, including its loader;
    /// resolving its name again through the VM's application loader would lose that identity.
    async fn load_class_via_java_classloader(
        &self,
        java_loader: Option<Value>,
        class_name: &JavaStr,
    ) -> Result<Arc<Class>> {
        let class_name_str = class_name.to_rust_string();

        // Walk the call stack to find a Java classloader from the referencing class.
        // We must drop the frames lock before invoking any Java methods to avoid
        // deadlocks (execute() modifies frames).
        let java_classloader = java_loader.or_else(|| {
            let stack = self.stack.read();
            let mut found = None;
            for entry in stack.entries.iter().rev() {
                let frame = &entry.frame;
                let class = frame.class();
                if let Ok(Some(mirror)) = class.object()
                    && let Ok(obj) = mirror.as_object_ref()
                    && let Ok(cl) = obj.value("classLoader")
                    && !cl.is_null()
                {
                    found = Some(cl);
                    break;
                }
            }
            found
        });

        let Some(java_classloader) = java_classloader else {
            return Err(ristretto_classloader::Error::ClassNotFound(class_name_str).into());
        };

        let vm = self.vm()?;
        let registry = ristretto_types::ClassRegistry::for_vm(&*vm)?;
        let dot_name = class_name_str.replace('/', ".");
        if let Some(class) = registry.initiated_class(&java_classloader, &dot_name) {
            return ristretto_intrinsics::java::lang::class::get_class_no_init(self, &class).await;
        }
        let loader = ristretto_types::ClassRegistry::loader(self, &java_classloader).await?;
        if let Some(class) = loader.find_loaded_local(class_name).await {
            return Ok(class);
        }

        // Java loaders resolve component classes, never array descriptors. Resolve
        // the component without initializing it, then synthesize the array from
        // that definition, which may belong to a sibling of the initiating loader.
        if class_name_str.starts_with('[') {
            let Some(component) = class_name_str
                .trim_start_matches('[')
                .strip_prefix('L')
                .and_then(|name| name.strip_suffix(';'))
            else {
                // Primitive arrays are synthesized by the VM, not Java loaders.
                return Ok(loader.load(class_name).await?);
            };
            let component = JavaStr::cow_from_str(component);
            let component =
                Box::pin(self.load_class_via_java_classloader(Some(java_classloader), &component))
                    .await?;
            let component = self.link_class(component).await?;
            let dimensions = class_name_str.len() - class_name_str.trim_start_matches('[').len();
            return Ok(loader.array_class(&component, dimensions).await?);
        }

        let loader_id = match &java_classloader {
            Value::Object(Some(reference)) => reference.identity(),
            _ => return Err(InternalError("invalid Java class loader".to_string())),
        };
        let loading_key = (loader_id, class_name_str.clone());
        // Re-entrance guard: if this class is already being loaded via a Java
        // classloader on this thread, bail out to prevent infinite recursion
        // (e.g. loadClass -> findLoadedClass -> load_and_link -> loadClass …).
        {
            let mut loading = self
                .java_cl_loading
                .lock()
                .map_err(|e| InternalError(e.to_string()))?;
            if !loading.insert(loading_key.clone()) {
                return Err(ristretto_classloader::Error::ClassNotFound(class_name_str).into());
            }
        }

        let mut load_guard = ClassLoadingGuard {
            loading: &self.java_cl_loading,
            name: Some(loading_key.clone()),
        };

        let load_result = async {
            let name_value: Value = dot_name.to_object(self).await?;
            self.invoke(
                "java/lang/ClassLoader",
                "loadClass(Ljava/lang/String;)Ljava/lang/Class;",
                &[java_classloader.clone(), name_value],
            )
            .await
        }
        .await;

        // Explicitly remove the guard before proceeding; disarm the drop.
        load_guard.name.take();
        if let Ok(mut set) = self.java_cl_loading.lock() {
            set.remove(&loading_key);
        }

        let result = load_result?;
        if let Some(value) = &result
            && !value.is_null()
        {
            let class =
                ristretto_intrinsics::java::lang::class::get_class_no_init(self, value).await?;
            loader.record_initiated(&class)?;
            registry.register_initiated_class(
                vm.garbage_collector(),
                &java_classloader,
                &dot_name,
                value,
            );
            return Ok(class);
        }

        Err(ristretto_classloader::Error::ClassNotFound(class_name_str).into())
    }

    /// Initialize a class following
    /// [JLS §12.4.2](https://docs.oracle.com/javase/specs/jls/se25/html/jls-12.html#jls-12.4.2)
    /// state machine.
    ///
    /// # Static Field Initialization (JLS §12.4, JVMS §5.5)
    ///
    /// This implements the class initialization procedure where static fields are initialized:
    ///
    /// ## Initialization Order
    ///
    /// 1. **Superclass first**: The direct superclass is initialized before this class
    /// 2. **`<clinit>` execution**: Static field initializers and static blocks execute in textual order
    ///
    /// ## Compile-Time Constants (JLS §15.28)
    ///
    /// Fields with `ConstantValue` attribute (e.g., `static final int X = 42`) are initialized
    /// during the **preparation phase** (class loading), NOT here. Accessing such constants
    /// does NOT trigger class initialization.
    ///
    /// ## Key Behaviors
    ///
    /// - Uses lazy, recursive initialization
    /// - Handles circularity detection (same thread re-enters = OK, different thread = wait)
    /// - Initializes superclass before the class itself
    /// - Does NOT eagerly initialize interfaces per [JLS §12.4.1](https://docs.oracle.com/javase/specs/jls/se25/html/jls-12.html#jls-12.4.1)
    /// - Caches initialization errors permanently
    ///
    /// ## Failure Semantics
    ///
    /// If `<clinit>` throws an exception:
    /// - Static fields may be **partially initialized** (no rollback occurs)
    /// - Class is marked as **Erroneous** (Failed state)
    /// - All future accesses throw `NoClassDefFoundError`
    ///
    /// ## Instance Fields NOT Affected
    ///
    /// Instance fields are NOT initialized here. They are:
    /// - Zeroed during object allocation (`Object::new`)
    /// - Initialized by constructor (`<init>`) during object construction
    ///
    /// # Errors
    ///
    /// if the class initialization fails
    #[async_method]
    pub(crate) async fn initialize_class(&self, class: &Arc<Class>) -> Result<()> {
        self.vm()?.garbage_collector().register_heap_owner(class);
        if !self.claim_class_initialization(class).await? {
            return Ok(());
        }
        let _claim = ClassInitializationGuard {
            class,
            thread_id: self.logical_thread_id(),
        };
        let init_start = ristretto_types::metrics::monotonic_now();
        let result = self.initialize_class_contents(class).await;
        if let Err(error) = &result
            && matches!(
                class.initialization_state()?,
                ristretto_classloader::InitializationState::BeingInitialized { .. }
            )
        {
            class.fail_initialization(error.to_string())?;
        } else if result.is_ok()
            && let Ok(vm) = self.vm()
        {
            let elapsed_ns = init_start.map_or(0, |s| {
                u64::try_from(s.elapsed().as_nanos()).unwrap_or(u64::MAX)
            });
            ristretto_types::VM::metrics(&*vm).record_class_initialized(elapsed_ns);
        }
        result
    }

    /// Waits for another initializer or claims initialization for this thread.
    async fn claim_class_initialization(&self, class: &Arc<Class>) -> Result<bool> {
        use crate::JavaError::NoClassDefFoundError;
        use ristretto_classloader::InitializationAction;

        loop {
            let action = class.begin_initialization(self.logical_thread_id())?;

            // Steps 1 and 3: Already initialized or being initialized by this thread.
            if matches!(
                action,
                InitializationAction::AlreadyInitialized
                    | InitializationAction::AlreadyInitializing
            ) {
                return Ok(false);
            }
            // Step 2: Previously failed, throw NoClassDefFoundError.
            if let InitializationAction::Failed { error } = action {
                return Err(NoClassDefFoundError(error).into());
            }
            if matches!(action, InitializationAction::ShouldInitialize) {
                break;
            }

            // Step 4: Another thread is initializing, wait and recheck. The timeout
            // handles notifications sent before we started waiting.
            let _ =
                tokio::time::timeout(Duration::from_millis(10), class.wait_for_initialization())
                    .await;
        }
        Ok(true)
    }

    /// Collects superinterfaces that declare at least one non-abstract, non-static method,
    /// in JVMS §5.5 step 7 recursive depth-first, left-to-right order.
    fn collect_default_superinterfaces(
        class: &Arc<Class>,
        visited: &mut HashSet<usize>,
        result: &mut Vec<Arc<Class>>,
    ) -> Result<()> {
        for interface in class.interfaces()? {
            let ptr = Arc::as_ptr(&interface) as usize;
            if !visited.insert(ptr) {
                continue;
            }
            Self::collect_default_superinterfaces(&interface, visited, result)?;
            if interface
                .methods()
                .iter()
                .any(|method| !method.is_abstract() && !method.is_static())
            {
                result.push(interface);
            }
        }
        Ok(())
    }

    /// Initializes the superclass, default-method superinterfaces, and static fields after
    /// claiming initialization.
    async fn initialize_class_contents(&self, class: &Arc<Class>) -> Result<()> {
        // Step 7: If C is a class rather than an interface, initialize its superclass first,
        // then any superinterfaces that declare at least one non-abstract, non-static method.
        if !class.is_interface() {
            if let Some(superclass) = class.parent()?
                && let Err(error) = self.initialize_class(&superclass).await
            {
                class.fail_initialization(error.to_string())?;
                return Err(error);
            }

            let mut visited = HashSet::new();
            let mut default_interfaces = Vec::new();
            if let Err(error) =
                Self::collect_default_superinterfaces(class, &mut visited, &mut default_interfaces)
            {
                class.fail_initialization(error.to_string())?;
                return Err(error);
            }
            for interface in default_interfaces {
                if let Err(error) = self.initialize_class(&interface).await {
                    class.fail_initialization(error.to_string())?;
                    return Err(error);
                }
            }
        }

        // Prepare String constants before executing <clinit>.
        if let Err(error) = self.initialize_string_constants(class).await {
            class.fail_initialization(error.to_string())?;
            return Err(error);
        }

        // Step 8: Execute <clinit>, if present.
        if let Some(class_initializer) = class.class_initializer()
            && let Err(error) = self
                .execute(class, &class_initializer, &[] as &[Value])
                .await
        {
            return self.fail_class_initializer(class, error).await;
        }

        // Step 9: Mark the class as initialized, including classes without <clinit>.
        class.complete_initialization()?;

        // Auto-register concrete jdk.jfr.Event subclasses after <clinit> completes unless
        // excluded or marked with @jdk.jfr.Registered(false).
        if ristretto_classloader::jfr::should_auto_register_event_class(class)
            && let Ok(vm) = self.vm()
        {
            if vm.java_class_file_version().major() <= ristretto_classfile::JAVA_8.major() {
                let _ = self
                    .class("jdk/jfr/internal/EventHandlerProxyCreator")
                    .await;
            }
            if let Ok(fr_class) = self.class("jdk/jfr/FlightRecorder").await
                && let Ok(mirror) = class.to_object(self).await
            {
                let _ = self
                    .try_invoke(fr_class.name(), "register(Ljava/lang/Class;)V", &[mirror])
                    .await;
            }
        }
        Ok(())
    }

    /// Marks a failed initializer and preserves Java's throwable wrapping rules.
    async fn fail_class_initializer(&self, class: &Arc<Class>, error: crate::Error) -> Result<()> {
        use crate::JavaError::ExceptionInInitializerError;

        if matches!(
            error,
            crate::Error::Exit(_)
                | crate::Error::ContinuationYield
                | crate::Error::ContinuationPreempt { .. }
        ) {
            return Err(error);
        }

        // Step 8: <clinit> threw, so mark the class as erroneous.
        let error_msg = format!("{error:#}");
        class.fail_initialization(error_msg.clone())?;
        let crate::Error::Throwable(cause) = &error else {
            return Err(ExceptionInInitializerError(error_msg).into());
        };
        let cause_class = cause.as_object_ref()?.class().clone();
        let error_class = self.class("java/lang/Error").await?;
        // JVMS 5.5: Error subclasses propagate unchanged. Other throwables retain
        // their cause in the initialization error.
        if error_class.is_assignable_from(self, &cause_class).await? {
            return Err(error);
        }
        let wrapped = self
            .object(
                "java/lang/ExceptionInInitializerError",
                "Ljava/lang/Throwable;",
                std::slice::from_ref(cause),
            )
            .await?;
        Err(crate::Error::Throwable(wrapped))
    }

    /// Initialize String constants that have a `ConstantValue` attribute.
    ///
    /// Per JVM specification, static final fields with `ConstantValue` attributes should be
    /// initialized during the preparation phase, before `<clinit>` runs. For String constants,
    /// this means creating Java String objects from the constant pool values.
    ///
    /// # Errors
    ///
    /// if the String object cannot be created
    #[async_method]
    async fn initialize_string_constants(&self, class: &Arc<Class>) -> Result<()> {
        let constant_pool = class.constant_pool();

        for field in class.static_fields() {
            // Only process static final fields
            if !field
                .access_flags()
                .contains(FieldAccessFlags::STATIC | FieldAccessFlags::FINAL)
            {
                continue;
            }

            // Only process String fields
            let FieldType::Object(class_name) = field.field_type() else {
                continue;
            };
            if class_name != "java/lang/String" {
                continue;
            }

            // Check if the field has a ConstantValue attribute
            let constant_value_index = field.attributes().iter().find_map(|attr| {
                if let Attribute::ConstantValue {
                    constant_value_index,
                    ..
                } = attr
                {
                    Some(*constant_value_index)
                } else {
                    None
                }
            });

            let Some(constant_value_index) = constant_value_index else {
                continue;
            };

            // Get the string value from the constant pool
            let Ok(string_value) = constant_pool.try_get_string(constant_value_index) else {
                continue;
            };

            // Create a Java String object using the string pool for interning
            let vm = self.vm()?;
            let string_object = vm.string_pool().intern_java_str(self, string_value).await?;

            // Set the static field value
            class.set_static_value_unchecked(field.name(), string_object)?;
        }

        Ok(())
    }

    /// Register a class.
    ///
    /// # Errors
    ///
    /// if the class cannot be registered
    pub(crate) async fn register_class(&self, class: Arc<Class>) -> Result<()> {
        debug!("register class: {class}");
        if let Some(loader) = class.class_loader()? {
            loader.register(class).await?;
            return Ok(());
        }
        let vm = self.vm()?;
        let class_loader_lock = vm.class_loader();
        let class_loader = class_loader_lock.read().await;
        class_loader.register(class).await?;
        Ok(())
    }
}
