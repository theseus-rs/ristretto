use crate::{Result, Thread, VM};
use ahash::{AHashMap, AHashSet};
use portable_atomic::{AtomicBool, AtomicU64, Ordering};
use ristretto_classfile::{JAVA_8, JavaStr};
use ristretto_classloader::{
    BorrowedObject, Class, ClassHeapValue, ClassLoader, ClassLoaderType, ClassPath, GcObjectWeak,
    Value,
};
use ristretto_gc::sync::{Mutex as SyncMutex, RwLock};
use ristretto_gc::{GarbageCollector, HeapRef, ObjectHeader, ObjectId};
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, OnceLock};
use tokio::sync::Notify;

/// Callback invoked during Full GC fixpoint marking to trace VM-side cached heap references
/// owned by a live unloadable class (identified by `Arc::as_ptr(&class) as usize`).
pub type ClassCacheTracer<'a> = dyn FnMut(usize, &mut dyn FnMut(*mut ObjectHeader)) + 'a;

const SHUTDOWN_NOTIFY_SHARDS: usize = 32;

/// Per-VM exit state and cooperative shutdown notifier.
///
/// Records exit status from `Shutdown.halt0(I)V` so embedded VMs terminate cleanly without calling
/// `std::process::exit`, and wakes threads executing synchronous JIT slow paths so they unwind
/// promptly on halt or teardown.
#[derive(Debug)]
pub struct VmExitState {
    exit_code: OnceLock<i32>,
    shutting_down: AtomicBool,
    shutdown_exempt_thread: AtomicU64,
    shutdown_notifies: [Notify; SHUTDOWN_NOTIFY_SHARDS],
}

impl Default for VmExitState {
    fn default() -> Self {
        Self {
            exit_code: OnceLock::new(),
            shutting_down: AtomicBool::new(false),
            shutdown_exempt_thread: AtomicU64::new(0),
            shutdown_notifies: std::array::from_fn(|_| Notify::new()),
        }
    }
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
        for shard in &self.shutdown_notifies {
            shard.notify_waiters();
        }
        exit_code
    }

    /// Signal that the VM is tearing down remaining (daemon or halted) threads so
    /// cooperative callers wake and unwind promptly.
    pub fn begin_shutdown(&self) {
        self.shutdown_exempt_thread.store(0, Ordering::Release);
        self.shutting_down.store(true, Ordering::Release);
        for shard in &self.shutdown_notifies {
            shard.notify_waiters();
        }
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
        let idx = usize::try_from(thread_id & ((SHUTDOWN_NOTIFY_SHARDS as u64) - 1)).unwrap_or(0);
        #[expect(
            clippy::indexing_slicing,
            reason = "idx is masked to 0..SHUTDOWN_NOTIFY_SHARDS"
        )]
        let shard = &self.shutdown_notifies[idx];
        loop {
            let notified = shard.notified();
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
struct LoaderPackageModules {
    loader_header: HeapRef,
    loader_weak: GcObjectWeak,
    last_traced_cycle: u64,
    packages: AHashMap<String, ClassHeapValue>,
}

#[derive(Debug)]
struct InitiatingLoaderClasses {
    loader_header: HeapRef,
    loader_weak: GcObjectWeak,
    last_traced_cycle: u64,
    classes: AHashMap<String, ClassHeapValue>,
}

#[derive(Debug)]
struct UnloadableClassEntry {
    class: Arc<Class>,
    mirror_id: Option<ObjectId>,
    mirror_header: HeapRef,
    mirror_weak: Option<GcObjectWeak>,
    last_traced_cycle: u64,
}

#[derive(Debug)]
struct UnloadableLoaderEntry {
    loader_id: ObjectId,
    loader: Arc<ClassLoader>,
    loader_header: HeapRef,
    loader_weak: GcObjectWeak,
    last_traced_cycle: u64,
    defined_classes: AHashMap<usize, UnloadableClassEntry>,
}

#[derive(Debug, Default)]
struct UnloadableRegistry {
    /// Custom unloadable loaders keyed by `Arc::as_ptr(&loader) as usize`.
    loaders: AHashMap<usize, UnloadableLoaderEntry>,
    /// Non-array weak hidden classes keyed by `Arc::as_ptr(&class) as usize`.
    weak_hidden_classes: AHashMap<usize, UnloadableClassEntry>,
    /// Arrays of weak hidden classes keyed by `Arc::as_ptr(&base_hidden_class) as usize`.
    weak_hidden_arrays: AHashMap<usize, Vec<UnloadableClassEntry>>,
    /// Fallback unloadable classes whose defining loader was not registered in `loaders`.
    orphan_classes: AHashMap<usize, UnloadableClassEntry>,
}

/// Unreachable loaders, classes, and metadata table keys collected at the end of Full GC marking
/// and reclaimed once Full GC sweep completes.
#[derive(Debug, Default)]
pub struct PendingUnload {
    /// Unreachable custom loaders `(loader_object_id, loader_arc)`.
    pub dead_loaders: Vec<(ObjectId, Arc<ClassLoader>)>,
    /// Unreachable unloadable classes `(optional_mirror_id, class_arc)`.
    pub dead_classes: Vec<(Option<ObjectId>, Arc<Class>)>,
    /// Dead `named_packages` loader object IDs to prune.
    pub dead_package_loaders: Vec<ObjectId>,
    /// Dead `initiated_classes` loader object IDs to prune.
    pub dead_initiated_loaders: Vec<ObjectId>,
}

impl PendingUnload {
    /// Returns `true` if no classes, loaders, or metadata entries are queued for unloading.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.dead_loaders.is_empty()
            && self.dead_classes.is_empty()
            && self.dead_package_loaders.is_empty()
            && self.dead_initiated_loaders.is_empty()
    }
}

/// Native metadata associated with Java class and class-loader mirrors.
///
/// Built-in loaders (`Bootstrap`, `Platform`, `System`) stay permanently rooted per JLS §12.7.
/// Custom `ClassLoader`s and weak hidden classes (JEP 371) are tracked without permanent strong GC
/// roots and participate in the collector's [`ristretto_gc::ClassUnloadingHook`] fixpoint so
/// unreachable loaders, classes, mirrors, and self-referential static fields collect cleanly.
#[derive(Debug, Default)]
pub struct ClassRegistry {
    mirrors: RwLock<AHashMap<ObjectId, Arc<Class>>>,
    named_packages: RwLock<AHashMap<ObjectId, LoaderPackageModules>>,
    loaders: RwLock<AHashMap<ObjectId, Arc<ClassLoader>>>,
    initiated_classes: RwLock<AHashMap<ObjectId, InitiatingLoaderClasses>>,
    deriving: RwLock<AHashSet<(u64, usize, String)>>,
    unloadable: RwLock<UnloadableRegistry>,
    /// Fast-path count of tracked unloadable loaders/classes/packages/initiated entries.
    unloadable_tracking_count: AtomicUsize,
    pending_unload: SyncMutex<PendingUnload>,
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

impl ClassRegistry {
    /// Releases mirror, loader, package, initiated-class, and static roots when their owning VM
    /// shuts down. Classes without instances must participate as well as allocation metadata owners.
    pub fn release_heap_roots(&self) {
        let classes: Vec<_> = {
            let mut mirrors = self.mirrors.write();
            mirrors.drain().map(|(_, class)| class).collect()
        };
        let loaders: Vec<_> = {
            let mut loaders = self.loaders.write();
            loaders.drain().map(|(_, loader)| loader).collect()
        };
        let extra_classes: Vec<_> = {
            let mut unloadable = self.unloadable.write();
            let mut extra = Vec::new();
            for (_, entry) in unloadable.loaders.drain() {
                for (_, cls) in entry.defined_classes {
                    extra.push(cls.class);
                }
            }
            for (_, cls) in unloadable.weak_hidden_classes.drain() {
                extra.push(cls.class);
            }
            for (_, arrs) in unloadable.weak_hidden_arrays.drain() {
                for arr in arrs {
                    extra.push(arr.class);
                }
            }
            for (_, cls) in unloadable.orphan_classes.drain() {
                extra.push(cls.class);
            }
            extra
        };
        self.named_packages.write().clear();
        self.initiated_classes.write().clear();
        let _ = std::mem::take(&mut *self.pending_unload.lock());
        self.unloadable_tracking_count.store(0, Ordering::Release);
        for class in classes.into_iter().chain(extra_classes) {
            ristretto_gc::HeapOwner::release_heap_roots(&*class);
        }
        for loader in loaders {
            loader.clear_for_unload();
        }
    }

    /// Get the registry owned by this VM.
    ///
    /// # Errors
    /// Returns an error if the VM resource cannot be accessed.
    #[inline]
    pub fn for_vm(vm: &impl VM) -> Result<Arc<Self>> {
        if let Some(reg) = vm.class_registry() {
            return Ok(Arc::clone(reg));
        }
        vm.resource_manager().get_or_init(Self::default)
    }

    /// Runs `f` against this VM's [`ClassRegistry`] without cloning `Arc<ClassRegistry>` when the
    /// VM caches the registry directly.
    ///
    /// # Errors
    /// Returns an error if the VM resource cannot be accessed.
    #[inline]
    pub fn with_for_vm<R>(vm: &impl VM, f: impl FnOnce(&Self) -> R) -> Result<R> {
        if let Some(reg) = vm.class_registry() {
            return Ok(f(reg));
        }
        let reg = vm.resource_manager().get_or_init(Self::default)?;
        Ok(f(&reg))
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

    /// Track an unloadable class (such as a custom-loader class or an array of a weak hidden
    /// class) even before a `java.lang.Class` mirror has been materialized, ensuring its
    /// `TypeTable` slot is reclaimed on unload.
    ///
    /// Non-array weak hidden classes are registered only once their mirror is attached in
    /// [`Self::register_mirror`] so a concurrent GC during `defineHiddenClass` cannot observe a
    /// null mirror header.
    pub fn register_unloadable_class(&self, class: Arc<Class>) {
        if !class.is_unloadable() {
            return;
        }
        if class.is_weak_hidden() && class.array_base_class().is_none() {
            return;
        }
        let class_ptr = Arc::as_ptr(&class) as usize;
        let mut unloadable = self.unloadable.write();
        if class.is_weak_hidden()
            && let Some(base) = class.array_base_class()
        {
            let base_ptr = Arc::as_ptr(base) as usize;
            let arrays = unloadable.weak_hidden_arrays.entry(base_ptr).or_default();
            if !arrays
                .iter()
                .any(|entry| Arc::as_ptr(&entry.class) as usize == class_ptr)
            {
                arrays.push(UnloadableClassEntry {
                    class,
                    mirror_id: None,
                    mirror_header: HeapRef::NULL,
                    mirror_weak: None,
                    last_traced_cycle: 0,
                });
                if let Some(base_entry) = unloadable.weak_hidden_classes.get_mut(&base_ptr) {
                    base_entry.last_traced_cycle = 0;
                }
                self.unloadable_tracking_count
                    .fetch_add(1, Ordering::Release);
            }
            return;
        }
        if let Ok(Some(loader)) = class.class_loader() {
            let loader_ptr = Arc::as_ptr(&loader) as usize;
            if let Some(loader_entry) = unloadable.loaders.get_mut(&loader_ptr) {
                loader_entry
                    .defined_classes
                    .entry(class_ptr)
                    .or_insert_with(|| {
                        self.unloadable_tracking_count
                            .fetch_add(1, Ordering::Release);
                        UnloadableClassEntry {
                            class,
                            mirror_id: None,
                            mirror_header: HeapRef::NULL,
                            mirror_weak: None,
                            last_traced_cycle: 0,
                        }
                    });
                loader_entry.last_traced_cycle = 0;
            }
        }
    }

    /// Associate a class with its canonical Java mirror.
    pub fn register_mirror(&self, mirror: &Value, class: Arc<Class>) {
        let Value::Object(Some(reference)) = mirror else {
            return;
        };
        let id = reference.identity();
        if !class.is_primitive()
            && class.is_linked()
            && let Some(gc) = reference.collector().upgrade()
            && let Ok(tid) = class.gc_type_id(&gc)
            && tid >= ristretto_gc::FIRST_DYNAMIC_TYPE_ID
        {
            reference.set_mirror_target_type_id(tid);
        }
        if !class.is_unloadable() {
            self.mirrors.write().insert(id, class);
            return;
        }
        // Create weak handle and execute SATB shade OUTSIDE all registry locks to preserve the
        // lock ordering invariant with `GarbageCollector::reference_lock`.
        let mirror_header = reference.heap_ref();
        if let Some(gc) = reference.collector().upgrade() {
            gc.shade_flat_header(mirror_header.0);
            class.sync_type_table_mirrors(&gc);
        }
        let mirror_weak = reference.downgrade();
        self.mirrors.write().insert(id, class.clone());
        self.insert_unloadable_mirror(class, id, mirror_header, mirror_weak);
    }

    fn insert_unloadable_mirror(
        &self,
        class: Arc<Class>,
        id: ObjectId,
        mirror_header: HeapRef,
        mirror_weak: GcObjectWeak,
    ) {
        let class_ptr = Arc::as_ptr(&class) as usize;
        let is_weak_hidden = class.is_weak_hidden();
        let array_base_ptr = class
            .array_base_class()
            .map(|base| Arc::as_ptr(base) as usize);
        let defining_loader_ptr = if is_weak_hidden {
            None
        } else {
            class
                .class_loader()
                .ok()
                .flatten()
                .map(|loader| Arc::as_ptr(&loader) as usize)
        };
        let entry = UnloadableClassEntry {
            class,
            mirror_id: Some(id),
            mirror_header,
            mirror_weak: Some(mirror_weak),
            last_traced_cycle: 0,
        };
        let mut unloadable = self.unloadable.write();
        if is_weak_hidden {
            if let Some(base_ptr) = array_base_ptr {
                let arrays = unloadable.weak_hidden_arrays.entry(base_ptr).or_default();
                if let Some(existing) = arrays
                    .iter_mut()
                    .find(|item| Arc::as_ptr(&item.class) as usize == class_ptr)
                {
                    *existing = entry;
                } else {
                    arrays.push(entry);
                    self.unloadable_tracking_count
                        .fetch_add(1, Ordering::Release);
                }
                if let Some(base_entry) = unloadable.weak_hidden_classes.get_mut(&base_ptr) {
                    base_entry.last_traced_cycle = 0;
                }
            } else if unloadable
                .weak_hidden_classes
                .insert(class_ptr, entry)
                .is_none()
            {
                self.unloadable_tracking_count
                    .fetch_add(1, Ordering::Release);
            }
            return;
        }

        if let Some(loader_ptr) = defining_loader_ptr
            && let Some(loader_entry) = unloadable.loaders.get_mut(&loader_ptr)
        {
            loader_entry.last_traced_cycle = 0;
            if loader_entry
                .defined_classes
                .insert(class_ptr, entry)
                .is_none()
            {
                self.unloadable_tracking_count
                    .fetch_add(1, Ordering::Release);
            }
            return;
        }

        if unloadable.orphan_classes.insert(class_ptr, entry).is_none() {
            self.unloadable_tracking_count
                .fetch_add(1, Ordering::Release);
        }
    }

    /// Recover the exact definition represented by a Java mirror.
    pub fn class(&self, mirror: &Value) -> Option<Arc<Class>> {
        let Value::Object(Some(reference)) = mirror else {
            return None;
        };
        self.mirrors.read().get(&(reference.identity())).cloned()
    }

    /// Recover the exact definition represented by a Java mirror's object identity without
    /// constructing an owning [`Value`].
    #[must_use]
    pub fn class_by_identity(&self, identity: ObjectId) -> Option<Arc<Class>> {
        self.mirrors.read().get(&identity).cloned()
    }

    /// Return all classes that have registered canonical Java mirrors.
    #[must_use]
    pub fn all_mirrors(&self) -> Vec<Arc<Class>> {
        self.mirrors.read().values().cloned().collect()
    }

    /// Return all non-builtin custom class loaders registered with this VM.
    #[must_use]
    pub fn all_loaders(&self) -> Vec<Arc<ClassLoader>> {
        self.loaders.read().values().cloned().collect()
    }

    /// Return all classes recorded as initiated by a specific Java `ClassLoader` instance.
    #[must_use]
    pub fn initiated_classes_for(&self, loader: &Value) -> Vec<Value> {
        let Value::Object(Some(loader)) = loader else {
            return Vec::new();
        };
        let entries: Vec<ClassHeapValue> = self
            .initiated_classes
            .read()
            .get(&loader.identity())
            .map_or_default(|entry| entry.classes.values().cloned().collect());
        entries
            .into_iter()
            .filter_map(|val| val.to_value())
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
        if let (Value::Object(Some(loader)), Value::Object(Some(module_obj))) = (loader, module) {
            let loader_id = loader.identity();
            let loader_header = loader.heap_ref();
            if let Some(gc) = loader.collector().upgrade() {
                gc.shade_flat_header(loader_header.0);
            }
            let loader_weak = loader.downgrade();
            let module_val = ClassHeapValue::unrooted(Value::Object(Some(module_obj.clone())));
            let package_names: Vec<String> = packages.map(|p| p.replace('.', "/")).collect();
            let mut overwritten = Vec::new();
            {
                let mut all = self.named_packages.write();
                let is_new = !all.contains_key(&loader_id);
                let entry = all
                    .entry(loader_id)
                    .or_insert_with(|| LoaderPackageModules {
                        loader_header,
                        loader_weak,
                        last_traced_cycle: 0,
                        packages: AHashMap::default(),
                    });
                entry.last_traced_cycle = 0;
                for package in package_names {
                    if let Some(old) = entry.packages.insert(package, module_val.clone()) {
                        overwritten.push(old);
                    }
                }
                if is_new {
                    self.unloadable_tracking_count
                        .fetch_add(1, Ordering::Release);
                }
            }
            for old in overwritten {
                old.fire_overwrite_barrier();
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
        let entry = self
            .named_packages
            .read()
            .get(&loader.identity())?
            .packages
            .get(package)
            .cloned()?;
        entry.to_value()
    }

    /// Find a successful resolution by initiating loader and binary class name.
    /// This only reads recorded associations; it never loads or initializes a class.
    pub fn initiated_class(&self, loader: &Value, name: &str) -> Option<Value> {
        let Value::Object(Some(loader)) = loader else {
            return None;
        };
        self.initiated_class_by_id(loader.identity(), name)
    }

    /// Synchronously find a successful resolution by initiating loader `ObjectId` and binary name.
    #[inline]
    pub fn initiated_class_by_id(&self, loader_id: ObjectId, name: &str) -> Option<Value> {
        let entry = self
            .initiated_classes
            .read()
            .get(&loader_id)?
            .classes
            .get(name)
            .cloned()?;
        entry.to_value()
    }

    /// Synchronously resolves the [`ClassLoader`] associated with `java_loader` (`None` for the
    /// bootstrap loader) if already registered, returning `None` when async initialization is
    /// required.
    #[inline]
    pub fn try_loader_sync<V: VM>(
        vm: &V,
        java_loader: Option<BorrowedObject<'_>>,
    ) -> Option<Arc<ClassLoader>> {
        let root = vm.class_loader().try_read().ok()?.clone();
        if let Some(borrowed) = java_loader {
            let target_hdr = borrowed.header_ptr();
            let mut current = Some(root);
            while let Some(loader) = current {
                if loader.object_header_sync() == Some(target_hdr) {
                    return Some(loader);
                }
                current = loader.parent_sync();
            }
            let registry = Self::for_vm(vm).ok()?;
            return registry.loaders.read().get(&borrowed.identity()).cloned();
        }
        let mut current = Some(root);
        while let Some(loader) = current {
            if loader.loader_type() == Some(ClassLoaderType::Bootstrap) {
                return Some(loader);
            }
            current = loader.parent_sync();
        }
        None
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
        let loader_header = loader.heap_ref();
        if let Some(gc) = loader.collector().upgrade() {
            gc.shade_flat_header(loader_header.0);
        }
        let loader_weak = loader.downgrade();
        let class_val = ClassHeapValue::unrooted(Value::Object(Some(class.clone())));

        let mut map = self.initiated_classes.write();
        let is_new = !map.contains_key(&loader_id);
        let entry = map
            .entry(loader_id)
            .or_insert_with(|| InitiatingLoaderClasses {
                loader_header,
                loader_weak,
                last_traced_cycle: 0,
                classes: AHashMap::default(),
            });
        entry.last_traced_cycle = 0;
        entry
            .classes
            .entry(name.to_string())
            .or_insert_with(|| class_val);
        if is_new {
            self.unloadable_tracking_count
                .fetch_add(1, Ordering::Release);
        }
    }

    /// Traces all unrooted class/loader/package/initiated references conservatively during a
    /// Young GC so young objects referenced from live unloadable metadata survive minor cycles.
    ///
    /// Runs inside the GC class-unloading hook and reads weak targets lock-free.
    pub fn trace_all_for_young(&self, visit: &mut dyn FnMut(*mut ObjectHeader)) {
        if self.unloadable_tracking_count.load(Ordering::Acquire) == 0 {
            return;
        }
        {
            let unloadable = self.unloadable.read();
            for loader_entry in unloadable.loaders.values() {
                if !loader_entry.loader_weak.target_header_raw().is_null()
                    && !loader_entry.loader_header.is_null()
                {
                    visit(loader_entry.loader_header.0);
                }
                for cls_entry in loader_entry.defined_classes.values() {
                    if !cls_entry.mirror_header.is_null()
                        && !cls_entry
                            .mirror_weak
                            .as_ref()
                            .is_some_and(|weak| weak.target_header_raw().is_null())
                    {
                        visit(cls_entry.mirror_header.0);
                    }
                    cls_entry.class.visit_unloadable_heap_refs(visit);
                }
            }
            for cls_entry in unloadable.weak_hidden_classes.values() {
                if !cls_entry.mirror_header.is_null()
                    && !cls_entry
                        .mirror_weak
                        .as_ref()
                        .is_some_and(|weak| weak.target_header_raw().is_null())
                {
                    visit(cls_entry.mirror_header.0);
                }
                cls_entry.class.visit_unloadable_heap_refs(visit);
            }
            for arrays in unloadable.weak_hidden_arrays.values() {
                for arr_entry in arrays {
                    if !arr_entry.mirror_header.is_null()
                        && !arr_entry
                            .mirror_weak
                            .as_ref()
                            .is_some_and(|weak| weak.target_header_raw().is_null())
                    {
                        visit(arr_entry.mirror_header.0);
                    }
                    arr_entry.class.visit_unloadable_heap_refs(visit);
                }
            }
            for cls_entry in unloadable.orphan_classes.values() {
                if !cls_entry.mirror_header.is_null()
                    && !cls_entry
                        .mirror_weak
                        .as_ref()
                        .is_some_and(|weak| weak.target_header_raw().is_null())
                {
                    visit(cls_entry.mirror_header.0);
                }
                cls_entry.class.visit_unloadable_heap_refs(visit);
            }
        }
        for entry in self.named_packages.read().values() {
            if !entry.loader_weak.target_header_raw().is_null() && !entry.loader_header.is_null() {
                visit(entry.loader_header.0);
            }
            for pkg in entry.packages.values() {
                let h = pkg.raw_header();
                if !h.is_null() {
                    visit(h);
                }
            }
        }
        for entry in self.initiated_classes.read().values() {
            if !entry.loader_weak.target_header_raw().is_null() && !entry.loader_header.is_null() {
                visit(entry.loader_header.0);
            }
            for cls in entry.classes.values() {
                let h = cls.raw_header();
                if !h.is_null() {
                    visit(h);
                }
            }
        }
    }

    /// Runs one pass of the Full GC class-unloading reachability fixpoint (JLS §12.7 / JEP 371).
    ///
    /// Traces a live unloadable class entry's heap references (static fields, protection domain,
    /// signers, CP patches) and VM-side resolved caches once per Full GC cycle.
    fn trace_class_entry_refs(
        class_ptr: usize,
        entry: &mut UnloadableClassEntry,
        cycle_id: u64,
        mark: &mut dyn FnMut(*mut ObjectHeader) -> bool,
        trace_vm_caches_for_class: &mut ClassCacheTracer<'_>,
    ) -> bool {
        if entry.last_traced_cycle == cycle_id {
            return false;
        }
        entry.last_traced_cycle = cycle_id;
        let mut progressed = false;
        entry.class.visit_unloadable_heap_refs(&mut |h| {
            progressed |= mark(h);
        });
        trace_vm_caches_for_class(class_ptr, &mut |h| {
            progressed |= mark(h);
        });
        progressed
    }

    /// Full GC fixpoint tracing step upholding JLS §12.7 and JEP 371 reachability invariants.
    ///
    /// Returns `true` if at least one previously unmarked object was shaded via `mark`.
    #[expect(
        clippy::too_many_lines,
        reason = "implements the complete JLS §12.7 and JEP 371 reachability fixpoint across custom loaders, weak hidden classes, packages, and initiated classes"
    )]
    pub fn trace_marked_full(
        &self,
        cycle_id: u64,
        is_marked: &dyn Fn(*mut ObjectHeader) -> bool,
        mark: &mut dyn FnMut(*mut ObjectHeader) -> bool,
        trace_vm_caches_for_class: &mut ClassCacheTracer<'_>,
    ) -> bool {
        if self.unloadable_tracking_count.load(Ordering::Acquire) == 0 {
            return false;
        }
        let mut progressed = false;
        {
            let mut unloadable = self.unloadable.write();
            // 1. Custom ClassLoaders and their non-weak-hidden defined classes.
            for loader_entry in unloadable.loaders.values_mut() {
                let mut loader_marked = !loader_entry.loader_header.is_null()
                    && is_marked(loader_entry.loader_header.0);
                if !loader_marked {
                    let any_defined_marked =
                        loader_entry.defined_classes.values().any(|cls_entry| {
                            !cls_entry.mirror_header.is_null()
                                && is_marked(cls_entry.mirror_header.0)
                        });
                    if any_defined_marked && !loader_entry.loader_header.is_null() {
                        progressed |= mark(loader_entry.loader_header.0);
                        loader_marked = true;
                    }
                }
                if loader_marked && loader_entry.last_traced_cycle != cycle_id {
                    loader_entry.last_traced_cycle = cycle_id;
                    for (&class_ptr, cls_entry) in &mut loader_entry.defined_classes {
                        if !cls_entry.mirror_header.is_null() {
                            progressed |= mark(cls_entry.mirror_header.0);
                        }
                        progressed |= Self::trace_class_entry_refs(
                            class_ptr,
                            cls_entry,
                            cycle_id,
                            mark,
                            trace_vm_caches_for_class,
                        );
                    }
                }
            }

            // 2. Weak hidden classes (JEP 371) and their array classes.
            let weak_keys: Vec<usize> = unloadable.weak_hidden_classes.keys().copied().collect();
            for base_ptr in weak_keys {
                let mut base_marked =
                    unloadable
                        .weak_hidden_classes
                        .get(&base_ptr)
                        .is_some_and(|entry| {
                            !entry.mirror_header.is_null() && is_marked(entry.mirror_header.0)
                        });
                if !base_marked
                    && let Some(arrays) = unloadable.weak_hidden_arrays.get(&base_ptr)
                    && arrays
                        .iter()
                        .any(|a| !a.mirror_header.is_null() && is_marked(a.mirror_header.0))
                    && let Some(base_entry) = unloadable.weak_hidden_classes.get(&base_ptr)
                    && !base_entry.mirror_header.is_null()
                {
                    progressed |= mark(base_entry.mirror_header.0);
                    base_marked = true;
                }
                if base_marked
                    && let Some(base_entry) = unloadable.weak_hidden_classes.get_mut(&base_ptr)
                    && base_entry.last_traced_cycle != cycle_id
                {
                    progressed |= Self::trace_class_entry_refs(
                        base_ptr,
                        base_entry,
                        cycle_id,
                        mark,
                        trace_vm_caches_for_class,
                    );
                    if let Some(arrays) = unloadable.weak_hidden_arrays.get_mut(&base_ptr) {
                        for arr_entry in arrays.iter_mut() {
                            if !arr_entry.mirror_header.is_null() {
                                progressed |= mark(arr_entry.mirror_header.0);
                            }
                            let arr_ptr = Arc::as_ptr(&arr_entry.class) as usize;
                            progressed |= Self::trace_class_entry_refs(
                                arr_ptr,
                                arr_entry,
                                cycle_id,
                                mark,
                                trace_vm_caches_for_class,
                            );
                        }
                    }
                }
            }

            // 3. Fallback orphan unloadable classes.
            for (&class_ptr, cls_entry) in &mut unloadable.orphan_classes {
                if !cls_entry.mirror_header.is_null() && is_marked(cls_entry.mirror_header.0) {
                    progressed |= Self::trace_class_entry_refs(
                        class_ptr,
                        cls_entry,
                        cycle_id,
                        mark,
                        trace_vm_caches_for_class,
                    );
                }
            }
        }

        // 4. Named module packages per loader.
        for entry in self.named_packages.write().values_mut() {
            if !entry.loader_header.is_null()
                && is_marked(entry.loader_header.0)
                && entry.last_traced_cycle != cycle_id
            {
                entry.last_traced_cycle = cycle_id;
                for pkg in entry.packages.values() {
                    let h = pkg.raw_header();
                    if !h.is_null() && mark(h) {
                        progressed = true;
                    }
                }
            }
        }

        // 5. Initiated class mirrors per loader.
        for entry in self.initiated_classes.write().values_mut() {
            if !entry.loader_header.is_null()
                && is_marked(entry.loader_header.0)
                && entry.last_traced_cycle != cycle_id
            {
                entry.last_traced_cycle = cycle_id;
                for cls in entry.classes.values() {
                    let h = cls.raw_header();
                    if !h.is_null() && mark(h) {
                        progressed = true;
                    }
                }
            }
        }

        progressed
    }

    /// Identifies all unreachable custom loaders, weak hidden classes, and loader-scoped metadata
    /// at the close of Full GC marking and detaches them into [`PendingUnload`] so no dangling
    /// `ObjectHeader*` pointers survive into Sweep.
    pub fn on_full_mark_complete(
        &self,
        _cycle_id: u64,
        is_marked: &dyn Fn(*mut ObjectHeader) -> bool,
    ) {
        if self.unloadable_tracking_count.load(Ordering::Acquire) == 0 {
            return;
        }
        let mut pending = self.pending_unload.lock();
        {
            let mut unloadable = self.unloadable.write();

            // 1. Reap dead custom ClassLoaders and all classes they defined.
            let dead_loader_ptrs: Vec<usize> = unloadable
                .loaders
                .iter()
                .filter_map(|(&ptr, entry)| {
                    let alive = !entry.loader_header.is_null() && is_marked(entry.loader_header.0);
                    (!alive).then_some(ptr)
                })
                .collect();
            for ptr in dead_loader_ptrs {
                if let Some(entry) = unloadable.loaders.remove(&ptr) {
                    let removed = 1 + entry.defined_classes.len();
                    pending.dead_loaders.push((entry.loader_id, entry.loader));
                    for (_, cls_entry) in entry.defined_classes {
                        pending
                            .dead_classes
                            .push((cls_entry.mirror_id, cls_entry.class));
                    }
                    self.unloadable_tracking_count
                        .fetch_sub(removed, Ordering::Release);
                }
            }

            // 2. Reap dead weak hidden classes and their array classes.
            let dead_hidden_ptrs: Vec<usize> = unloadable
                .weak_hidden_classes
                .iter()
                .filter_map(|(&ptr, entry)| {
                    let alive = !entry.mirror_header.is_null() && is_marked(entry.mirror_header.0);
                    (!alive).then_some(ptr)
                })
                .collect();
            for ptr in dead_hidden_ptrs {
                if let Some(entry) = unloadable.weak_hidden_classes.remove(&ptr) {
                    let mut removed = 1usize;
                    pending.dead_classes.push((entry.mirror_id, entry.class));
                    if let Some(arrays) = unloadable.weak_hidden_arrays.remove(&ptr) {
                        removed += arrays.len();
                        for arr_entry in arrays {
                            pending
                                .dead_classes
                                .push((arr_entry.mirror_id, arr_entry.class));
                        }
                    }
                    self.unloadable_tracking_count
                        .fetch_sub(removed, Ordering::Release);
                }
            }

            // 3. Reap dead orphan unloadable classes.
            let dead_orphan_ptrs: Vec<usize> = unloadable
                .orphan_classes
                .iter()
                .filter_map(|(&ptr, entry)| {
                    let dead = !entry.mirror_header.is_null() && !is_marked(entry.mirror_header.0);
                    dead.then_some(ptr)
                })
                .collect();
            for ptr in dead_orphan_ptrs {
                if let Some(entry) = unloadable.orphan_classes.remove(&ptr) {
                    pending.dead_classes.push((entry.mirror_id, entry.class));
                    self.unloadable_tracking_count
                        .fetch_sub(1, Ordering::Release);
                }
            }
        }

        self.reap_dead_loader_scoped_maps(&mut pending, is_marked);
    }

    fn reap_dead_loader_scoped_maps(
        &self,
        pending: &mut PendingUnload,
        is_marked: &dyn Fn(*mut ObjectHeader) -> bool,
    ) {
        // 4. Collect dead `named_packages` loader entries.
        {
            let mut pkgs = self.named_packages.write();
            let dead_pkg_ids: Vec<ObjectId> = pkgs
                .iter()
                .filter_map(|(&id, entry)| {
                    let alive = !entry.loader_header.is_null() && is_marked(entry.loader_header.0);
                    (!alive).then_some(id)
                })
                .collect();
            for id in dead_pkg_ids {
                if pkgs.remove(&id).is_some() {
                    pending.dead_package_loaders.push(id);
                    self.unloadable_tracking_count
                        .fetch_sub(1, Ordering::Release);
                }
            }
        }

        // 5. Collect dead `initiated_classes` loader entries.
        {
            let mut init = self.initiated_classes.write();
            let dead_init_ids: Vec<ObjectId> = init
                .iter()
                .filter_map(|(&id, entry)| {
                    let alive = !entry.loader_header.is_null() && is_marked(entry.loader_header.0);
                    (!alive).then_some(id)
                })
                .collect();
            for id in dead_init_ids {
                if init.remove(&id).is_some() {
                    pending.dead_initiated_loaders.push(id);
                    self.unloadable_tracking_count
                        .fetch_sub(1, Ordering::Release);
                }
            }
        }
    }

    /// Takes the queued [`PendingUnload`] entries for post-sweep reclamation and prunes their
    /// `mirrors`, `loaders`, and surviving weak-class caches.
    #[must_use]
    pub fn take_and_prune_pending_unload(&self) -> PendingUnload {
        let pending = std::mem::take(&mut *self.pending_unload.lock());
        if pending.is_empty() {
            return pending;
        }
        if !pending.dead_classes.is_empty() {
            let mut mirrors = self.mirrors.write();
            for (mirror_id, _) in &pending.dead_classes {
                if let Some(id) = mirror_id {
                    mirrors.remove(id);
                }
            }
        }
        if !pending.dead_loaders.is_empty() {
            let mut loaders = self.loaders.write();
            for (loader_id, _) in &pending.dead_loaders {
                loaders.remove(loader_id);
            }
        }
        // Prune dead weak-hidden array caches and loading-constraint entries on surviving loaders.
        let surviving_loaders: Vec<Arc<ClassLoader>> =
            self.loaders.read().values().cloned().collect();
        for loader in surviving_loaders {
            loader.prune_weak_classes();
        }
        pending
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
        let cached_loader = registry.loaders.read().get(&id).cloned();
        if let Some(loader) = cached_loader {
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

        // Construct the custom loader, link its parent/object, and allocate its weak witness
        // OUTSIDE all `ClassRegistry` locks to uphold lock-ordering with `reference_lock`.
        let loader = ClassLoader::new_custom(name, ClassPath::new(Vec::new()));
        loader.set_parent(Some(parent)).await;
        loader.set_object(Some(java_loader.clone())).await;
        let loader_header = reference.heap_ref();
        if let Some(gc) = reference.collector().upgrade() {
            gc.shade_flat_header(loader_header.0);
        }
        let loader_weak = reference.downgrade();

        Ok(registry.insert_custom_loader(id, loader, loader_header, loader_weak))
    }

    fn insert_custom_loader(
        &self,
        id: ObjectId,
        loader: Arc<ClassLoader>,
        loader_header: HeapRef,
        loader_weak: GcObjectWeak,
    ) -> Arc<ClassLoader> {
        // Recheck after resolving the parent; two threads can define through the same loader.
        {
            let mut loaders = self.loaders.write();
            if let Some(existing) = loaders.get(&id) {
                return existing.clone();
            }
            loaders.insert(id, loader.clone());
        }
        let loader_ptr = Arc::as_ptr(&loader) as usize;
        let mut unloadable = self.unloadable.write();
        if unloadable
            .loaders
            .insert(
                loader_ptr,
                UnloadableLoaderEntry {
                    loader_id: id,
                    loader: loader.clone(),
                    loader_header,
                    loader_weak,
                    last_traced_cycle: 0,
                    defined_classes: AHashMap::default(),
                },
            )
            .is_none()
        {
            self.unloadable_tracking_count
                .fetch_add(1, Ordering::Release);
        }
        loader
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classfile::{ClassFile, ConstantPool};
    use ristretto_classloader::Object;
    use ristretto_gc::GarbageCollector;
    use std::collections::HashSet;

    fn make_class_file(name: &str) -> ristretto_classfile::Result<ClassFile<'static>> {
        let mut constant_pool = ConstantPool::new();
        let this_class = constant_pool.add_class(name)?;
        Ok(ClassFile {
            constant_pool,
            this_class,
            ..Default::default()
        })
    }

    fn alloc_obj(gc: &Arc<GarbageCollector>, class: &Arc<Class>) -> Result<Value> {
        let object = Object::new_in(gc, class.clone())?;
        Ok(Value::try_from_object(gc, object)?)
    }

    #[expect(
        clippy::too_many_lines,
        reason = "exercises all 5 unloading categories across one GC lifecycle"
    )]
    #[tokio::test]
    async fn test_class_registry_unloading_tracing_and_reaping_all_categories() -> Result<()> {
        let gc = GarbageCollector::new();
        let registry = ClassRegistry::default();

        // Empty fast paths.
        let mut seen = Vec::new();
        registry.trace_all_for_young(&mut |h| seen.push(h));
        assert_eq!(seen, Vec::new());
        assert!(!registry.trace_marked_full(1, &|_| true, &mut |_| true, &mut |_, _| {}));
        registry.on_full_mark_complete(1, &|_| false);
        assert!(registry.take_and_prune_pending_unload().is_empty());

        let base_class = Class::from(None, make_class_file("java/lang/Object")?)?;
        let non_unloadable_mirror = alloc_obj(&gc, &base_class)?;
        registry.register_unloadable_class(base_class.clone());
        registry.register_mirror(&non_unloadable_mirror, base_class.clone());
        assert!(registry.class(&non_unloadable_mirror).is_some());
        assert!(registry.class(&Value::Object(None)).is_none());

        // 1. Custom loader + defined class + mirror.
        let custom_loader = ClassLoader::new_custom("custom", ClassPath::new(Vec::new()));
        let loader_val = alloc_obj(&gc, &base_class)?;
        let Value::Object(Some(loader_ref)) = &loader_val else {
            panic!("expected loader object");
        };
        let loader_id = loader_ref.identity();
        let loader_hdr = loader_ref.heap_ref();
        let loader_weak = loader_ref.downgrade();
        let inserted_loader = registry.insert_custom_loader(
            loader_id,
            custom_loader.clone(),
            loader_hdr,
            loader_weak,
        );
        assert!(Arc::ptr_eq(&inserted_loader, &custom_loader));
        assert_eq!(registry.all_loaders().len(), 1);

        let defined_class = Class::from(
            Some(Arc::downgrade(&custom_loader)),
            make_class_file("custom/Defined")?,
        )?;
        registry.register_unloadable_class(defined_class.clone());
        let defined_mirror = alloc_obj(&gc, &base_class)?;
        registry.register_mirror(&defined_mirror, defined_class.clone());

        // 2. Weak hidden class + weak hidden array class.
        let hidden_class = Class::from_hidden(
            Some(Arc::downgrade(&custom_loader)),
            make_class_file("custom/Hidden")?,
            1,
        )?;
        // Non-array weak hidden is deferred until mirror registration.
        registry.register_unloadable_class(hidden_class.clone());
        let hidden_mirror = alloc_obj(&gc, &base_class)?;
        registry.register_mirror(&hidden_mirror, hidden_class.clone());

        let hidden_array = custom_loader.array_class(&hidden_class, 1).await?;
        registry.register_unloadable_class(hidden_array.clone());
        let hidden_array_mirror = alloc_obj(&gc, &base_class)?;
        registry.register_mirror(&hidden_array_mirror, hidden_array);

        // 3. Orphan unloadable class (custom loader not registered in `unloadable.loaders`).
        let orphan_loader = ClassLoader::new_custom("orphan", ClassPath::new(Vec::new()));
        let orphan_class = Class::from(
            Some(Arc::downgrade(&orphan_loader)),
            make_class_file("orphan/Cls")?,
        )?;
        let orphan_mirror = alloc_obj(&gc, &base_class)?;
        registry.register_mirror(&orphan_mirror, orphan_class);

        // 4. Named module packages + 5. Initiated classes on custom loader.
        let mut module_cf = make_class_file("java/lang/Module")?;
        let loader_name_idx = module_cf.constant_pool.add_utf8("loader")?;
        let loader_desc_idx = module_cf.constant_pool.add_utf8("Ljava/lang/Object;")?;
        module_cf.fields.push(ristretto_classfile::Field {
            access_flags: ristretto_classfile::FieldAccessFlags::PRIVATE,
            name_index: loader_name_idx,
            descriptor_index: loader_desc_idx,
            field_type: ristretto_classfile::FieldType::Object(
                ristretto_classfile::JavaString::from("java/lang/Object"),
            ),
            attributes: Vec::new(),
        });
        let module_class = Class::from(None, module_cf)?;
        let module_val = alloc_obj(&gc, &module_class)?;
        module_val
            .as_object_mut()?
            .set_value("loader", loader_val.clone())?;
        let packages = [String::from("custom")];
        registry.register_module_packages(&gc, &module_val, packages.iter())?;
        assert!(
            registry
                .package_module(&defined_class, &loader_val)
                .is_some()
        );
        registry.register_initiated_class(&gc, &loader_val, "custom/Defined", &defined_mirror);
        assert!(
            registry
                .initiated_class(&loader_val, "custom/Defined")
                .is_some()
        );
        assert_eq!(registry.initiated_classes_for(&loader_val).len(), 1);
        assert!(registry.all_mirrors().len() >= 5);

        // Exercise Young GC conservative tracing across all 5 categories.
        registry.trace_all_for_young(&mut |h| seen.push(h));
        assert!(seen.len() >= 5);

        // Exercise Full GC fixpoint tracing:
        // Seed marks with defined_mirror (tests reverse edge defined_class -> loader),
        // hidden_array_mirror (tests reverse edge hidden_array -> hidden_class),
        // and orphan_mirror.
        let Value::Object(Some(def_ref)) = &defined_mirror else {
            panic!("expected defined mirror");
        };
        let Value::Object(Some(arr_ref)) = &hidden_array_mirror else {
            panic!("expected array mirror");
        };
        let Value::Object(Some(orp_ref)) = &orphan_mirror else {
            panic!("expected orphan mirror");
        };
        let marked = std::cell::RefCell::new(HashSet::from([
            def_ref.heap_ref().0 as usize,
            arr_ref.heap_ref().0 as usize,
            orp_ref.heap_ref().0 as usize,
        ]));
        let mut newly_marked = 0usize;
        let progressed = registry.trace_marked_full(
            1,
            &|h| marked.borrow().contains(&(h as usize)),
            &mut |h| {
                if marked.borrow_mut().insert(h as usize) {
                    newly_marked += 1;
                    true
                } else {
                    false
                }
            },
            &mut |_cls_ptr, _visit| {},
        );
        assert!(progressed);
        assert!(newly_marked > 0);
        assert!(marked.borrow().contains(&(loader_hdr.0 as usize)));

        // Second pass on same cycle_id reaches fixpoint (returns false).
        assert!(!registry.trace_marked_full(
            1,
            &|h| marked.borrow().contains(&(h as usize)),
            &mut |h| marked.borrow_mut().insert(h as usize),
            &mut |_, _| {},
        ));

        // Now mark NOTHING in cycle 2 -> all 5 categories get reaped!
        registry.on_full_mark_complete(2, &|_| false);
        let pending = registry.take_and_prune_pending_unload();
        assert!(!pending.is_empty());
        assert_eq!(pending.dead_loaders.len(), 1);
        assert_eq!(pending.dead_classes.len(), 4);
        assert_eq!(pending.dead_package_loaders.len(), 1);
        assert_eq!(pending.dead_initiated_loaders.len(), 1);
        assert!(registry.take_and_prune_pending_unload().is_empty());

        let _ = (
            loader_val,
            defined_mirror,
            hidden_mirror,
            hidden_array_mirror,
            orphan_mirror,
            module_val,
            non_unloadable_mirror,
        );
        gc.stop()?;
        Ok(())
    }

    #[tokio::test]
    async fn test_derivation_circularity_and_release_heap_roots_with_orphans() -> Result<()> {
        let gc = GarbageCollector::new();
        let registry = Arc::new(ClassRegistry::default());
        let _guard = registry.begin_derivation(1, 7, "circ/A")?;
        assert!(registry.begin_derivation(1, 7, "circ/A").is_err());

        let base_class = Class::from(None, make_class_file("java/lang/Object")?)?;
        let orphan_loader = ClassLoader::new_custom("orphan2", ClassPath::new(Vec::new()));
        let orphan_class = Class::from(
            Some(Arc::downgrade(&orphan_loader)),
            make_class_file("orphan2/Cls")?,
        )?;
        let orphan_mirror = alloc_obj(&gc, &base_class)?;
        registry.register_mirror(&orphan_mirror, orphan_class);

        // Weak hidden array mirror registered directly without prior `register_unloadable_class`.
        let hidden = Class::from_hidden(
            Some(Arc::downgrade(&orphan_loader)),
            make_class_file("orphan2/Hidden")?,
            1,
        )?;
        let hidden_mirror = alloc_obj(&gc, &base_class)?;
        registry.register_mirror(&hidden_mirror, hidden.clone());
        let hidden_arr = orphan_loader.array_class(&hidden, 1).await?;
        let hidden_arr_mirror = alloc_obj(&gc, &base_class)?;
        registry.register_mirror(&hidden_arr_mirror, hidden_arr);

        registry.release_heap_roots();
        assert_eq!(registry.all_mirrors().len(), 0);
        let _ = (orphan_mirror, hidden_mirror, hidden_arr_mirror);
        gc.stop()?;
        Ok(())
    }

    #[cfg(not(target_family = "wasm"))]
    struct RegistryHook {
        registry: Arc<ClassRegistry>,
        young_calls: AtomicUsize,
    }

    #[cfg(not(target_family = "wasm"))]
    impl ristretto_gc::ClassUnloadingHook for RegistryHook {
        fn trace_all_for_young(&self, visit: &mut dyn FnMut(*mut ObjectHeader)) {
            self.young_calls.fetch_add(1, Ordering::Release);
            self.registry.trace_all_for_young(visit);
        }

        fn trace_marked_full(
            &self,
            cycle_id: u64,
            is_live: &dyn Fn(*mut ObjectHeader) -> bool,
            visit: &mut dyn FnMut(*mut ObjectHeader),
        ) -> bool {
            self.registry.trace_marked_full(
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
                &mut |_, _| {},
            )
        }

        fn on_full_mark_complete(
            &self,
            cycle_id: u64,
            is_live: &dyn Fn(*mut ObjectHeader) -> bool,
        ) {
            self.registry.on_full_mark_complete(cycle_id, is_live);
        }

        fn on_full_sweep_complete(&self, _collector: &GarbageCollector) {}
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn test_class_registry_gc_hooks_stay_lock_free_under_real_cycles() {
        use std::sync::mpsc;
        use std::time::Duration;

        let (tx, rx) = mpsc::channel();
        let handle = std::thread::spawn(move || {
            let gc = GarbageCollector::new();
            let registry = Arc::new(ClassRegistry::default());
            let hook = Arc::new(RegistryHook {
                registry: Arc::clone(&registry),
                young_calls: AtomicUsize::new(0),
            });
            gc.register_class_unloading_hook(hook.clone());

            let base_class =
                Class::from(None, make_class_file("java/lang/Object").expect("cf")).expect("cls");
            let custom_loader = ClassLoader::new_custom("custom", ClassPath::new(Vec::new()));
            let loader_val = alloc_obj(&gc, &base_class).expect("loader");
            let Value::Object(Some(loader_ref)) = &loader_val else {
                panic!("expected loader object");
            };
            let loader_weak = loader_ref.downgrade();
            registry.insert_custom_loader(
                loader_ref.identity(),
                custom_loader.clone(),
                loader_ref.heap_ref(),
                loader_weak.clone(),
            );

            let defined_class = Class::from(
                Some(Arc::downgrade(&custom_loader)),
                make_class_file("custom/HookTest").expect("cf"),
            )
            .expect("defined");
            registry.register_unloadable_class(defined_class.clone());
            let defined_mirror = alloc_obj(&gc, &base_class).expect("mirror");
            let Value::Object(Some(mirror_ref)) = &defined_mirror else {
                panic!("expected mirror object");
            };
            let mirror_weak = mirror_ref.downgrade();
            registry.register_mirror(&defined_mirror, defined_class.clone());
            registry.register_initiated_class(&gc, &loader_val, "custom/HookTest", &defined_mirror);

            // Drive a real Young GC cycle so `trace_all_for_young` runs under `satb_active == 2`,
            // then run Full GC with live roots.
            gc.collect_young();
            while hook.young_calls.load(Ordering::Acquire) == 0 {
                if !gc.step() {
                    std::thread::yield_now();
                }
            }
            gc.collect_full().expect("live full gc");
            assert!(!loader_weak.is_cleared());
            assert!(!mirror_weak.is_cleared());

            // Drop all strong roots and confirm clean Full GC unloading without deadlocking.
            drop(defined_mirror);
            drop(loader_val);
            drop(defined_class);
            drop(custom_loader);
            gc.collect_full().expect("unloading full gc");
            assert!(loader_weak.is_cleared());
            assert!(mirror_weak.is_cleared());
            let pending = registry.take_and_prune_pending_unload();
            assert_eq!(pending.dead_loaders.len(), 1);
            assert_eq!(pending.dead_classes.len(), 1);
            assert_eq!(pending.dead_initiated_loaders.len(), 1);

            gc.stop().expect("stop gc");
            let _ = tx.send(());
        });

        match rx.recv_timeout(Duration::from_secs(10)) {
            Ok(()) => handle.join().expect("worker join"),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                handle.join().expect("worker thread panicked");
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                panic!("deadlocked executing ClassRegistry GC class-unloading hooks");
            }
        }
    }

    #[expect(clippy::too_many_lines)]
    #[tokio::test]
    async fn test_class_registry_vm_helpers_packages_and_null_loaders() -> Result<()> {
        let vm = crate::test_utils::MockVm::new(ristretto_classfile::JAVA_17);
        let thread = crate::test_utils::MockThread::new(vm.clone());
        let gc = vm.garbage_collector();

        // with_for_vm falls back to ResourceManager when VM::class_registry() returns None.
        let count = ClassRegistry::with_for_vm(&*vm, |reg| {
            reg.initiated_classes_for(&Value::Object(None)).len()
        })?;
        assert_eq!(count, 0);

        let registry = ClassRegistry::for_vm(&*vm)?;
        assert!(
            registry
                .initiated_class(&Value::Object(None), "foo")
                .is_none()
        );
        registry.register_initiated_class(gc, &Value::Object(None), "foo", &Value::Object(None));
        registry.register_initiated_class(gc, &Value::Int(1), "foo", &Value::Object(None));

        // register_module_packages + overwrite + package_module lookup + missing package.
        let mod_cls =
            crate::test_utils::class("java/lang/Module", &[("loader", "Ljava/lang/ClassLoader;")])?;
        let loader_cls = crate::test_utils::class(
            "java/lang/ClassLoader",
            &[("parent", "Ljava/lang/ClassLoader;")],
        )?;
        let loader_val = alloc_obj(gc, &loader_cls)?;
        let mut mod_obj1 = Object::new(mod_cls.clone())?;
        mod_obj1.set_value("loader", loader_val.clone())?;
        let mod_val1 = Value::try_from_object(gc, mod_obj1)?;
        let mut mod_obj2 = Object::new(mod_cls)?;
        mod_obj2.set_value("loader", loader_val.clone())?;
        let mod_val2 = Value::try_from_object(gc, mod_obj2)?;

        let pkg = "com.example".to_string();
        registry.register_module_packages(gc, &mod_val1, std::iter::once(&pkg))?;
        // Overwriting fires overwrite barrier on old ClassHeapValue.
        registry.register_module_packages(gc, &mod_val2, std::iter::once(&pkg))?;

        let sample_cls = crate::test_utils::class("com/example/Foo", &[])?;
        assert_eq!(
            registry.package_module(&sample_cls, &loader_val),
            Some(mod_val2)
        );
        let other_cls = crate::test_utils::class("org/other/Bar", &[])?;
        assert_eq!(registry.package_module(&other_cls, &loader_val), None);
        assert_eq!(
            registry.package_module(&sample_cls, &Value::Object(None)),
            None
        );

        // insert_custom_loader returns existing loader on duplicate ID.
        if let Value::Object(Some(loader_ref)) = &loader_val {
            let l1 = ClassLoader::new_custom("dup1", ClassPath::new(Vec::new()));
            let l2 = ClassLoader::new_custom("dup2", ClassPath::new(Vec::new()));
            let first = registry.insert_custom_loader(
                loader_ref.identity(),
                l1,
                loader_ref.heap_ref(),
                loader_ref.downgrade(),
            );
            let second = registry.insert_custom_loader(
                loader_ref.identity(),
                l2,
                loader_ref.heap_ref(),
                loader_ref.downgrade(),
            );
            assert!(Arc::ptr_eq(&first, &second));
        }

        // ClassRegistry::loader matches existing loader object in chain and errors if bootstrap missing.
        let root_loader = vm.class_loader().read().await.clone();
        root_loader.set_object(Some(loader_val.clone())).await;
        let matched = ClassRegistry::loader(&*thread, &loader_val).await?;
        assert!(Arc::ptr_eq(&matched, &root_loader));

        // Replace root loader with non-bootstrap custom loader so null java_loader hits missing bootstrap error.
        *vm.class_loader().write().await =
            ClassLoader::new_custom("not-boot", ClassPath::new(Vec::new()));
        assert!(
            ClassRegistry::loader(&*thread, &Value::Object(None))
                .await
                .is_err()
        );

        // Additional coverage for class_by_identity, duplicate unloadable registration,
        // release_heap_roots across all categories, and ClassRegistry::loader custom + builtin paths.
        let vm2 = crate::test_utils::MockVm::new(JAVA_8);
        let thread2 = crate::test_utils::MockThread::new(vm2.clone());
        let gc2 = vm2.garbage_collector();
        let cl_cls = crate::test_utils::class(
            "java/lang/ClassLoader",
            &[("parent", "Ljava/lang/ClassLoader;")],
        )?;
        thread2.register_class(cl_cls.clone()).await?;
        let custom_java_loader = alloc_obj(gc2, &cl_cls)?;
        let resolved_custom = ClassRegistry::loader(&*thread2, &custom_java_loader).await?;
        let resolved_again = ClassRegistry::loader(&*thread2, &custom_java_loader).await?;
        assert!(Arc::ptr_eq(&resolved_custom, &resolved_again));

        // Duplicate register_unloadable_class on custom loader & weak hidden array + register_mirror(null).
        let reg2 = ClassRegistry::for_vm(&*vm2)?;
        reg2.register_mirror(&Value::Object(None), cl_cls.clone());
        let linked_cls = Class::from(
            Some(Arc::downgrade(&resolved_custom)),
            make_class_file("custom/Linked")?,
        )?;
        linked_cls.finalize_field_layout()?;
        reg2.register_unloadable_class(linked_cls.clone());
        reg2.register_unloadable_class(linked_cls.clone());
        let linked_mirror = alloc_obj(gc2, &cl_cls)?;
        reg2.register_mirror(&linked_mirror, linked_cls);
        if let Value::Object(Some(mref)) = &linked_mirror {
            assert!(reg2.class_by_identity(mref.identity()).is_some());
        }

        let hidden2 = Class::from_hidden(
            Some(Arc::downgrade(&resolved_custom)),
            make_class_file("custom/Hidden2")?,
            1,
        )?;
        let hidden2_mirror = alloc_obj(gc2, &cl_cls)?;
        reg2.register_mirror(&hidden2_mirror, hidden2.clone());
        let hidden2_arr = resolved_custom.array_class(&hidden2, 1).await?;
        reg2.register_unloadable_class(hidden2_arr.clone());
        reg2.register_unloadable_class(hidden2_arr.clone());
        let hidden2_arr_mirror = alloc_obj(gc2, &cl_cls)?;
        reg2.register_mirror(&hidden2_arr_mirror, hidden2_arr);

        // Mark all headers alive in on_full_mark_complete so nothing is reaped, then release_heap_roots.
        reg2.on_full_mark_complete(99, &|_| true);
        assert!(reg2.take_and_prune_pending_unload().is_empty());
        let mut young_seen = Vec::new();
        reg2.trace_all_for_young(&mut |h| young_seen.push(h));
        assert_ne!(young_seen.len(), 0);

        // Exercise trace_marked_full when loader_marked is true directly (and named_packages/initiated alive).
        let mod_cls2 =
            crate::test_utils::class("java/lang/Module", &[("loader", "Ljava/lang/ClassLoader;")])?;
        let mut mod_obj_a = Object::new(mod_cls2)?;
        mod_obj_a.set_value("loader", custom_java_loader.clone())?;
        let mod_val_a = Value::try_from_object(gc2, mod_obj_a)?;
        let pkg2 = "custom.pkg".to_string();
        reg2.register_module_packages(gc2, &mod_val_a, std::iter::once(&pkg2))?;
        reg2.register_initiated_class(gc2, &custom_java_loader, "custom/Linked", &linked_mirror);
        let mut mark_hits = 0usize;
        assert!(reg2.trace_marked_full(
            5,
            &|_| true,
            &mut |_| {
                mark_hits += 1;
                true
            },
            &mut |_, _| {},
        ));
        assert!(mark_hits > 0);
        // Same cycle_id skips already-traced entries.
        assert!(!reg2.trace_marked_full(5, &|_| true, &mut |_| true, &mut |_, _| {}));

        reg2.release_heap_roots();
        assert_eq!(reg2.all_mirrors().len(), 0);
        assert_eq!(reg2.all_loaders().len(), 0);
        let _ = (
            linked_mirror,
            hidden2_mirror,
            hidden2_arr_mirror,
            mod_val_a,
            custom_java_loader,
        );
        Ok(())
    }
}
