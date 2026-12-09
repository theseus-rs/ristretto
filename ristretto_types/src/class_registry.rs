use crate::{Result, Thread, VM};
use ahash::{AHashMap, AHashSet};
use portable_atomic::{AtomicBool, AtomicU64, Ordering};
use ristretto_classfile::{JAVA_8, JavaStr};
use ristretto_classloader::{Class, ClassLoader, ClassLoaderType, ClassPath, GcObjectWeak, Value};
use ristretto_gc::sync::RwLock;
use ristretto_gc::{GarbageCollector, GcReachabilityHook, ObjectHeader};
use std::sync::{Arc, OnceLock};
use tokio::sync::Notify;

/// Per-VM exit state and cooperative shutdown notifier.
///
/// Records exit status from `Shutdown.halt0(I)V` so embedded VMs terminate cleanly without calling
/// `std::process::exit`, and wakes threads executing synchronous JIT slow paths so they unwind
/// promptly on halt or teardown.
#[derive(Debug, Default)]
pub struct VmExitState {
    exit_code: OnceLock<i32>,
    shutting_down: AtomicBool,
    shutdown_exempt_thread: AtomicU64,
    shutdown_notify: Notify,
}

impl VmExitState {
    /// Get the exit state resource owned by this VM.
    ///
    /// # Errors
    /// Returns an error if the VM resource cannot be accessed.
    pub fn for_vm(vm: &impl VM) -> Result<Arc<Self>> {
        vm.resource_manager().get_or_init(Self::default)
    }

    /// Record the VM's exit code on first halt, signal shutdown for all threads,
    /// and return the winning exit code.
    #[must_use]
    pub fn record_exit(&self, code: i32) -> i32 {
        let exit_code = *self.exit_code.get_or_init(|| code);
        self.begin_shutdown();
        exit_code
    }

    /// Record the VM's exit code on first halt and signal shutdown for all threads
    /// except `exempt_thread_id` (the thread performing `Shutdown.halt0` while it awaits
    /// abort of all other VM threads).
    #[must_use]
    pub fn record_exit_from(&self, code: i32, exempt_thread_id: u64) -> i32 {
        let exit_code = *self.exit_code.get_or_init(|| code);
        // Publish the exempt thread before setting `shutting_down` (Release) so other threads
        // observing `shutting_down == true` (Acquire) also observe the exempt ID.
        let _ = self.shutdown_exempt_thread.compare_exchange(
            0,
            exempt_thread_id,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
        self.shutting_down.store(true, Ordering::Release);
        self.shutdown_notify.notify_waiters();
        exit_code
    }

    /// Signal that the VM is tearing down remaining (daemon or halted) threads so
    /// cooperative callers wake and unwind promptly.
    pub fn begin_shutdown(&self) {
        self.shutdown_exempt_thread.store(0, Ordering::Release);
        self.shutting_down.store(true, Ordering::Release);
        self.shutdown_notify.notify_waiters();
    }

    /// Return whether `thread_id` should unwind immediately because the VM is halting
    /// or tearing down daemon threads.
    #[must_use]
    pub fn is_shutting_down_for(&self, thread_id: u64) -> bool {
        self.shutting_down.load(Ordering::Acquire)
            && self.shutdown_exempt_thread.load(Ordering::Acquire) != thread_id
    }

    /// Wait until the VM begins shutting down for `thread_id`.
    pub async fn notified_shutdown_for(&self, thread_id: u64) {
        loop {
            let notified = self.shutdown_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.is_shutting_down_for(thread_id) {
                return;
            }
            notified.await;
        }
    }

    /// Return the recorded exit code if the VM has halted.
    #[must_use]
    pub fn exit_code(&self) -> Option<i32> {
        self.exit_code.get().copied()
    }
}

#[derive(Debug)]
struct MirrorEntry {
    mirror: GcObjectWeak,
    class: Arc<Class>,
}

#[derive(Debug)]
struct LoaderNamedPackages {
    loader: GcObjectWeak,
    packages: AHashMap<String, GcObjectWeak>,
}

/// Native metadata associated with Java class and class-loader mirrors.
///
/// Mirrors, named module packages, custom loaders, and initiated-class mappings are keyed by
/// stable `ObjectId` and hold non-rooting [`GcObjectWeak`] handles so unreachable custom
/// `ClassLoader` instances and their classes can be reclaimed by Full GC per JLS §12.7.
/// Live loaders' dependent classes, mirrors, and modules are kept alive conditionally via
/// [`GcReachabilityHook`].
#[derive(Debug, Default)]
pub struct ClassRegistry {
    mirrors: RwLock<AHashMap<ristretto_gc::ObjectId, MirrorEntry>>,
    named_packages: RwLock<AHashMap<ristretto_gc::ObjectId, LoaderNamedPackages>>,
    loaders: RwLock<AHashMap<ristretto_gc::ObjectId, Arc<ClassLoader>>>,
    initiated_classes: RwLock<AHashMap<ristretto_gc::ObjectId, InitiatingLoaderClasses>>,
    deriving: RwLock<AHashSet<(u64, usize, String)>>,
    gc_hook_registered: AtomicBool,
}

/// RAII guard removing an active class-derivation key when dropped.
#[derive(Debug)]
pub struct DerivationGuard {
    registry: Arc<ClassRegistry>,
    key: (u64, usize, String),
}

impl Drop for DerivationGuard {
    fn drop(&mut self) {
        self.registry.deriving.write().remove(&self.key);
    }
}

#[derive(Debug)]
struct InitiatingLoaderClasses {
    loader: GcObjectWeak,
    classes: AHashMap<String, GcObjectWeak>,
}

impl GcReachabilityHook for ClassRegistry {
    fn visit_young_roots(&self, visitor: &mut dyn FnMut(*mut ObjectHeader)) {
        let mut emit = |hdr: *mut ObjectHeader| {
            if !hdr.is_null() {
                visitor(hdr);
            }
        };
        {
            let loaders = self.loaders.read();
            for loader in loaders.values() {
                emit(loader.object_header_raw());
                for class in loader.loaded_classes_sync() {
                    class.visit_weak_headers(&mut emit);
                }
            }
        }
        {
            let mirrors = self.mirrors.read();
            for entry in mirrors.values() {
                emit(entry.mirror.target_header_raw());
            }
        }
        {
            let initiated = self.initiated_classes.read();
            for entry in initiated.values() {
                emit(entry.loader.target_header_raw());
                for mirror in entry.classes.values() {
                    emit(mirror.target_header_raw());
                }
            }
        }
        {
            let named = self.named_packages.read();
            for entry in named.values() {
                emit(entry.loader.target_header_raw());
                for module in entry.packages.values() {
                    emit(module.target_header_raw());
                }
            }
        }
    }

    fn trace_full_conditional(
        &self,
        is_marked: &dyn Fn(*mut ObjectHeader) -> bool,
        mark: &mut dyn FnMut(*mut ObjectHeader),
    ) -> bool {
        let mut marked_any = false;
        let mut emit = |hdr: *mut ObjectHeader| {
            if !hdr.is_null() && !is_marked(hdr) {
                mark(hdr);
                marked_any = true;
            }
        };
        {
            let loaders = self.loaders.read();
            for loader in loaders.values() {
                let loader_hdr = loader.object_header_raw();
                if !loader_hdr.is_null() && is_marked(loader_hdr) {
                    for class in loader.loaded_classes_sync() {
                        class.visit_weak_headers(&mut emit);
                    }
                }
            }
        }
        {
            let mirrors = self.mirrors.read();
            for entry in mirrors.values() {
                if let Some(loader_hdr) = entry.class.defining_loader_header_raw()
                    && is_marked(loader_hdr)
                {
                    emit(entry.mirror.target_header_raw());
                    entry.class.visit_weak_headers(&mut emit);
                }
            }
        }
        {
            let initiated = self.initiated_classes.read();
            for entry in initiated.values() {
                let loader_hdr = entry.loader.target_header_raw();
                if !loader_hdr.is_null() && is_marked(loader_hdr) {
                    for mirror in entry.classes.values() {
                        emit(mirror.target_header_raw());
                    }
                }
            }
        }
        {
            let named = self.named_packages.read();
            for entry in named.values() {
                let loader_hdr = entry.loader.target_header_raw();
                if !loader_hdr.is_null() && is_marked(loader_hdr) {
                    for module in entry.packages.values() {
                        emit(module.target_header_raw());
                    }
                }
            }
        }
        marked_any
    }

    fn on_full_unload(&self, is_live: &dyn Fn(*mut ObjectHeader) -> bool) {
        let mut dead_loaders = Vec::new();
        {
            let mut loaders = self.loaders.write();
            loaders.retain(|_, loader| {
                let hdr = loader.object_header_raw();
                if !hdr.is_null() && is_live(hdr) {
                    true
                } else {
                    dead_loaders.push(Arc::clone(loader));
                    false
                }
            });
        }
        for loader in dead_loaders {
            loader.mark_unloaded();
        }
        self.initiated_classes.write().retain(|_, entry| {
            let hdr = entry.loader.target_header_raw();
            !hdr.is_null() && is_live(hdr)
        });
        self.named_packages.write().retain(|_, entry| {
            let hdr = entry.loader.target_header_raw();
            !hdr.is_null() && is_live(hdr)
        });
        let mut dead_classes = Vec::new();
        {
            let mut mirrors = self.mirrors.write();
            mirrors.retain(|_, entry| {
                if entry.class.is_unloaded() {
                    dead_classes.push(Arc::clone(&entry.class));
                    return false;
                }
                let hdr = entry.mirror.target_header_raw();
                if !hdr.is_null() && is_live(hdr) {
                    true
                } else {
                    if entry.class.is_unloadable() {
                        dead_classes.push(Arc::clone(&entry.class));
                    }
                    false
                }
            });
        }
        for class in dead_classes {
            ristretto_gc::HeapOwner::release_heap_roots(&*class);
        }
    }
}

impl ClassRegistry {
    /// Releases mirror and static roots when their owning VM shuts down.
    /// Classes without instances must participate as well as allocation metadata owners.
    pub fn release_heap_roots(&self) {
        let classes: Vec<_> = self
            .mirrors
            .write()
            .drain()
            .map(|(_, entry)| entry.class)
            .collect();
        for class in classes {
            ristretto_gc::HeapOwner::release_heap_roots(&*class);
        }
        let loaders: Vec<_> = self
            .loaders
            .write()
            .drain()
            .map(|(_, loader)| loader)
            .collect();
        for loader in loaders {
            loader.mark_unloaded();
        }
        self.initiated_classes.write().clear();
        self.named_packages.write().clear();
    }

    /// Get the registry owned by this VM.
    ///
    /// # Errors
    /// Returns an error if the VM resource cannot be accessed.
    pub fn for_vm(vm: &impl VM) -> Result<Arc<Self>> {
        let registry = vm.resource_manager().get_or_init(Self::default)?;
        if !registry.gc_hook_registered.load(Ordering::Acquire)
            && registry
                .gc_hook_registered
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        {
            vm.garbage_collector().register_reachability_hook(&registry);
        }
        Ok(registry)
    }

    /// Record that `thread_id` is currently deriving `(loader_id, class_name)`.
    ///
    /// # Errors
    /// Returns `ClassCircularityError` if the same thread is already deriving the same class
    /// in the same loader (JVMS §5.3.5).
    pub fn begin_derivation(
        self: &Arc<Self>,
        thread_id: u64,
        loader_id: usize,
        class_name: &str,
    ) -> Result<DerivationGuard> {
        let key = (thread_id, loader_id, class_name.to_owned());
        if !self.deriving.write().insert(key.clone()) {
            return Err(crate::JavaError::ClassCircularityError(class_name.to_owned()).into());
        }
        Ok(DerivationGuard {
            registry: self.clone(),
            key,
        })
    }

    /// Associate a class with its canonical Java mirror.
    pub fn register_mirror(&self, mirror: &Value, class: Arc<Class>) {
        if let Value::Object(Some(reference)) = mirror {
            self.mirrors.write().insert(
                reference.identity(),
                MirrorEntry {
                    mirror: reference.downgrade(),
                    class,
                },
            );
        }
    }

    /// Recover the exact definition represented by a Java mirror.
    pub fn class(&self, mirror: &Value) -> Option<Arc<Class>> {
        let Value::Object(Some(reference)) = mirror else {
            return None;
        };
        self.mirrors
            .read()
            .get(&reference.identity())
            .filter(|entry| !entry.class.is_unloaded())
            .map(|entry| Arc::clone(&entry.class))
    }

    /// Return all classes that have registered canonical Java mirrors.
    #[must_use]
    pub fn all_mirrors(&self) -> Vec<Arc<Class>> {
        self.mirrors
            .read()
            .values()
            .filter(|entry| !entry.class.is_unloaded() && !entry.mirror.is_cleared())
            .map(|entry| Arc::clone(&entry.class))
            .collect()
    }

    /// Return all non-builtin custom class loaders registered with this VM.
    #[expect(
        clippy::unused_async,
        clippy::unused_async_trait_impl,
        reason = "preserves public async API while using synchronous GC-safe RwLock"
    )]
    pub async fn all_loaders(&self) -> Vec<Arc<ClassLoader>> {
        self.loaders
            .read()
            .values()
            .filter(|loader| !loader.is_unloaded())
            .cloned()
            .collect()
    }

    /// Return all classes recorded as initiated by a specific Java `ClassLoader` instance.
    #[must_use]
    pub fn initiated_classes_for(&self, loader: &Value) -> Vec<Value> {
        let Value::Object(Some(loader)) = loader else {
            return Vec::new();
        };
        let weaks: Vec<GcObjectWeak> = self
            .initiated_classes
            .read()
            .get(&loader.identity())
            .map_or_default(|entry| entry.classes.values().cloned().collect());
        weaks
            .into_iter()
            .filter_map(|mirror| mirror.upgrade().map(|obj| Value::Object(Some(obj))))
            .collect()
    }

    /// Associate a named module's packages with their defining Java loader.
    ///
    /// # Errors
    /// Returns an error if the module has no loader field.
    pub fn register_module_packages<'a>(
        &self,
        _collector: &Arc<GarbageCollector>,
        module: &Value,
        packages: impl Iterator<Item = &'a String>,
    ) -> Result<()> {
        let loader = module.as_object_ref()?.value("loader")?;
        if let (Value::Object(Some(loader)), Value::Object(Some(module))) = (loader, module) {
            let module_weak = module.downgrade();
            let mut all = self.named_packages.write();
            let entry = all
                .entry(loader.identity())
                .or_insert_with(|| LoaderNamedPackages {
                    loader: loader.downgrade(),
                    packages: AHashMap::default(),
                });
            for package in packages {
                entry
                    .packages
                    .insert(package.replace('.', "/"), module_weak.clone());
            }
        }
        Ok(())
    }

    /// Look up the module owning this runtime package without loading another class.
    pub fn package_module(&self, class: &Class, loader: &Value) -> Option<Value> {
        let Value::Object(Some(loader)) = loader else {
            return None;
        };
        let package = ClassLoader::package_from_class_name(class.name());
        let module_weak = self
            .named_packages
            .read()
            .get(&loader.identity())?
            .packages
            .get(package)
            .cloned()?;
        module_weak.upgrade().map(|obj| Value::Object(Some(obj)))
    }

    /// Find a successful resolution by initiating loader and binary class name.
    /// This only reads recorded associations; it never loads or initializes a class.
    pub fn initiated_class(&self, loader: &Value, name: &str) -> Option<Value> {
        let Value::Object(Some(loader)) = loader else {
            return None;
        };
        let mirror_weak = self
            .initiated_classes
            .read()
            .get(&loader.identity())?
            .classes
            .get(name)
            .cloned()?;
        mirror_weak.upgrade().map(|obj| Value::Object(Some(obj)))
    }

    /// Record a successful resolution using its binary class name before initialization.
    /// The initiating loader can differ from the defining loader, including a sibling.
    pub fn register_initiated_class(
        &self,
        _collector: &Arc<GarbageCollector>,
        loader: &Value,
        name: &str,
        class: &Value,
    ) {
        let (Value::Object(Some(loader)), Value::Object(Some(class))) = (loader, class) else {
            return;
        };
        let loader_id = loader.identity();
        let class_weak = class.downgrade();
        let mut guard = self.initiated_classes.write();
        let entry = guard
            .entry(loader_id)
            .or_insert_with(|| InitiatingLoaderClasses {
                loader: loader.downgrade(),
                classes: AHashMap::default(),
            });
        entry.classes.entry(name.to_string()).or_insert(class_weak);
    }

    /// Find or create the native metadata for a Java defining loader.
    ///
    /// # Errors
    /// Returns an error if the loader's parent or VM metadata cannot be read.
    pub async fn loader<T: Thread>(thread: &T, java_loader: &Value) -> Result<Arc<ClassLoader>> {
        let vm = thread.vm()?;
        let root = vm.class_loader().read().await.clone();
        if let Value::Object(Some(expected)) = java_loader
            && let Some(Value::Object(Some(actual))) = root.object().await
            && expected.ptr_eq(&actual)
        {
            return Ok(root);
        }
        let builtin_type = if java_loader.is_null() {
            Some(ClassLoaderType::Bootstrap)
        } else {
            let (holder, field) = if *vm.java_class_file_version() <= JAVA_8 {
                ("java/lang/ClassLoader", "scl")
            } else {
                ("jdk/internal/loader/ClassLoaders", "APP_LOADER")
            };
            // Do not initialize a loader while defining a class.
            let app_loader = root
                .find_loaded(JavaStr::try_from_str(holder)?)
                .await
                .and_then(|class| class.static_value(field).ok());
            matches!(
                (java_loader, app_loader),
                (Value::Object(Some(expected)), Some(Value::Object(Some(actual))))
                    if expected.ptr_eq(&actual)
            )
            .then_some(ClassLoaderType::System)
        };
        let mut current = Some(root);
        while let Some(loader) = current {
            if builtin_type.is_some() && loader.loader_type() == builtin_type {
                if !java_loader.is_null() {
                    loader.set_object(Some(java_loader.clone())).await;
                }
                return Ok(loader);
            }
            if let (Value::Object(Some(expected)), Some(Value::Object(Some(actual)))) =
                (java_loader, loader.object().await)
                && expected.ptr_eq(&actual)
            {
                return Ok(loader);
            }
            current = loader.parent().await;
        }

        let Value::Object(Some(reference)) = java_loader else {
            return Err(crate::Error::InternalError(
                "missing bootstrap class loader".to_string(),
            ));
        };
        let id = reference.identity();
        let registry = Self::for_vm(&*vm)?;
        if let Some(loader) = registry.loaders.read().get(&id).cloned()
            && !loader.is_unloaded()
        {
            return Ok(loader);
        }
        let declaration = thread
            .load_and_link_class(JavaStr::try_from_str("java/lang/ClassLoader")?)
            .await?;
        let (name, parent) = {
            let object = java_loader.as_object_ref()?;
            (
                object.class().name().to_string(),
                object.value_in_class(&declaration, "parent")?,
            )
        };
        let parent = Box::pin(Self::loader(thread, &parent)).await?;
        let loader = ClassLoader::new_custom(name, ClassPath::new(Vec::new()));
        loader.set_parent(Some(parent)).await;
        loader.set_object(Some(java_loader.clone())).await;
        // Recheck after resolving the parent; two threads can define through the same loader.
        let mut loaders = registry.loaders.write();
        if let Some(existing) = loaders.get(&id)
            && !existing.is_unloaded()
        {
            return Ok(existing.clone());
        }
        loaders.insert(id, loader.clone());
        Ok(loader)
    }
}
